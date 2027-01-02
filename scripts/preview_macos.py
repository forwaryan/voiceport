#!/usr/bin/env python3
"""Build and verify an unpublished, locally certificate-signed macOS preview."""
import argparse
from contextlib import contextmanager
import io
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import struct
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import zipfile

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import macos_artifacts as artifacts
from macos_artifacts import require
from product_inventory import inventory
from release_macos import real_path
from signing_identity import FINGERPRINT
from verification_run import full_suite_lock, run_check, termination_signals, write_report

ROOT = artifacts.bundle.ROOT
APP = 'VoicePort.app'
INSTALL = 'INSTALL.zh-CN.md'
SUMS = 'SHA256SUMS.txt'
UPDATE_TEST = 'app_update::install::tests::signed_update_stages_privately_and_replaces_only_the_current_bundle'
SYSTEM_PATH = '/usr/bin:/bin:/usr/sbin:/sbin'
CARGO_CONFIGS = ('.cargo/config', '.cargo/config.toml')
HOST_PATH = re.compile(rb'/(?:Users|home)/[A-Za-z0-9_.-]+/|/(?:private/)?var/folders/[A-Za-z0-9_.-]{2}/[A-Za-z0-9_.-]{10,}/')


def source_inventory(directory):
    return {'inventory_sha256': inventory(directory, macos=True)['sha256'],
            'cargo_configs': {name: artifacts.read_file(directory / name) for name in CARGO_CONFIGS
                              if os.path.lexists(directory / name)}}


def check_frozen(directory, pin):
    for key, actual in source_inventory(directory).items():
        require(actual == pin[key], f'frozen source changed during preview: {key}')


def check_cargo_ancestors(directory):
    # HOME and CARGO_HOME do not constrain Cargo's working-directory search.
    for parent in (directory, *directory.parents):
        for name in CARGO_CONFIGS:
            require(not os.path.lexists(parent / name), f'unfrozen ancestor Cargo configuration: {parent / name}')


@contextmanager
def build_directory():
    with tempfile.TemporaryDirectory(prefix='voiceport-preview-', dir='/private/tmp') as temp:
        stage = Path(temp)
        check_cargo_ancestors(stage)
        yield stage


def freeze(ref, directory, env):
    commit = subprocess.check_output(['git', 'rev-parse', '--verify', '--end-of-options', ref + '^{commit}'],
                                     cwd=ROOT, env=env, text=True, timeout=30).strip()
    tree = subprocess.check_output(['git', 'rev-parse', commit + '^{tree}'],
                                   cwd=ROOT, env=env, text=True, timeout=30).strip()
    archive = directory.with_suffix('.tar')
    with archive.open('xb') as stream:
        subprocess.run(['git', 'archive', '--format=tar', commit], cwd=ROOT, env=env, check=True,
                       stdout=stream, timeout=60)
    directory.mkdir()
    with tarfile.open(archive, 'r:') as source:
        members = source.getmembers()
        require(all(member.isfile() or member.isdir() for member in members),
                'frozen source contains a link or special file')
        source.extractall(directory, filter='data')
    info = plistlib.loads((directory / 'resources/Info.plist').read_bytes())
    version, build = info['CFBundleShortVersionString'], info['CFBundleVersion']
    workspace = tomllib.loads((directory / 'Cargo.toml').read_text(encoding='utf-8'))
    require(workspace['workspace']['package']['version'] == version, 'source App/Cargo version mismatch')
    return {'commit': commit, 'tree': tree, 'archive': artifacts.read_file(archive),
            'version': version, 'build': build, **source_inventory(directory)}


def build_env(stage, rust_bin, login_home):
    home, temporary, cargo = (stage / name for name in ('home', 'tmp', 'cargo'))
    for directory in (home, temporary, cargo):
        directory.mkdir(mode=0o700)
    return {'PATH': os.pathsep.join((str(rust_bin), str(Path(sys.executable).parent), SYSTEM_PATH)),
            'HOME': str(home), 'TMPDIR': str(temporary), 'CARGO_HOME': str(cargo),
            'CARGO_TARGET_DIR': str(stage / 'target'), 'CARGO_NET_OFFLINE': 'true',
            'CARGO_BUILD_JOBS': '2', 'CARGO_INCREMENTAL': '0', 'MACOSX_DEPLOYMENT_TARGET': '13.0',
            'CARGO_ENCODED_RUSTFLAGS': '\x1f'.join([f'--remap-path-prefix={login_home}=/build-home',
                                                  f'--remap-path-prefix={stage}=/voiceport-build']),
            'LC_ALL': 'C'}


