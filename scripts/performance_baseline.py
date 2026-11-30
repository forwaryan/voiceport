#!/usr/bin/env python3
"""Run the owned macOS performance fixture and score fixed synthetic speech."""
import argparse
from contextlib import nullcontext
import hashlib
import json
import math
import os
import platform
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unicodedata
import wave

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / 'fixtures/performance/samples.json'
BASELINE = '0b6bd0cbaed04d14e66a0c3d8567c2185298f260'
sys.path.insert(0, str(ROOT / 'scripts'))
from verification_run import full_suite_lock, run_check, termination_signals, write_report


class MeasurementError(ValueError):
    pass


def file_identity(path):
    with path.open('rb') as source:
        return {'sha256': hashlib.file_digest(source, 'sha256').hexdigest(),
                'bytes': os.fstat(source.fileno()).st_size}


def normalized(text):
    text = unicodedata.normalize('NFKC', text).casefold()
    return ''.join(ch for ch in text if not ch.isspace()
                   and unicodedata.category(ch)[0] not in 'PZ')


def edits(reference, hypothesis):
    previous = list(range(len(hypothesis) + 1))
    for index, want in enumerate(reference, 1):
        row = [index]
        for column, actual in enumerate(hypothesis, 1):
            row.append(min(row[-1] + 1, previous[column] + 1,
                           previous[column - 1] + (want != actual)))
        previous = row
    return previous[-1]


def percentiles(values):
    ordered = sorted(values)
    return {'n': len(ordered), **{
        f'p{p}': ordered[math.ceil(p * len(ordered) / 100) - 1] for p in (50, 95)
    }}


class Run:
    def __init__(self, out):
        out.mkdir(mode=0o700)
        self.out = out
        self.report = {'schema_version': 1, 'status': 'running', 'checks': [],
                       'machine': {'platform': platform.platform(),
                                   'machine': platform.machine(),
                                   'logical_cpus': os.cpu_count()},
                       'sample_manifest': file_identity(MANIFEST),
                       'unicode_version': unicodedata.unidata_version}
        self.save()

    def save(self):
        write_report(self.out / 'report.json', self.report)

    def check(self, label, argv, timeout, env=None, output=False):
        stdout = self.out / f'{label}.stdout'
        stderr = self.out / f'{label}.stderr'
        self.report['active_check'] = {'label': label, 'argv': list(map(str, argv)),
                                       'stdout': str(stdout), 'stderr': str(stderr),
                                       'timeout_seconds': timeout}
        self.save()
        result, content = run_check(argv, stdout, stderr, cwd=ROOT, env=env,
                                    timeout=timeout, read_stdout=output)
        self.report['checks'].append({'label': label, **result})
        del self.report['active_check']
        self.save()
        if not result['passed']:
            raise MeasurementError(f'{label} failed, see {stderr}')
        return content


def measurement_rows(content, scene, count):
    rows = [json.loads(line) for line in content.splitlines()]
    selected = [row for row in rows if row['scene'] == scene]
    if len(selected) != count or (not scene.startswith('idle_') and
                                 [r.get('iteration') for r in selected] != list(range(1, count + 1))):
        raise MeasurementError(f'{scene}: expected {count} ordered observations')
    return selected


def summarize(rows):
    metrics = {}
    for key in rows[0]:
        if key.endswith('_ms'):
            values = [row[key] for row in rows if row[key] is not None]
            if any(not math.isfinite(value) or value < 0 for value in values):
                raise MeasurementError(f'{key}: invalid duration')
            metrics[key] = percentiles(values) if values else {'n': 0}
    memory = [row['peak_phys_footprint_bytes'] for row in rows
              if 'peak_phys_footprint_bytes' in row]
    if memory:
        metrics['peak_phys_footprint_bytes'] = max(memory)
    return metrics


