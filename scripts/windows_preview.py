"""Build the one Windows preview from its original source after native CI passes."""

import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tomllib
import zipfile


SOURCE = '607049693d9e7e604a40190bcb4d7a83a42faf1a'
TREE = 'c569d562dcda0e2602f910f692c443de132ca922'
TARGET = 'x86_64-pc-windows-msvc'
VERSION = '0.3.58'
NAME = f'VoicePort-windows-v{VERSION}-preview.1-x64'
EXE = 'voiceport-windows.exe'
CARGO_HOME = Path(os.environ.get('CARGO_HOME', Path.home() / '.cargo'))


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def digest(data):
    return hashlib.sha256(data).hexdigest()


def checkout(root):
    pr = json.loads(Path(os.environ['GITHUB_EVENT_PATH']).read_bytes())['pull_request']
    expected = f"{os.environ['GITHUB_SHA']} {SOURCE} {pr['head']['sha']}"
    if output('git', 'show', '-s', '--format=%H %P', 'HEAD') != expected:
        raise ValueError('unexpected PR merge parents')
    if output('git', 'rev-parse', f'{SOURCE}^{{tree}}') != TREE:
        raise ValueError('source tree mismatch')
    subprocess.run(['git', 'diff', '--exit-code', SOURCE, 'HEAD', '--', '.',
                    ':(exclude).github/workflows/windows-ci.yml', ':(exclude)docs/WINDOWS.md',
                    ':(exclude)scripts/windows_preview.py'], check=True)
    # Keep the release build and its inputs outside the PR checkout and CI target cache.
    subprocess.run(['git', '-c', 'core.autocrlf=false', 'worktree', 'add', '--detach', root, SOURCE],
                   check=True)
    print(f'source={SOURCE} tree={TREE} target={TARGET} python={sys.version.split()[0]}')


def build(root):
    flags = ['-Ctarget-feature=+crt-static']
    for path, replacement in [(root, '/source'), (CARGO_HOME, '/cargo'), (Path.home(), '/build-home')]:
        flags.append(f'--remap-path-prefix={path}={replacement}')
    env = dict(os.environ, CARGO_ENCODED_RUSTFLAGS='\x1f'.join(flags), CARGO_PROFILE_RELEASE_STRIP='symbols',
               CARGO_TARGET_DIR=str(root / 'target'))
    subprocess.run(['cargo', 'build', '--release', '--locked', '--offline', '--target', TARGET,
                    '-p', 'voiceport-windows', '--bin', 'voiceport-windows'], cwd=root, env=env, check=True)
    return (root / 'target' / TARGET / 'release' / EXE).read_bytes()


def windows_licenses(package, checksum):
    archive, = (CARGO_HOME / 'registry/cache').glob(f'*/{package}.crate')
    if digest(archive.read_bytes()) != checksum:
        raise ValueError(f'archive checksum mismatch: {package}')
    with tarfile.open(archive) as crate:
        for name in ('license-mit', 'license-apache-2.0'):
            data = crate.extractfile(f'{package}/{name}').read()
            if not data:
                raise ValueError(f'empty license: {package}/{name}')
            yield f'crates/{package}/{name}', data