def signing_probe(stage, source, env, login_home, identity, check):
    signing_env = dict(env, VOICEPORT_PREVIEW_SIGNING_HOME=str(login_home), VOICEPORT_CODESIGN_IDENTITY=identity)
    selected = check('identity', [sys.executable, '-I', 'scripts/signing_identity.py', '--preview'],
                     cwd=source, env=signing_env, read_stdout=True, timeout=20).decode().strip()
    require(selected == identity, 'resolved signing fingerprint differs from the requested fingerprint')
    probe = stage / 'signing-probe'
    lipo = '/usr/bin/lipo'
    architectures = check('probe-architectures', [lipo, '-archs', '/usr/bin/true'],
                          env=env, read_stdout=True).split()
    architecture = 'arm64e' if b'arm64e' in architectures else 'arm64'
    check('probe-copy', [lipo, '/usr/bin/true', '-thin', architecture, '-output', probe], env=env)
    before = artifacts.read_file(probe)['sha256']
    check('probe-sign', ['/usr/bin/codesign', '--force', '--sign', identity, '--timestamp=none', probe],
          env=dict(env, HOME=str(login_home)), timeout=35)
    check('probe-verify', ['/usr/bin/codesign', '--verify', '--strict',
                           f'-R=certificate leaf = H"{identity}"', probe], env=env, timeout=30)
    after = artifacts.read_file(probe)['sha256']
    require(before != after, 'native probe signature did not change the probe bytes')
    return signing_env, {'architecture': architecture, 'before_sha256': before, 'signed_sha256': after}


def verify_zip(directory, archive, attachment_names, info, identity, check, name, env, *, source, source_pin,
               extract_to=None):
    check_frozen(source, source_pin)
    manifest = artifacts.write_manifest(directory, archive, attachment_names)
    command = [sys.executable, '-I', source / 'scripts/macos_artifacts.py', 'verify', directory,
               '--manifest-sha256', manifest, '--version', info['version'], '--build', info['build'],
               '--signature', 'preview', '--certificate-sha1', identity]
    if extract_to is not None:
        command.extend(['--extract-to', extract_to])
    output = check(name, command, cwd=source, env=env, read_stdout=True)
    (directory / artifacts.MANIFEST).unlink()
    return json.loads(output)


def pinned_gguf_libraries(source):
    # Same original transcribe.cpp distribution and five members as voiceport-macos/build.rs.
    path = source / 'crates/voiceport-macos/src/local_runtime/transcribe/darwin-arm64-metal-0.4.1.tgz'
    if not os.path.lexists(path):  # Earlier frozen releases have no GGUF engine. Scan every path.
        return []
    data = artifacts.read_file(path, artifacts.MAX_ZIP)
    require(artifacts.sha256(data) == 'f2825eb53a28ffc1ab5c12ad4fd1108f2e17e2ad3c4bc2dcb1c1c391edba890a',
            'unexpected GGUF archive SHA-256')
    with tarfile.open(fileobj=io.BytesIO(data), mode='r:gz') as archive:
        return [archive.extractfile(f'package/{name}.dylib').read() for name in
                ('libggml-base', 'libggml-cpu', 'libggml-metal', 'libggml', 'libtranscribe')]


def gguf_path_spans(body, libraries):
    # Attribute only the original matches at their exact offsets within each complete library.
    spans = set()
    for library in libraries:
        start = body.find(library)
        require(start >= 0, 'missing or modified embedded GGUF library')
        spans.update((start + match.start(), start + match.end()) for match in HOST_PATH.finditer(library))
    return spans


