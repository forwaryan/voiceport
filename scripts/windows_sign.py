"""Sign a reviewed Windows preview in an isolated staging directory, without publishing it."""

import argparse
import io
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import windows_preview as preview


# Bind the executable, guide and all license material to the reviewed unsigned build.
UNSIGNED_SHA256 = 'eeb1e6b6e7f61acba9c4dd157ee13f844cb5568ad1977eda0f957b13bea85948'
SIGNED_NAME = f'{preview.NAME}-signed'
TIMESTAMP = 'http://timestamp.digicert.com'


def read_preview(path):
    data = path.read_bytes()
    if preview.digest(data) != UNSIGNED_SHA256:
        raise ValueError('unexpected unsigned preview SHA-256')
    prefix = preview.NAME + '/'
    with zipfile.ZipFile(io.BytesIO(data)) as bundle:
        names = bundle.namelist()
        if len(set(names)) != len(names) or not all(name.startswith(prefix) for name in names):
            raise ValueError('unexpected unsigned preview members')
        files = {name.removeprefix(prefix): bundle.read(name) for name in names}
    if files.pop('SHA256SUMS') != preview.checksums(files) or files['README.zh-CN.md'] != preview.guide():
        raise ValueError('unsigned preview manifest or guide mismatch')
    return files


def powershell(command, **variables):
    return subprocess.check_output(
        ['pwsh', '-NoProfile', '-NonInteractive', '-Command', "$ErrorActionPreference = 'Stop'\n" + command],
        env=dict(os.environ, **variables), text=True,
    ).strip()


def select_certificate(certificate):
    # SignTool selects by SHA-1 thumbprint. Resolve it from the approved public SHA-256 pin first.
    thumbprint = powershell('''
        $matchesByHash = @(Get-ChildItem Cert:\\CurrentUser\\My -CodeSigningCert | Where-Object {
            $_.GetCertHashString([Security.Cryptography.HashAlgorithmName]::SHA256) -eq $env:VOICEPORT_CERT
        })
        if ($matchesByHash.Count -ne 1) { throw 'Expected one approved code signing certificate' }
        $matchesByHash[0].Thumbprint
    ''', VOICEPORT_CERT=certificate)
    if not re.fullmatch('[0-9A-Fa-f]{40}', thumbprint):
        raise ValueError('unexpected certificate thumbprint')
    return thumbprint


def verify_signed(path, signtool, certificate):
    # /tw reports a missing timestamp as a warning (exit 2). Require exit 0 for every signature.
    subprocess.run([signtool, 'verify', '/pa', '/all', '/tw', '/v', path], check=True)
    signer = powershell('''
        $signature = Get-AuthenticodeSignature -LiteralPath $env:VOICEPORT_EXE
        if ($signature.Status -ne 'Valid' -or $signature.SignatureType -ne 'Authenticode' -or
            !$signature.SignerCertificate -or !$signature.TimeStamperCertificate) {
            throw 'Expected trusted embedded Authenticode signature and timestamp'
        }
        $signature.SignerCertificate.GetCertHashString([Security.Cryptography.HashAlgorithmName]::SHA256)
    ''', VOICEPORT_EXE=str(path))
    if signer.upper() != certificate:
        raise ValueError('unexpected Authenticode signer')
    print(f'Authenticode: Valid, timestamp verified, certificate SHA-256={certificate}')


def sign_preview(source, destination, signtool, certificate):
    if sys.platform != 'win32':
        raise ValueError('Windows is required for Authenticode signing')
    if not re.fullmatch('[0-9A-Fa-f]{64}', certificate):
        raise ValueError('expected a SHA-256 certificate fingerprint')
    certificate = certificate.upper()
    if destination.exists() or destination.is_symlink():
        raise FileExistsError(destination)
    files = read_preview(source)
    with tempfile.TemporaryDirectory(dir=destination.parent) as temp:
        exe = Path(temp) / preview.EXE
        exe.write_bytes(files[preview.EXE])
        preview.verify_unsigned(exe)
        thumbprint = select_certificate(certificate)
        subprocess.run([signtool, 'sign', '/sha1', thumbprint, '/fd', 'SHA256',
                        '/tr', TIMESTAMP, '/td', 'SHA256', exe], check=True)

        def verify(path):
            verify_signed(path, signtool, certificate)

        verify(exe)
        files[preview.EXE] = exe.read_bytes()
        files['README.zh-CN.md'] = preview.guide(SIGNED_NAME, certificate)
        candidate = Path(temp) / 'candidate'
        preview.write_preview(files, candidate, SIGNED_NAME, verify)
        candidate.rename(destination)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path, help='reviewed unsigned ZIP')
    parser.add_argument('destination', type=Path, help='new output directory under an existing parent')
    parser.add_argument('--signtool', required=True, type=Path, help='Windows SDK signtool.exe path')
    parser.add_argument('--certificate-sha256', required=True, help='approved public signing certificate SHA-256')
    args = parser.parse_args()
    sign_preview(args.source, args.destination, args.signtool.resolve(strict=True), args.certificate_sha256)


if __name__ == '__main__':
    main()
