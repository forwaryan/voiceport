"""Build and compare two unsigned Windows release executables on a hosted runner."""

import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib

sys.path.insert(0, str(Path(__file__).resolve().parent))
import windows_preview as preview


def resource(version):
    if not re.fullmatch(r'\d+\.\d+\.\d+', version) or any(int(n) > 65535 for n in version.split('.')):
        raise ValueError('expected a three-part numeric Windows product version')
    number = version.replace('.', ',') + ',0'
    return f'''1 VERSIONINFO
FILEVERSION {number}
PRODUCTVERSION {number}
FILEOS 0x40004
FILETYPE 1
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "ProductName", "VoicePort"
            VALUE "ProductVersion", "{version}"
            VALUE "FileVersion", "{version}"
            VALUE "OriginalFilename", "{preview.EXE}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
'''


def build(root, target, compiler, version):
    target.mkdir()
    script = target / 'version.rc'
    script.write_text(resource(version), encoding='ascii')
    compiled = target / 'version.res'
    subprocess.run([compiler, '/nologo', '/fo', compiled, script], check=True)
    flags = ['-Ctarget-feature=+crt-static']
    for path, replacement in [(target, '/target'), (root, '/source'), (preview.CARGO_HOME, '/cargo'),
                              (Path.home(), '/build-home')]:
        flags.append(f'--remap-path-prefix={path}={replacement}')
    env = dict(os.environ, CARGO_ENCODED_RUSTFLAGS='\x1f'.join(flags), CARGO_PROFILE_RELEASE_STRIP='symbols',
               CARGO_TARGET_DIR=str(target), CARGO_INCREMENTAL='0')
    subprocess.run(['cargo', 'rustc', '--release', '--locked', '--offline', '--target', preview.TARGET,
                    '-p', 'voiceport-windows', '--bin', 'voiceport-windows', '--',
                    '-C', f'link-arg={compiled}', '-C', 'link-arg=/Brepro'], cwd=root, env=env, check=True)
    return target / preview.TARGET / 'release' / preview.EXE


def verify_metadata(path, version):
    fields = subprocess.check_output(['pwsh', '-NoProfile', '-NonInteractive', '-Command', '''
        $ErrorActionPreference = 'Stop'
        $v = (Get-Item -LiteralPath $env:VOICEPORT_EXE).VersionInfo
        $v.ProductName; $v.ProductVersion; $v.FileVersion; $v.OriginalFilename
        $v.ProductMajorPart; $v.ProductMinorPart; $v.ProductBuildPart; $v.ProductPrivatePart
    '''], env=dict(os.environ, VOICEPORT_EXE=str(path)), text=True).splitlines()
    if fields != ['VoicePort', version, version, preview.EXE, *version.split('.'), '0']:
        raise ValueError(f'unexpected PE version resource: {fields}')
    print(f'ProductName=VoicePort ProductVersion={version} OriginalFilename={preview.EXE}')


def main():
    root = Path(__file__).resolve().parents[1]
    temp = Path(os.environ['RUNNER_TEMP'])
    version = tomllib.loads((root / 'Cargo.toml').read_text(encoding='utf-8'))['workspace']['package']['version']
    compiler = Path(os.environ['VOICEPORT_RC'])
    print(f"source={preview.output('git', 'rev-parse', 'HEAD')} target={preview.TARGET} rc={compiler}")
    first = build(root, temp / 'windows-build-a', compiler, version)
    second = build(root, temp / 'windows-build-b', compiler, version)
    data = first.read_bytes()
    if data != second.read_bytes():
        raise ValueError('unsigned builds differ')
    verify_metadata(first, version)
    preview.verify_executable(first, preview.verify_unsigned)
    output = temp / 'windows-unsigned'
    output.mkdir()
    (output / preview.EXE).write_bytes(data)
    print(f'Identical unsigned builds: SHA256={preview.digest(data)} bytes={len(data)}')


if __name__ == '__main__':
    main()
