import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import wave

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'scripts'))
from performance_baseline import live_summary


def live_row(**changes):
    row = dict(error=None, text='你好。', capture_first_frame_ms=20,
               first_nonempty_partial_ms=100, open_ms=40, stop_to_final_ms=20,
               final_ms=200, peak_phys_footprint_bytes=400)
    return row | changes


class LiveBaselineTests(unittest.TestCase):
    def test_counts_missing_partial_failed_round_and_unstarted_round_separately(self):
        stats = live_summary([
            live_row(),
            live_row(first_nonempty_partial_ms=None, text='你', stop_to_final_ms=30),
            live_row(error='no speech', text=None, stop_to_final_ms=None,
                     final_ms=None, peak_phys_footprint_bytes=600),
        ], 4, '你好！')
        self.assertEqual((stats['successful'], stats['failed'], stats['unobserved']), (2, 1, 1))
        self.assertEqual(stats['first_nonempty_partial_ms'],
                         dict(n=1, p50=100, p95=100, failed=1, unobserved=2))
        self.assertEqual(stats['stop_to_final_ms'],
                         dict(n=2, p50=20, p95=30, failed=1, unobserved=1))
        self.assertEqual(stats['recognizer_open_share'], dict(n=2, p50=0.2, p95=0.2))
        self.assertEqual(stats['cer'], dict(edits=1, reference_characters=4, ratio=0.25))
        self.assertEqual(stats['peak_phys_footprint_bytes'], 600)

    def test_no_success_yields_no_latency_estimate_or_cer(self):
        stats = live_summary([live_row(error='open failed', final_ms=None, text=None)], 2, '你好')
        self.assertEqual(stats['open_ms'], dict(n=0, failed=1, unobserved=1))
        self.assertNotIn('cer', stats)
        self.assertNotIn('recognizer_open_share', stats)

    def test_successful_round_with_missing_construction_still_counts_for_cer(self):
        stats = live_summary([live_row(open_ms=None)], 1, '你好')
        self.assertEqual(stats['open_ms'], dict(n=0, failed=0, unobserved=1))
        self.assertEqual(stats['recognizer_open_share'], dict(n=0))
        self.assertEqual(stats['cer']['ratio'], 0)

    def test_live_requires_correct_iteration_even_for_one_round(self):
        from performance_baseline import live_rows

        row = live_row(scene='local_live_recognizer', iteration=99)
        self.assertEqual(live_rows((json.dumps(row) + '\n').encode(), 1), ([], False))

    def test_file_mode_ignores_unrelated_package_backup(self):
        from performance_baseline import MANIFEST, file_identity, model_suite

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'assets.onnx').write_bytes(b'model')
            (root / 'keep.dylib').write_bytes(b'runtime')
            (root / 'backup-package.json').mkdir()
            (root / 'package.json').write_text('{}')
            (root / 'samples.identity.json').write_text(json.dumps(
                dict(manifest=file_identity(MANIFEST), samples={})))
            run = SimpleNamespace(report={})
            args = SimpleNamespace(samples_dir=root, model_dir=root, runtime_dir=root,
                                   model_id='fixture', live=False)
            with patch('performance_baseline.file_suite') as file_suite:
                model_suite(run, args, {'samples': []}, None)
                file_suite.assert_called_once()
            self.assertEqual(set(run.report['runtime']), {'keep.dylib', 'package.json'})

    def test_live_rejects_empty_truncated_or_partial_frame(self):
        from performance_baseline import MeasurementError, live_samples

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            samples = [dict(id='short', reference='甲', asr_language='zh'),
                       dict(id='broken', reference='乙', asr_language='zh')]
            manifest = dict(samples=samples, synth=dict(gap_ms=100))
            for scenario in ('empty', 'truncated', 'partial frame'):
                with self.subTest(scenario=scenario):
                    for sample in samples:
                        path = root / (sample['id'] + '.wav')
                        broken = sample['id'] == 'broken'
                        with wave.open(str(path), 'wb') as output:
                            output.setparams((1, 2, 16000, 0, 'NONE', 'not compressed'))
                            output.writeframes(b'\x00\x01' * (0 if broken and scenario == 'empty' else 20))
                        if broken and scenario == 'truncated':
                            path.write_bytes(path.read_bytes()[:-4])
                        elif broken and scenario == 'partial frame':
                            data = bytearray(path.read_bytes() + b'x\0')
                            data[4:8] = (len(data) - 8).to_bytes(4, 'little')
                            data[40:44] = (41).to_bytes(4, 'little')
                            path.write_bytes(data)
                    with self.assertRaises(MeasurementError):
                        live_samples(SimpleNamespace(out=root), root, manifest)

    def test_live_preserves_warm_rows_on_failure_or_incomplete_success(self):
        from performance_baseline import MeasurementError, Run, live_suite

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            sample = dict(id='short', reference='你好', asr_language='zh')
            with wave.open(str(root / 'short.wav'), 'wb') as output:
                output.setparams((1, 2, 16000, 0, 'NONE', 'not compressed'))
                output.writeframes(b'\x00\x01' * 20)
            binary = root / 'fake_asr'
            sample_line = live_row(scene='local_live_recognizer')
            command = ('import json, sys\n'
                       f'row = {sample_line!r}\n'
                       'for index in range(1, min(int(sys.argv[-1]), 2) + 1):\n'
                       '    print(json.dumps(dict(row, iteration=index)), flush=True)\n'
                       'if int(sys.argv[-1]) > 1:\n'
                       '    print("{", end="", flush=True)\n'
                       '    sys.exit(7)\n')
            for exit_code in (7, 0):
                with self.subTest(exit_code=exit_code):
                    script = command if exit_code else command.split('if int(sys.argv[-1]) > 1:')[0]
                    binary.write_text(f'#!{sys.executable}\n{script}')
                    binary.chmod(0o700)
                    run = Run(root / f'proof-{exit_code}')
                    run.report['model_measurements'] = {}
                    args = SimpleNamespace(runs=2, model_id='fixture', model_dir=root, runtime_dir=root)
                    with self.assertRaises(MeasurementError):
                        live_suite(run, args, dict(samples=[sample], synth=dict(gap_ms=100)), root, binary)
                    warm = run.report['model_measurements']['short/process_warm']
                    self.assertEqual((warm['successful'], warm['unobserved'], warm['warmup_failed']), (1, 1, False))
                    self.assertEqual(run.report['checks'][-1]['exit_code'], exit_code)
                    self.assertTrue(run.report['checks'][-1]['cleanup_confirmed'])

    def test_live_reads_one_validated_snapshot_even_if_source_files_change(self):
        from performance_baseline import MANIFEST, Run, file_identity, model_suite

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            model = root / 'fixture.onnx'
            runtime = root / 'fixture.dylib'
            model.write_bytes(b'approved model')
            runtime.write_bytes(b'approved engine')
            wav = root / 'short.wav'
            with wave.open(str(wav), 'wb') as output:
                output.setparams((1, 2, 16000, 0, 'NONE', 'not compressed'))
                output.writeframes(b'\x00\x01' * 20)
            files = {path: path.read_bytes() for path in (model, runtime, wav)}
            (root / 'samples.identity.json').write_text(json.dumps(
                dict(manifest=file_identity(MANIFEST), samples={wav.name: file_identity(wav)})))
            sample = dict(id='short', asr_language='zh', reference='你好')
            args = SimpleNamespace(live=True, runs=1, model_id='fixture', samples_dir=root,
                                   model_dir=root, runtime_dir=root)
            run = Run(root / 'proof')
            staged = []

            def check(label, argv, _timeout, output=False):
                model_dir, runtime_dir = map(Path, argv[3:5])
                self.assertEqual((model_dir / model.name).read_bytes(), files[model])
                self.assertEqual((runtime_dir / runtime.name).read_bytes(), files[runtime])
                if label == 'model-asset-identity':
                    staged.extend((model_dir, runtime_dir))
                    model.write_bytes(b'replacement model')
                    runtime.write_bytes(b'replacement engine')
                    wav.write_bytes(files[wav][:-40] + b'\x00\x02' * 20)
                    return None
                self.assertEqual((model_dir, runtime_dir), tuple(staged))
                if label.startswith('short'):
                    self.assertEqual(Path(argv[5]).read_bytes(), files[wav])
                return b''.join((json.dumps(live_row(scene='local_live_recognizer', iteration=i)) + '\n').encode()
                                for i in range(1, argv[-1] + 1))

            with patch.object(run, 'check', side_effect=check) as probe:
                model_suite(run, args, dict(samples=[sample], synth=dict(gap_ms=100)), 'probe')
            self.assertEqual(probe.call_count, 5)
            self.assertTrue(all(not path.exists() for path in staged))
            self.assertEqual(run.report['model']['fixture.onnx']['bytes'], len(files[model]))