def scan_attachments(directory, data, private_paths, *, source=None):
    def scan(body, upstream=()):
        require(not any(path in body for path in literals)
                and all(match.span() in upstream for match in HOST_PATH.finditer(body)),
                'host path found in preview attachment')

    literals = [str(path).encode(encoding) for path in private_paths
                for encoding in ('utf-8', 'utf-16-le', 'utf-16-be')]
    libraries = pinned_gguf_libraries(source) if source is not None else []
    executables = {f'{APP}/Contents/MacOS/{name}' for name in ('voiceport-app', 'voiceport')}
    counts = {}
    raw_spans = set()
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        require(not archive.comment, 'unexpected ZIP comment')
        for member in archive.infolist():
            require(not member.filename.startswith('__MACOSX/'), 'unexpected ZIP metadata sidecar')
            for field in (member.orig_filename.encode(), member.comment, member.extra):
                scan(field)
            body = archive.read(member)
            if member.orig_filename not in executables or not libraries:
                scan(body)
                continue
            spans = gguf_path_spans(body, libraries)
            scan(body, spans)
            counts[member.filename] = len(spans)
            if member.compress_type == zipfile.ZIP_STORED:
                # Stored payloads also appear verbatim in the raw ZIP. Use local header lengths,
                # which can differ from the central directory, and verify the entire payload.
                name_len, extra_len = struct.unpack_from('<HH', data, member.header_offset + 26)
                offset = member.header_offset + 30 + name_len + extra_len
                require(data.startswith(body, offset), 'stored ZIP payload mismatch')
                raw_spans.update((offset + start, offset + end) for start, end in spans)
    scan(data, raw_spans)
    for name in (INSTALL, SUMS):
        scan((directory / name).read_bytes())
    return counts


def make_attachments(directory, archive, archive_sha256, version):
    (directory / INSTALL).write_text(f'''# VoicePort {version} macOS arm64 本机预览

适用于 Apple 芯片 Mac，系统须为 macOS 13.0 或更新版本。此预览使用本机证书签名，未提交 Apple 公证，macOS 可能阻止打开。

1. 将三件附件放在同一目录，运行 `shasum -a 256 -c SHA256SUMS.txt`。两项均须显示 `OK`。
2. 将 `{archive}` 解压到独立目录。加载或安装前，先确认包的来源与签名身份。
3. 更新已有安装时，先保存听写结果并正常退出 VoicePort。使用原安装位置和相同签名身份。安装步骤见项目的《macOS 更新与权限身份》。
''', encoding='utf-8')
    install_sha256 = artifacts.read_file(directory / INSTALL)['sha256']
    (directory / SUMS).write_text(f'{archive_sha256}  {archive}\n{install_sha256}  {INSTALL}\n', encoding='ascii')


def preview_environment(args):
    require(sys.platform == 'darwin' and platform.machine() == 'arm64', 'preview requires native arm64 macOS')
    require(FINGERPRINT.fullmatch(args.identity), 'preview requires a 40-digit certificate SHA-1 fingerprint')
    require(args.signing_home.is_absolute(), 'preview requires an explicit absolute signing login HOME')
    login_home = args.signing_home.resolve(strict=True)
    rust_bin = args.rust_bin.resolve(strict=True)
    require(all(os.access(rust_bin / name, os.X_OK) for name in ('cargo', 'rustc')), 'real Cargo and rustc are required')
    return args.identity.upper(), login_home, rust_bin


def preflight(args):
    identity, login_home, rust_bin = preview_environment(args)
    with build_directory() as stage:
        env = build_env(stage, rust_bin, login_home)

        def check(name, argv, *, cwd=stage, env, read_stdout=False, timeout=30):
            result, output = run_check(argv, stage / f'{name}.out', stage / f'{name}.err',
                                       cwd=cwd, env=env, read_stdout=read_stdout, timeout=timeout)
            if not result['passed']:
                detail = (stage / f'{name}.err').read_text(errors='replace').strip()
                raise ValueError(f"{name} failed ({result['status']}, exit {result['exit_code']}): {detail}")
            return output

        versions = {}
        for tool in ('rustc', 'cargo'):
            report = check(tool, [rust_bin / tool, '--version', '--verbose'], env=env, read_stdout=True).decode()
            require(report.startswith(f'{tool} ') and 'host: aarch64-apple-darwin' in report.splitlines(),
                    f'{tool} did not identify a native aarch64-apple-darwin toolchain')
            versions[tool] = report.splitlines()[0]
        _, probe = signing_probe(stage, ROOT, env, login_home, identity, check)
    return {'status': 'preflight-passed', 'toolchain': versions, 'certificate_sha1': identity, 'signing_probe': probe}


