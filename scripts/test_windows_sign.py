"""Exercise the preview signing gates without a signing identity or a timestamp service."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import windows_sign as signing
import windows_preview as preview


CERT = 'A' * 64


class SigningTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        self.source = root / 'input.zip'
        self.destination = root / 'output'
        self.files = {preview.EXE: b'unsigned', 'README.zh-CN.md': preview.guide(), 'LICENSE': b'license'}
        with zipfile.ZipFile(self.source, 'x') as bundle:
            for name, data in self.files.items():
                bundle.writestr(f'{preview.NAME}/{name}', data)
            bundle.writestr(f'{preview.NAME}/SHA256SUMS', preview.checksums(self.files))
        self.args = (self.source, self.destination, 'signtool.exe', CERT)

    def test_reject_changed_source_before_signing(self):
        with patch.object(sys, 'platform', 'win32'), patch.object(signing, 'select_certificate') as select:
            with self.assertRaisesRegex(ValueError, 'unsigned preview SHA-256'):
                signing.sign_preview(*self.args)
            select.assert_not_called()
        self.assertFalse(self.destination.exists())

    def test_signed_bytes_and_failed_verification(self):
        original = self.source.read_bytes()
        for failure in ('sign', 'staged', 'extracted', None):
            with self.subTest(failure=failure):
                verified = []

                def sign(command, check):
                    self.assertTrue(check)
                    self.assertEqual(command[:-1], ['signtool.exe', 'sign', '/sha1', 'B' * 40, '/fd', 'SHA256',
                                                    '/tr', signing.TIMESTAMP, '/td', 'SHA256'])
                    command[-1].write_bytes(b'signed')
                    if failure == 'sign':
                        raise subprocess.CalledProcessError(2, command)

                def verify(path, tool, certificate):
                    self.assertEqual(path.read_bytes(), b'signed')
                    self.assertEqual(certificate, CERT)
                    verified.append(path)
                    if failure == ('staged' if len(verified) == 1 else 'extracted'):
                        raise ValueError('verification failed')

                with (patch.object(sys, 'platform', 'win32'),
                      patch.object(signing, 'UNSIGNED_SHA256', preview.digest(original)),
                      patch.object(preview, 'verify_unsigned'),
                      patch.object(signing, 'select_certificate', return_value='B' * 40),
                      patch.object(subprocess, 'run', sign), patch.object(signing, 'verify_signed', verify),
                      patch.dict(os.environ, ProgramFiles='test'),
                      patch.object(preview, 'output', return_value='IMAGE_FILE_MACHINE_AMD64\n Name: kernel32.dll'),
                      patch.object(subprocess, 'check_output', side_effect=['Copy results manually.',
                                                                          'No-I/O adapter smoke: Idle;'])):
                    if failure:
                        with self.assertRaises((ValueError, subprocess.CalledProcessError)):
                            signing.sign_preview(*self.args)
                        self.assertFalse(self.destination.exists())
                        continue
                    signing.sign_preview(*self.args)
                self.assertEqual(len(verified), 2)
                self.assertNotEqual(*verified)
                self.assertEqual(self.source.read_bytes(), original)
                archive = self.destination / f'{signing.SIGNED_NAME}.zip'
                self.assertEqual((self.destination / 'SHA256SUMS').read_bytes(),
                                 preview.checksums({archive.name: archive.read_bytes()}))
                with zipfile.ZipFile(archive) as bundle:
                    prefix = signing.SIGNED_NAME + '/'
                    files = {name: bundle.read(prefix + name) for name in self.files}
                    self.assertEqual(files[preview.EXE], b'signed')
                    self.assertEqual(files['LICENSE'], self.files['LICENSE'])
                    self.assertIn(CERT.encode(), files['README.zh-CN.md'])
                    self.assertEqual(bundle.read(prefix + 'SHA256SUMS'), preview.checksums(files))

    def test_warning_and_wrong_signer_are_fatal(self):
        with patch.object(subprocess, 'run') as run, patch.object(signing, 'powershell', return_value='B' * 64):
            with self.assertRaisesRegex(ValueError, 'unexpected Authenticode signer'):
                signing.verify_signed(self.source, 'signtool.exe', CERT)
            run.assert_called_once_with(['signtool.exe', 'verify', '/pa', '/all', '/tw', '/v', self.source],
                                        check=True)
            run.side_effect = subprocess.CalledProcessError(2, 'verify')
            with self.assertRaises(subprocess.CalledProcessError):
                signing.verify_signed(self.source, 'signtool.exe', CERT)

    @unittest.skipUnless(sys.platform == 'win32', 'requires the Windows SDK and trust store')
    def test_native_verification(self):
        tool = Path(os.environ['VOICEPORT_SIGNTOOL'])
        unsigned = Path('target') / preview.TARGET / 'debug' / preview.EXE
        preview.verify_unsigned(unsigned)
        with self.assertRaises(subprocess.CalledProcessError):
            signing.verify_signed(unsigned, tool, CERT)
        # The SDK tool is a signed reference for verification only. No signing keys are used.
        reference = self.destination.with_suffix('.exe')
        reference.write_bytes(tool.read_bytes())
        pin = signing.powershell('''
            $signer = (Get-AuthenticodeSignature -LiteralPath $env:VOICEPORT_EXE).SignerCertificate
            $signer.GetCertHashString([Security.Cryptography.HashAlgorithmName]::SHA256)
        ''', VOICEPORT_EXE=str(reference))
        signing.verify_signed(reference, tool, pin)
        with self.assertRaisesRegex(ValueError, 'unexpected Authenticode signer'):
            signing.verify_signed(reference, tool, CERT)
        data = bytearray(reference.read_bytes())
        data[2] ^= 1
        reference.write_bytes(data)
        with self.assertRaises(subprocess.CalledProcessError):
            signing.verify_signed(reference, tool, pin)


if __name__ == '__main__':
    unittest.main()