def fixture(run, args, binary, cli):
    modes = ['headless', 'detached'] if args.detached else ['headless']
    for mode in modes:
        stdout = run.check(mode, [binary, mode, cli, args.runs, args.idle_seconds],
                           timeout=40 * args.runs + args.idle_seconds + 15, output=True)
        scenes = (['synthetic_dictation'] if mode == 'headless' else
                  ['detached_panel_preparation', 'detached_panel_preparation_blocked'])
        for scene in scenes:
            rows = measurement_rows(stdout, scene, args.runs)
            run.report[scene] = summarize(rows)
        idle_scene = 'idle_panel_uncreated' if mode == 'headless' else 'idle_detached_hidden'
        idle, = measurement_rows(stdout, idle_scene, 1)
        if idle['window_seconds'] < args.idle_seconds or idle['panel_created'] != (mode == 'detached'):
            raise MeasurementError(f'{idle_scene}: incorrect idle window or panel state')
        run.report[idle_scene] = idle
        run.save()


def synthesize(run, args, manifest):
    if not args.espeak.is_absolute():
        raise MeasurementError('--espeak must be an explicit absolute path to a local binary')
    recipe = manifest['synth']
    version = run.check('espeak-version', [args.espeak, '--version'], 10, output=True)
    if f"{recipe['engine']} text-to-speech: {recipe['version']}" not in version.decode():
        raise MeasurementError('eSpeak NG version differs from the fixed recipe')
    identities = {'manifest': file_identity(MANIFEST), 'espeak': file_identity(args.espeak),
                  'samples': {}}
    for sample in manifest['samples']:
        rate = None
        parts = []
        for index, (voice, text) in enumerate(sample['segments']):
            name = f"{sample['id']}-{index}"
            part = run.out / f'{name}.wav'
            run.check(name, [args.espeak, '-v', voice, '-s', recipe['words_per_minute'],
                             '-w', part, text], 20)
            with wave.open(str(part), 'rb') as wav:
                if wav.getnchannels() != 1 or wav.getsampwidth() != 2 or wav.getnframes() == 0:
                    raise MeasurementError(f'{name}: expected nonempty mono PCM16')
                rate = rate or wav.getframerate()
                if rate != wav.getframerate():
                    raise MeasurementError(f'{name}: segment sample rate differs')
                parts.append(wav.readframes(wav.getnframes()))
        gap = b'\0\0' * (rate * recipe['gap_ms'] // 1000)
        destination = run.out / (sample['id'] + '.wav')
        with wave.open(str(destination), 'wb') as wav:
            wav.setparams((1, 2, rate, 0, 'NONE', 'not compressed'))
            wav.writeframes(gap.join(parts))
        identities['samples'][destination.name] = file_identity(destination)
    write_report(run.out / 'samples.identity.json', identities)
    run.report['synthesized_inputs'] = identities


def live_samples(run, samples, manifest):
    short = manifest['samples'][0]
    parts = []
    params = None
    for sample in manifest['samples']:
        with wave.open(str(samples / (sample['id'] + '.wav')), 'rb') as source:
            audio_format = source.getparams()[:3]
            if audio_format[:2] != (1, 2) or (params and params != audio_format):
                raise MeasurementError('live samples require matching mono PCM16 WAVs')
            params = audio_format
            frames = source.getnframes()
            part = source.readframes(frames + 1)  # Detect bytes left over after the last full frame.
            if not frames or len(part) != frames * 2:
                raise MeasurementError(f"{sample['id']}: empty, truncated or misaligned live PCM")
            parts.append(part)
    long = run.out / 'long.wav'
    with wave.open(str(long), 'wb') as destination:
        destination.setparams((*params, 0, 'NONE', 'not compressed'))
        gap = b'\0\0' * (params[2] * manifest['synth']['gap_ms'] // 1000)
        destination.writeframes(gap.join(parts * 2))
    long.chmod(0o400)
    reference = ' '.join(sample['reference'] for sample in manifest['samples'])
    return [('short', samples / (short['id'] + '.wav'), short['asr_language'], short['reference']),
            ('long', long, '', f'{reference} {reference}')]


LIVE_TIMINGS = ('capture_first_frame_ms', 'first_nonempty_partial_ms', 'stop_to_final_ms',
                'open_ms', 'final_ms')
LIVE_ROW_KEYS = {*LIVE_TIMINGS, 'scene', 'iteration', 'text', 'error', 'peak_phys_footprint_bytes'}


def live_rows(content, count):
    rows = []
    for line in content.splitlines(keepends=True):
        try:
            row = json.loads(line)
            if (not line.endswith(b'\n') or not isinstance(row, dict) or row.keys() != LIVE_ROW_KEYS
                    or row['scene'] != 'local_live_recognizer' or len(rows) == count
                    or type(row['iteration']) is not int or row['iteration'] != len(rows) + 1
                    or (not isinstance(row['text'], str) if row['error'] is None
                        else not isinstance(row['error'], str) or row['text'] is not None)
                    or type(row['peak_phys_footprint_bytes']) is not int
                    or row['peak_phys_footprint_bytes'] < 0
                    or any(row[key] is not None and (type(row[key]) not in (int, float)
                           or not math.isfinite(row[key]) or row[key] < 0) for key in LIVE_TIMINGS)):
                raise ValueError('invalid live row')
        except (ValueError, OverflowError):
            return rows, False
        rows.append(row)
    return rows, len(rows) == count


def live_check(run, rows, label, argv, count):
    error = None
    try:
        stdout = run.check(label, [*argv, count], 150 * count, output=True)
    except MeasurementError as failure:
        error = failure
        stdout = b''
        check = run.report['checks'][-1]
        if (check['label'] == label and check['cleanup_confirmed']
                and check.get('stdout_bytes', math.inf) <= 1024 * 1024):
            with Path(check['stdout']).open('rb') as source:
                stdout = source.read(1024 * 1024 + 1)
    prefix, complete = live_rows(stdout if len(stdout) <= 1024 * 1024 else b'', count)
    rows.extend(prefix)
    if error is not None:
        raise error
    if not complete:
        raise MeasurementError(f'{label}: expected {count} complete, ordered live observations')


def live_summary(rows, expected, reference):
    successful = [row for row in rows if row['error'] is None]
    failed = len(rows) - len(successful)
    missing = expected - len(rows)
    stats = summarize(successful) if successful else {}
    for key in LIVE_TIMINGS:
        metric = stats.setdefault(key, {'n': 0})
        metric.update(failed=failed, unobserved=expected - failed - metric['n'])
    stats.update(successful=len(successful), failed=failed, unobserved=missing)
    if rows:
        stats['peak_phys_footprint_bytes'] = max(row['peak_phys_footprint_bytes'] for row in rows)
    if successful:
        score_model(stats, successful, reference)
    return stats


def score_model(stats, rows, reference):
    reference = normalized(reference)
    distance = sum(edits(reference, normalized(row['text'])) for row in rows)
    characters = len(reference) * len(rows)
    stats['cer'] = {'edits': distance, 'reference_characters': characters,
                    'ratio': distance / characters}
    shares = [row['open_ms'] / row['final_ms'] for row in rows
              if row['open_ms'] is not None and row['final_ms'] is not None and row['final_ms'] > 0]
    stats['recognizer_open_share'] = percentiles(shares) if shares else {'n': 0}


def live_suite(run, args, manifest, samples, binary):
    clips = live_samples(run, samples, manifest)
    measurements = run.report['model_measurements']
    run.report['live_inputs'] = inputs = {}
    for name, path, language, reference in clips:
        with wave.open(str(path), 'rb') as source:
            seconds = source.getnframes() / source.getframerate()
        inputs[name] = {**file_identity(path), 'audio_seconds': seconds, 'language': language,
                        'reference': reference}
        for phase in ('process_cold', 'process_warm'):
            measurements[f'{name}/{phase}'] = live_summary([], args.runs, reference)
    run.save()
    for name, path, language, reference in clips:
        argv = [binary, 'model-live', args.model_id, args.model_dir.resolve(),
                args.runtime_dir.resolve(), path, language]
        cold = []
        try:
            for index in range(1, args.runs + 1):
                live_check(run, cold, f'{name}-cold-{index}', argv, 1)
        finally:
            measurements[f'{name}/process_cold'] = live_summary(cold, args.runs, reference)
            run.save()
        warm = []
        try:
            live_check(run, warm, f'{name}-warm', argv, args.runs + 1)
        finally:
            stats = live_summary(warm[1:], args.runs, reference)
            stats['warmup_failed'] = warm[0]['error'] is not None if warm else None
            measurements[f'{name}/process_warm'] = stats
            run.save()
    if any(file_identity(path) != {key: inputs[name][key] for key in ('sha256', 'bytes')}
           for name, path, _, _ in clips):
        raise MeasurementError('live WAV inputs changed during measurement')


def pin_inputs(directory, files):
    directory.mkdir(mode=0o700)
    pinned = []
    for source in files:
        destination = directory / source.name
        shutil.copyfile(source, destination)
        destination.chmod(0o400)
        pinned.append(destination)
    return pinned


def model_suite(run, args, manifest, binary):
    # One owned copy for the digest, preflight and every child, including warmup.
    context = tempfile.TemporaryDirectory(prefix='inputs-', dir=run.out) if args.live else nullcontext()
    with context as directory:
        measure_model_suite(run, args, manifest, binary, Path(directory) if directory else None)


def measure_model_suite(run, args, manifest, binary, snapshot):
    samples = args.samples_dir.resolve(strict=True)
    if snapshot:
        names = ['samples.identity.json', *(sample['id'] + '.wav' for sample in manifest['samples'])]
        pin_inputs(snapshot / 'samples', [samples / name for name in names])
        samples = snapshot / 'samples'
    identities = json.loads((samples / 'samples.identity.json').read_text())
    if identities['manifest'] != file_identity(MANIFEST):
        raise MeasurementError('audio manifest digest does not match the fixed text manifest')
    for sample in manifest['samples']:
        name = sample['id'] + '.wav'
        if file_identity(samples / name) != identities['samples'][name]:
            raise MeasurementError(f'{name}: audio digest differs from its recorded identity')
    for origin, directory, known_suffix in (
        ('model', args.model_dir, ('.onnx', 'tokens.txt')),
        ('runtime', args.runtime_dir, ('.dylib',)),
    ):
        files = sorted(path for path in directory.iterdir() if path.name.endswith(known_suffix))
        if files and origin == 'runtime':
            package = directory / 'package.json'
            if package.exists() or package.is_symlink():
                files.append(package)
        if not files or any(path.is_symlink() or not path.is_file() for path in files):
            raise MeasurementError(f'{origin}: supply an owned directory with regular input files')
        if snapshot:
            files = pin_inputs(snapshot / origin, files)
        run.report[origin] = {path.name: file_identity(path) for path in files}
    if snapshot:
        args = argparse.Namespace(**(vars(args) | {'model_dir': snapshot / 'model',
                                                   'runtime_dir': snapshot / 'runtime'}))
        run.report['input_snapshot'] = 'private_read_only_copies'
    run.report.update(model_id=args.model_id, samples=identities['samples'], model_measurements={},
                      sample_generator={key: value for key, value in identities.items() if key != 'samples'},
                      model_input='paced_pcm' if args.live else 'file')
    if args.live:
        run.report['model_asset_identity'] = 'unverified'
        run.check('model-asset-identity', [binary, 'model-live-check', args.model_id,
                                          args.model_dir.resolve(), args.runtime_dir.resolve()], 150)
        run.report['model_asset_identity'] = 'catalog_and_runtime_pins_matched'
        live_suite(run, args, manifest, samples, binary)
    else:
        file_suite(run, args, manifest, samples, binary)
    before_and_after = [(args.model_dir, 'model'), (args.runtime_dir, 'runtime'), (samples, 'samples')]
    for directory, key in before_and_after:
        if any(file_identity(directory / name) != identity for name, identity in run.report[key].items()):
            raise MeasurementError(f'{key} inputs changed during measurement')
    if args.live and any(stats['failed'] or stats.get('warmup_failed')
                         for stats in run.report['model_measurements'].values()):
        raise MeasurementError('live recognizer failed in one or more rounds')


def file_suite(run, args, manifest, samples, binary):
    for sample in manifest['samples']:
        name = sample['id']
        argv = [binary, 'model', args.model_id, args.model_dir.resolve(), args.runtime_dir.resolve(),
                samples / (name + '.wav'), sample['asr_language']]
        cold = []
        for index in range(1, args.runs + 1):
            stdout = run.check(f'{name}-cold-{index}', [*argv, 1], 150, output=True)
            cold.extend(measurement_rows(stdout, 'local_file_recognizer', 1))
        stdout = run.check(f'{name}-warm', [*argv, args.runs + 1], 150 * (args.runs + 1), output=True)
        warm = measurement_rows(stdout, 'local_file_recognizer', args.runs + 1)[1:]
        for label, rows in (('process_cold', cold), ('process_warm', warm)):
            stats = summarize(rows)
            score_model(stats, rows, sample['reference'])
            run.report['model_measurements'][f'{name}/{label}'] = stats
        run.save()


def execute(args):
    root = args.evidence_dir.resolve()
    manifest = json.loads(MANIFEST.read_text(encoding='utf-8'))
    with termination_signals(), full_suite_lock(ROOT):
        run = Run(root)
        try:
            if args.mode == 'synth':
                synthesize(run, args, manifest)
            else:
                head = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=ROOT, text=True).strip()
                if head != args.expected_head:
                    raise MeasurementError(f'expected HEAD {args.expected_head}, found {head}')
                target = args.target_dir.resolve() if args.target_dir else root / 'target'
                run.report.update(head=head, runs=args.runs, mode=args.mode,
                                  tracked_status=subprocess.check_output(
                                      ['git', 'status', '--porcelain=v1'], cwd=ROOT, text=True),
                                  host_cpu=subprocess.check_output(
                                      ['/usr/sbin/sysctl', '-n', 'machdep.cpu.brand_string'], text=True).strip())
                run.save()
                if args.target_dir and not target.is_relative_to(ROOT / '.voiceport'):
                    raise MeasurementError('--target-dir must be an isolated target below this checkout’s .voiceport')
                cargo = ['cargo', 'build', '--offline', '--locked', '-p', 'voiceport-macos',
                         '--example', 'performance_baseline']
                if args.mode == 'fixture':
                    cargo += ['-p', 'voiceport-cli', '--bin', 'voiceport']
                run.check('build', cargo, 600, env={**os.environ, 'CARGO_TARGET_DIR': str(target),
                                                   'CARGO_BUILD_JOBS': '2'})
                binary = target / 'debug/examples/performance_baseline'
                run.report['probe'] = file_identity(binary)
                if args.mode == 'fixture':
                    cli = target / 'debug/voiceport'
                    run.report['cli'] = file_identity(cli)
                    fixture(run, args, binary, cli)
                else:
                    model_suite(run, args, manifest, binary)
            run.report['status'] = 'completed'
        except (ValueError, OSError, wave.Error, subprocess.SubprocessError, KeyboardInterrupt) as error:
            run.report.update(status='failed', error=str(error))
            raise
        finally:
            run.save()
    print(run.out / 'report.json')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='mode', required=True)
    fixture_parser = sub.add_parser('fixture', help='private CLI, synthetic audio and idle counters')
    model_parser = sub.add_parser('model', help='explicitly supplied offline ASR model and samples')
    synth_parser = sub.add_parser('synth', help='generate fixed speech using a supplied offline synthesizer')
    for subparser in (fixture_parser, model_parser, synth_parser):
        subparser.add_argument('--evidence-dir', type=Path, required=True, help='new private output directory')
    for subparser in (fixture_parser, model_parser):
        subparser.add_argument('--runs', type=int, default=30, choices=range(1, 31), metavar='1..30')
        subparser.add_argument('--target-dir', type=Path, help='reuse this checkout’s already built isolated target')
        subparser.add_argument('--expected-head', default=BASELINE)
    fixture_parser.add_argument('--idle-seconds', type=int, default=60, choices=range(1, 61), metavar='1..60')
    fixture_parser.add_argument('--detached', action='store_true', help='also initialize offscreen AppKit views')
    model_parser.add_argument('--model-id', required=True)
    model_parser.add_argument('--live', action='store_true', help='pace fixed short/long speech through streaming PCM')
    for name in ('model-dir', 'runtime-dir', 'samples-dir'):
        model_parser.add_argument('--' + name, type=Path, required=True)
    synth_parser.add_argument('--espeak', type=Path, required=True)
    try:
        execute(parser.parse_args())
    except (ValueError, OSError, wave.Error, subprocess.SubprocessError, KeyboardInterrupt) as error:
        print(str(error), file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