def materials(root):
    # Normal and build edges include proc macros, exclude test-only dependencies and
    # avoid treating the entire workspace's macOS graph as Windows runtime material.
    graph = subprocess.check_output(['cargo', 'tree', '--locked', '--offline', '--color', 'never',
                                     '--target', TARGET, '-p', 'voiceport-windows', '--edges', 'normal,build',
                                     '--prefix', 'none', '--format', '{p}|{l}'], cwd=root, text=True)
    packages = {}
    for line in graph.splitlines():
        identity, license_id = line.removesuffix(' (*)').split('|')
        name, version, *_ = identity.split()
        packages[f'{name}-{version.removeprefix("v")}'] = license_id
    for name in ('voiceport-windows', 'voiceport-control', 'voiceport-core'):
        if packages.pop(f'{name}-{VERSION}') != 'MIT':
            raise ValueError(f'unexpected workspace license: {name}')

    directory = root / 'resources/third-party'
    manifest = json.loads((directory / 'manifest.json').read_bytes())
    for path, checksum in manifest['build_inputs'].items():
        if digest((root / path).read_bytes()) != checksum:
            raise ValueError(f'stale license inputs: {path}')
    reviewed = {f"{p['name']}-{p['version']}": p for p in manifest['packages']}
    lock = tomllib.loads((root / 'Cargo.lock').read_text(encoding='utf-8'))
    checksums = {f"{p['name']}-{p['version']}": p['checksum'] for p in lock['package'] if 'checksum' in p}
    files = {}
    rows = []
    for package, declared in sorted(packages.items()):
        checksum = checksums[package]
        if package in ('windows-link-0.2.1', 'windows-sys-0.61.2'):
            if declared != 'MIT OR Apache-2.0':
                raise ValueError(f'unexpected Windows license: {package}')
            files.update(windows_licenses(package, checksum))
            selection = 'MIT'
        else:
            entry = reviewed[package]
            if not entry['materials'] or declared != entry['declared_spdx']:
                raise ValueError(f'unreviewed license: {package}')
            selection = entry['selection']
            for item in entry['materials']:
                path = item['path']
                data = (directory / path).read_bytes()
                if digest(data) != item['sha256']:
                    raise ValueError(f'license material mismatch: {path}')
                files[path] = data
        rows.append(f'{package}\t{declared}\t{selection}\t{checksum}')
    print(f'Windows normal/build graph: {len(rows)} dependencies, {len(files)} materials')
    files['DEPENDENCIES.tsv'] = ('package\tdeclared\tselected\tcrate_sha256\n' + '\n'.join(rows) + '\n').encode()
    return files


def guide(name=NAME, certificate=None):
    signature = '本包未签名。'
    if certificate:
        signature = f'程序已通过 Windows Authenticode 和时间戳验证。签名证书 SHA-256 为 `{certificate}`。'
    return f'''# VoicePort Windows x64 便携预览

预览版本 `windows-v{VERSION}-preview.1`，程序版本 `{VERSION}`，源码提交 `{SOURCE}`。
{signature}使用前在下载目录运行 `Get-FileHash -Algorithm SHA256 .\\{name}.zip`，核对 `SHA256SUMS` 中同名文件的摘要。

1. 在 Windows x64 桌面完整解压 ZIP，进入包含 `voiceport-windows.exe` 的文件夹，打开 PowerShell。运行 `.\\{EXE} --help` 查看帮助，运行 `.\\{EXE} --smoke-test` 做离线自检。
2. 执行 `.\\{EXE} --run` 打开通知区域托盘，保持终端开启。直接双击程序会退出。启动时不会录音。
3. 点击托盘图标，选择 **Start dictation** 开始，选择 **Stop and transcribe** 结束并提交。也可用 **Ctrl+Alt+Space** 切换。快捷键冲突时使用菜单。单次录音最长 180 秒。
4. 转写成功后选择 **Copy result manually**，在目标应用按 **Ctrl+V** 粘贴。转写失败可选 **Retry transcription**。用 **Cancel** 取消，选 **Exit** 退出。

录音需要可用的 WinMM 麦克风、桌面应用麦克风权限和通过权限检查的本地固定 NTFS 存储。录音位于 `%LOCALAPPDATA%\\VoicePort-recordings-v1`，取消或退出后文件仍可能保留。诊断记录位于 `%LOCALAPPDATA%\\VoicePort\\diagnostics\\default`。

转写需要联网和有效的 Codex ChatGPT 登录。程序读取 `%CODEX_HOME%\\auth.json`，未设置时使用 `%USERPROFILE%\\.codex\\auth.json`。停止录音后会向 `https://chatgpt.com/backend-api/transcribe` 上传录音。请勿分享登录文件。

项目许可见 `LICENSE`，第三方声明见 `THIRD_PARTY_NOTICES.md`，Windows 依赖及许可材料见 `third-party/`。
'''.encode()


def verify_unsigned(path):
    signature = subprocess.check_output(
        ['pwsh', '-NoProfile', '-Command', '(Get-AuthenticodeSignature -LiteralPath $env:VOICEPORT_EXE).Status'],
        env=dict(os.environ, VOICEPORT_EXE=str(path)), text=True,
    ).strip()
    if signature != 'NotSigned':
        raise ValueError(f'unexpected Authenticode status: {signature}')
    print(f'Authenticode: {signature}')


