import argparse
from contextlib import nullcontext
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'scripts'))
import preview_macos as preview

IDENTITY = 'A' * 40


class PreviewTests(unittest.TestCase):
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
            preview.make_attachments(directory, archive, '1.2.3')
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

    def test_packager_preview_cannot_build_or_default_to_a_destination(self):
        for args in (['--preview'], ['--preview', '--skip-build']):
            result = subprocess.run(['/bin/bash', str(ROOT / 'scripts/package_app.sh'), *args],
                                    env={}, capture_output=True, text=True)
            self.assertEqual(result.returncode, 2)
            self.assertIn('use preview_macos.py', result.stderr)
