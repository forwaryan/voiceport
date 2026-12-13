import argparse
from contextlib import nullcontext, redirect_stderr, redirect_stdout
import io
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'scripts'))
import preview_macos as preview
from product_inventory import FILES, FOLDERS

IDENTITY = 'A' * 40


class PreviewTests(unittest.TestCase):
    def test_preview_cli_reports_exception_message_or_type(self):
        argv = ['preview_macos.py', 'run', '--previous-source', 'previous', '--previous-zip', 'old.zip',
                '--previous-sha256', '0' * 64, '--identity', IDENTITY, '--signing-home', '.', '--rust-bin', '.']
        for error, reason in ((KeyboardInterrupt(), 'KeyboardInterrupt'), (ValueError('probe failed'), 'probe failed')):
            stdout, stderr = io.StringIO(), io.StringIO()
            with self.subTest(error=error), patch.object(sys, 'argv', argv), \
                 patch.object(preview, 'prepare', side_effect=error), redirect_stdout(stdout), redirect_stderr(stderr):
                self.assertEqual(preview.main(), 1)
                self.assertEqual(stdout.getvalue(), '')
                self.assertEqual(stderr.getvalue(), f'Preview failed: {reason}\n')

    def test_probe_uses_login_home_for_only_native_sign_and_stops_on_failure(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            login = root / 'login'
            env = {'HOME': str(root / 'private')}
            for failed_stage in ('identity', 'probe-sign', 'probe-verify', None):
                with self.subTest(failed_stage=failed_stage):
                    calls = []

                    def check(name, argv, *, env, **kwargs):
                        calls.append((name, argv, env))
                        if name == failed_stage:
                            raise ValueError(f'{name} failed')
                        if name == 'identity':
                            return IDENTITY.encode() + b'\n'
                        if name == 'probe-architectures':
                            return b'x86_64 arm64e\n'
                        if name == 'probe-copy':
                            argv[-1].write_bytes(b'unsigned fixture')
                        if name == 'probe-sign':
                            argv[-1].write_bytes(b'signed fixture')

                    if failed_stage:
                        with self.assertRaisesRegex(ValueError, failed_stage):
                            preview.signing_probe(root, root, env, login, IDENTITY, check)
                        self.assertEqual(calls[-1][0], failed_stage)
                    else:
                        _, proof = preview.signing_probe(root, root, env, login, IDENTITY, check)
                        self.assertEqual(proof['architecture'], 'arm64e')
                        self.assertNotEqual(proof['before_sha256'], proof['signed_sha256'])
                    for name, argv, context in calls:
                        self.assertEqual(context['HOME'], str(login) if name == 'probe-sign' else env['HOME'])
                        if name == 'probe-sign':
                            self.assertEqual(argv[:6], ['/usr/bin/codesign', '--force', '--sign', IDENTITY,
                                                        '--timestamp=none', root / 'signing-probe'])
                        if name == 'probe-verify':
                            self.assertIn(f'-R=certificate leaf = H"{IDENTITY}"', argv)

    @unittest.skipUnless(sys.platform == 'darwin', 'native preview entry requires macOS')
    def test_failed_native_probe_retains_receipt_and_never_builds_or_publishes(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            args = argparse.Namespace(output=root / 'run', identity=IDENTITY, source='candidate',
                                      previous_source='previous', previous_sha256='0' * 64,
                                      previous_zip=root / 'old.zip', signing_home=root,
                                      rust_bin=Path('/usr/bin'), cargo_registry=root)
            frozen = [{'version': '1.0.2', 'build': '3'}, {'version': '1.0.1', 'build': '2'}]
            calling = []

            def run_check(argv, *paths, **kwargs):
                calling.append(argv)
                success = {'passed': True, 'status': 'completed', 'exit_code': 0}
                if argv[0] == sys.executable:
                    return success, IDENTITY.encode()
                if argv[1] == '-archs':
                    return success, b'arm64e'
                if argv[2] == '-thin':
                    argv[-1].write_bytes(b'probe fixture')
                    return success, b''
                return {'passed': False, 'status': 'completed', 'exit_code': 1}, None

            with patch.object(preview.platform, 'machine', return_value='arm64'), \
                 patch.object(preview, 'ROOT', root), \
                 patch.object(preview, 'freeze', side_effect=frozen), \
                 patch.object(preview.os, 'access', return_value=True), \
                 patch.object(preview, 'run_check', side_effect=run_check), \
                 patch.object(preview, 'full_suite_lock', return_value=nullcontext()):
                with self.assertRaisesRegex(ValueError, 'probe-sign failed'):
                    preview.prepare(args)
            self.assertEqual(len(calling), 4)
            receipt = json.loads((args.output / 'preview.json').read_text())
            self.assertEqual(receipt['status'], 'failed')
            self.assertEqual(receipt['checks']['probe-sign']['exit_code'], 1)
            self.assertNotIn('cold-build', receipt['checks'])
            self.assertFalse((args.output / 'attachments').exists())

    def test_private_paths_in_zip_data_metadata_and_install_notes_are_rejected(self):
        with tempfile.TemporaryDirectory() as temp:
            directory = Path(temp)
            archive = 'VoicePort-v1.2.3-macos-arm64.zip'
            member = zipfile.ZipInfo('VoicePort.app/Contents/file')

            def zip_bytes(body=b'synthetic file', comment=b''):
                member.comment = comment
                stream = io.BytesIO()
                with zipfile.ZipFile(stream, 'w') as output:
                    output.writestr(member, body)
                return stream.getvalue()

            data = zip_bytes()
            (directory / archive).write_bytes(data)
            preview.make_attachments(directory, archive, preview.artifacts.sha256(data), '1.2.3')
            subprocess.run(['/usr/bin/shasum', '-a', '256', '-c', preview.SUMS],
                           cwd=directory, check=True, capture_output=True)
            preview.scan_attachments(directory, data, [directory])
            for unsafe in (zip_bytes(body=b'/Users/person/Cargo.toml'),
                           zip_bytes(comment=str(directory).encode('utf-16-le'))):
                with self.assertRaisesRegex(ValueError, 'host path'):
                    preview.scan_attachments(directory, unsafe, [directory])
            (directory / preview.INSTALL).write_text(str(directory))
            with self.assertRaisesRegex(ValueError, 'host path'):
                preview.scan_attachments(directory, data, [directory])

    def test_both_zip_checks_use_frozen_verifier_and_adjacent_dependency(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            live, frozen = root / 'live', root / 'frozen'
            for tree, marker in ((live, 'live checkout'), (frozen, 'frozen source')):
                tree.mkdir()
                for name in FOLDERS:
                    (tree / name).mkdir()
                for name in FILES:
                    (tree / name).touch()
                (tree / 'scripts/fixture_dependency.py').write_text(f'MARKER = {marker!r}\n')
                (tree / 'scripts/macos_artifacts.py').write_text(
                    'import sys\nfrom pathlib import Path\n'
                    'sys.path.insert(0, str(Path(__file__).resolve().parent))\n'
                    'import json\nfrom fixture_dependency import MARKER\n'
                    'print(json.dumps({"marker": MARKER}))\n')
            pin = preview.source_inventory(frozen)
            cases = [('verify-previous', '1.0.1', '1'), ('verify-preview', '1.0.2', '2')]

            def check(name, argv, *, cwd, env, read_stdout):
                self.assertEqual(cwd, frozen)
                self.assertEqual(argv[2], frozen / 'scripts/macos_artifacts.py')
                return subprocess.check_output(argv, cwd=cwd, env=env)

            with patch.object(preview, 'ROOT', live):
                for name, version, build in cases:
                    attachments = root / name
                    attachments.mkdir()
                    archive = f'VoicePort-v{version}-macos-arm64.zip'
                    (attachments / archive).write_bytes(b'synthetic archive')
                    result = preview.verify_zip(attachments, archive, [], {'version': version, 'build': build},
                                                IDENTITY, check, name, {}, source=frozen, source_pin=pin)
                    self.assertEqual(result, {'marker': 'frozen source'})
                    self.assertFalse((attachments / preview.artifacts.MANIFEST).exists())
                (frozen / 'scripts/fixture_dependency.py').write_text('MARKER = "changed"\n')
                with self.assertRaisesRegex(ValueError, 'frozen source changed'):
                    preview.verify_zip(attachments, archive, [], {'version': version, 'build': build},
                                       IDENTITY, check, name, {}, source=frozen, source_pin=pin)

    @unittest.skipUnless(sys.platform == 'darwin', 'preview uses macOS private staging')
    def test_cargo_metadata_ignores_caller_and_output_ancestor_configs(self):
        if shutil.which('rustup'):
            rust_bin = Path(subprocess.check_output(['rustup', 'which', 'rustc'], text=True).strip()).parent
        else:
            rust_bin = Path(shutil.which('cargo')).parent
        with tempfile.TemporaryDirectory() as temp, preview.build_directory() as stage:
            caller = Path(temp).resolve()
            output = caller / 'output'
            output.mkdir()
            cargo_env = preview.build_env(stage, rust_bin, caller)
            # Observe the config-selected path rather than overriding it in this probe.
            del cargo_env['CARGO_TARGET_DIR']

            def actual_target(directory):
                directory.mkdir()
                (directory / 'Cargo.toml').write_text('[package]\nname = "preview-fixture"\nversion = "0.0.0"\n')
                (directory / 'src').mkdir()
                (directory / 'src/lib.rs').touch()
                metadata = subprocess.check_output(['cargo', 'metadata', '--offline', '--no-deps', '--format-version', '1'],
                                                   cwd=directory, env=cargo_env, timeout=30)
                return Path(json.loads(metadata)['target_directory'])

            for parent, filename in ((caller, 'config'), (output, 'config.toml')):
                (parent / '.cargo').mkdir()
                marker = parent / 'inherited-target'
                (parent / '.cargo' / filename).write_text(f'[build]\ntarget-dir = {json.dumps(str(marker))}\n')
                self.assertEqual(actual_target(parent / 'control'), marker)
                self.assertFalse(marker.exists())
            for name in ('source', 'previous-source'):
                source = stage / name
                self.assertEqual(actual_target(source), source / 'target')
            (stage / '.cargo').mkdir()
            (stage / '.cargo/config.toml').write_text('[build]\ntarget-dir = "synthetic"\n')
            with self.assertRaisesRegex(ValueError, 'unfrozen ancestor Cargo configuration'):
                preview.check_cargo_ancestors(stage)

    def test_packager_preview_cannot_build_or_default_to_a_destination(self):
        for args in (['--preview'], ['--preview', '--skip-build']):
            result = subprocess.run(['/bin/bash', str(ROOT / 'scripts/package_app.sh'), *args],
                                    env={}, capture_output=True, text=True)
            self.assertEqual(result.returncode, 2)
            self.assertIn('use preview_macos.py', result.stderr)