def verify_executable(path, verify_signature):
    verify_signature(path)
    llvm = Path(os.environ['ProgramFiles']) / 'LLVM/bin/llvm-readobj.exe'
    report = output(llvm, '--file-headers', '--coff-imports', path)
    imports = re.findall(r'^\s+Name: (\S+\.dll)$', report, re.I | re.M)
    if 'IMAGE_FILE_MACHINE_AMD64' not in report or not imports:
        raise ValueError('expected an x64 PE with imports')
    print('PE AMD64 imports:', ', '.join(imports))
    if any(re.match(r'(vcruntime|msvcp|msvcr|libgcc|libstdc\+\+|libwinpthread)', dll, re.I) for dll in imports):
        raise ValueError('unexpected external compiler runtime')
    for flag, expected in [('--help', 'Copy results manually.'), ('--smoke-test', 'No-I/O adapter smoke: Idle;')]:
        result = subprocess.check_output([path, flag], cwd=path.parent, text=True, timeout=20)
        if expected not in result:
            raise ValueError(f'unexpected {flag} output')
        print(result.strip())


def package(root, destination, executable):
    files = {EXE: executable, 'README.zh-CN.md': guide(), 'LICENSE': (root / 'LICENSE').read_bytes()}
    notices = (root / 'THIRD_PARTY_NOTICES.md').read_bytes().split(b'## sherpa-onnx C interface')[0]
    if b'## GPT Voice' not in notices:
        raise ValueError('missing GPT Voice attribution')
    files['THIRD_PARTY_NOTICES.md'] = notices
    files.update({f'third-party/{path}': data for path, data in materials(root).items()})
    write_preview(files, destination, NAME, verify_unsigned)


def checksums(files):
    return ''.join(f'{digest(data)}  {path}\n' for path, data in sorted(files.items())).encode()


def write_preview(files, destination, name, verify_signature):
    destination.mkdir()
    files['SHA256SUMS'] = checksums(files)
    archive = destination / f'{name}.zip'
    with zipfile.ZipFile(archive, 'x', zipfile.ZIP_DEFLATED) as bundle:
        for path, data in sorted(files.items()):
            bundle.writestr(f'{name}/{path}', data)
    checksum = digest(archive.read_bytes())
    print(f'ZIP sha256={checksum} bytes={archive.stat().st_size} files={len(files)}')
    unpacked = destination.parent / 'unpacked'
    unpacked.mkdir()
    with zipfile.ZipFile(archive) as bundle:
        if bundle.namelist() != [f'{name}/{path}' for path in sorted(files)]:
            raise ValueError('unexpected ZIP members')
        bundle.extractall(unpacked)
    private = re.compile(rb'(?:[a-z]:[/\\]Users[/\\]|(?<![a-z0-9.])/(?:Users|home)/|[a-z]:[/\\]a[/\\]|'
                         rb'-----BEGIN [A-Z ]*PRIVATE KEY-----|gh[pousr]_[a-z0-9]{36}|github_pat_[a-z0-9_]{60,})', re.I)
    for path, expected in files.items():
        data = (unpacked / name / path).read_bytes()
        # The hash-checked ring test source contains two public example stack frames.
        scanned = data
        if path == 'third-party/crates/ring-0.17.14/src/testutil.rs':
            scanned = scanned.replace(b'C:\\Users\\Example\\example\\', b'')
        if data != expected or private.search(scanned) or private.search(scanned.replace(b'\0', b'')):
            raise ValueError(f'content mismatch or private data: {path}')
    print(f'Checked {len(files)} unpacked files against source bytes, private matches=0')
    verify_executable(unpacked / name / EXE, verify_signature)
    if digest(archive.read_bytes()) != checksum:
        raise ValueError('archive changed during checks')
    (destination / 'SHA256SUMS').write_bytes(f'{checksum}  {archive.name}\n'.encode())


if __name__ == '__main__':
    temp = Path(os.environ['RUNNER_TEMP'])
    source = temp / 'windows-source'
    checkout(source)
    package(source, temp / 'windows-preview', build(source))