def prepare(args):
    identity, login_home, rust_bin = preview_environment(args)
    require(artifacts.valid_sha256(args.previous_sha256), 'previous ZIP requires its trusted lowercase SHA-256')
    output = real_path(args.output)
    require(not os.path.lexists(output), 'preview output already exists')
    previous_path = args.previous_zip.absolute()
    registry = args.cargo_registry.resolve(strict=True)
    require(registry.is_dir(), 'cached Cargo registry directory is required')
    with termination_signals(), full_suite_lock(ROOT):
        output.mkdir(mode=0o700)
        receipt = {'schema_version': 1, 'status': 'preparing', 'notarization': 'not_performed',
                   'certificate_sha1': identity, 'signing_context': 'login_home_security_lookup_and_fixed_fingerprint_signing',
                   'checks': {}}
        receipt_path = output / 'preview.json'
        print(f'Private preview receipt: {receipt_path}', file=sys.stderr, flush=True)

        def check(name, argv, *, cwd=ROOT, **kwargs):
            receipt['checks'][name] = {'status': 'intent', 'argv': list(map(str, argv))}
            write_report(receipt_path, receipt)
            result, stdout = run_check(argv, output / (name + '.out'), output / (name + '.err'), cwd=cwd, **kwargs)
            receipt['checks'][name] = result
            write_report(receipt_path, receipt)
            require(result['passed'], f"{name} failed ({result['status']}, exit {result['exit_code']})")
            return stdout

        try:
            write_report(receipt_path, receipt)
            with build_directory() as stage, tempfile.TemporaryDirectory(prefix='.publish-', dir=output) as publish:
                env = build_env(stage, rust_bin, login_home)
                source, previous_source = stage / 'source', stage / 'previous-source'
                release = receipt['source'] = freeze(args.source, source, env)
                previous = receipt['previous_source'] = freeze(args.previous_source, previous_source, env)
                version, build = release['version'], release['build']
                for info in (release, previous):
                    artifacts.validate_identity_options(info['version'], info['build'], 'preview', identity, None)
                major, minor, patch = map(int, previous['version'].split('.'))
                require(version == f'{major}.{minor}.{patch + 1}' and int(build) > int(previous['build']),
                        'the previous updater fixture requires the next patch version and a higher build number')

                signing_env, receipt['signing_probe'] = signing_probe(stage, source, env, login_home, identity, check)

                old_data = artifacts.read_file(previous_path, artifacts.MAX_ZIP)
                require(artifacts.sha256(old_data) == args.previous_sha256, 'previous ZIP SHA-256 mismatch')
                old_attachments = stage / 'previous-attachments'
                old_attachments.mkdir()
                old_zip = old_attachments / f"VoicePort-v{previous['version']}-macos-arm64.zip"
                old_zip.write_bytes(old_data)
                verify_zip(old_attachments, old_zip.name, [], previous, identity, check, 'verify-previous', env,
                           source=source, source_pin=release)
                receipt['previous_archive_sha256'] = args.previous_sha256

                check('private-registry', ['/bin/cp', '-cR', registry, Path(env['CARGO_HOME']) / 'registry'], env=env)
                require(not any(path.is_symlink() for path in Path(env['CARGO_HOME']).rglob('*')),
                        'private Cargo registry contains a symlink')
                check_cargo_ancestors(stage)
                check('cold-build', ['cargo', 'build', '--workspace', '--release', '--locked', '--offline'],
                      cwd=source, env=env, timeout=1200)
                check_cargo_ancestors(stage)
                check_frozen(source, release)
                app = stage / APP
                packaged = check('package', ['/bin/bash', 'scripts/package_app.sh', '--skip-build', '--preview'],
                                 cwd=source, env=dict(signing_env, VOICEPORT_APP_DIRECTORY=str(app)),
                                 timeout=240, read_stdout=True)
                correspondence = [line for line in packaged.splitlines() if line.startswith(b'{')]
                require(len(correspondence) == 1, 'packager did not return one bundle correspondence receipt')
                receipt['package_correspondence'] = json.loads(correspondence[0])

                # Keep the final rename on the output filesystem, even if /private/tmp is elsewhere.
                attachments = Path(publish) / 'attachments'
                attachments.mkdir(mode=0o700)
                archive = f'VoicePort-v{version}-macos-arm64.zip'
                candidate = attachments / archive
                check('archive', ['/usr/bin/ditto', '-c', '-k', '--norsrc', '--noextattr', '--noacl', '--noqtn',
                                  '--keepParent', app, candidate], env=env)
                data = artifacts.read_file(candidate, artifacts.MAX_ZIP)
                candidate_sha = artifacts.sha256(data)
                final_app = stage / 'extracted-preview' / APP
                final_app.parent.mkdir()
                make_attachments(attachments, archive, candidate_sha, version)
                verified = verify_zip(attachments, archive, [INSTALL, SUMS], release, identity, check, 'verify-preview', env,
                                      source=source, source_pin=release, extract_to=final_app)
                require(verified['files'][archive]['sha256'] == candidate_sha, 'ZIP differs from the verified archive')
                receipt['upstream_host_path_counts'] = scan_attachments(
                    attachments, data, (ROOT, login_home, stage, output, rust_bin, registry), source=source)
                for name, key in [('voiceport-app', 'main_sha256'), ('voiceport', 'cli_sha256')]:
                    require(artifacts.read_file(final_app / 'Contents/MacOS' / name)['sha256']
                            == receipt['package_correspondence'][key], 'archived executable differs from the checked package')
                cli = final_app / 'Contents/MacOS/voiceport'
                cli_version = check('cli-version', [cli, '--json', '--version'], env=env, read_stdout=True)
                require(json.loads(cli_version)['data']['version'] == version, 'archived CLI version mismatch')
                receipt.update(archive=archive, archive_sha256=candidate_sha, cli_version=version,
                               privacy_scan='passed', signature='preview')

                update_env = dict(env, CARGO_TARGET_DIR=str(stage / 'previous-target'), CARGO_PROFILE_TEST_DEBUG='0',
                                  VOICEPORT_TEST_RELEASE_ZIP=str(old_zip), VOICEPORT_TEST_UPDATE_ZIP=str(candidate))
                require(artifacts.read_file(candidate)['sha256'] == candidate_sha, 'preview ZIP changed before upgrade test')
                check_cargo_ancestors(stage)
                check_frozen(previous_source, previous)
                result = check('upgrade-rollback', ['cargo', 'test', '--offline', '--locked', '-p', 'voiceport-macos',
                               '--lib', UPDATE_TEST, '--', '--exact', '--ignored'], cwd=previous_source,
                               env=update_env, timeout=900, marker=f'test {UPDATE_TEST} ... ok', read_stdout=True)
                require(b'1 passed; 0 failed; 0 ignored' in result, 'exact previous updater fixture did not pass')
                require(artifacts.read_file(old_zip)['sha256'] == args.previous_sha256, 'upgrade fixture ZIP changed')
                for directory, pin in ((source, release), (previous_source, previous)):
                    check_frozen(directory, pin)

                artifacts.exact_directory(attachments, [archive, INSTALL, SUMS])
                receipt['attachments'] = {name: artifacts.read_file(attachments / name) for name in (archive, INSTALL, SUMS)}
                require(receipt['attachments'] == verified['files'], 'verified preview attachments changed')
                receipt['status'] = 'verified'
                write_report(receipt_path, receipt)
                artifacts.publish_new_directory(attachments, output / 'attachments')
            receipt['status'] = 'ready'
        except BaseException as error:
            receipt.update(status='failed', error=str(error) or type(error).__name__)
            raise
        finally:
            write_report(receipt_path, receipt)
    return receipt_path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--preflight', action='store_true', help='probe native Rust and signing without building')
    parser.add_argument('output', type=Path, nargs='?', help='unused private run directory with an existing parent')
    parser.add_argument('--source', default='HEAD', help='committed candidate source (default: HEAD)')
    parser.add_argument('--previous-source', help='commit or tag for the previous updater fixture')
    parser.add_argument('--previous-zip', type=Path)
    parser.add_argument('--previous-sha256')
    parser.add_argument('--identity', required=True, help='40 hexadecimal digits from the existing signing certificate')
    parser.add_argument('--signing-home', type=Path, required=True, help='current account login HOME')
    parser.add_argument('--rust-bin', type=Path, required=True, help='actual native Rust toolchain bin directory')
    parser.add_argument('--cargo-registry', type=Path,
                        default=Path(os.environ.get('CARGO_HOME', Path.home() / '.cargo')) / 'registry')
    args = parser.parse_args()
    package_inputs = (args.output, args.previous_source, args.previous_zip, args.previous_sha256)
    if args.preflight and any(package_inputs):
        parser.error('--preflight does not take a package output or previous version inputs')
    if not args.preflight and not all(package_inputs):
        parser.error('packaging requires output, --previous-source, --previous-zip and --previous-sha256')
    try:
        if args.preflight:
            result = preflight(args)
        else:
            path = prepare(args)
            receipt = json.loads(path.read_bytes())
            source = receipt['source']
            result = {'status': receipt['status'], 'receipt': str(path), 'commit': source['commit'],
                      'version': source['version'], 'build': source['build']}
        print(json.dumps(result), flush=True)
    except (OSError, ValueError, AssertionError, KeyError, tarfile.TarError, zipfile.BadZipFile,
            subprocess.SubprocessError, KeyboardInterrupt) as error:
        print(f'Preview failed: {str(error) or type(error).__name__}', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
