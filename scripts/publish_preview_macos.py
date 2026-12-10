#!/usr/bin/env python3
"""Publish a verified VoicePort development preview, or verify its public release."""
import argparse
from contextlib import contextmanager
import fcntl
import json
import os
from pathlib import Path
import plistlib
import pwd
import re
import stat
import subprocess
import sys
import tempfile
import time
import tomllib
import zipfile

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import macos_artifacts as artifacts
from macos_artifacts import require
from preview_macos import APP, INSTALL, ROOT, SUMS
from release_macos import real_path
from verification_run import timestamp, write_report

REPO = 'forwaryan/voiceport'
WORKFLOWS = ('.github/workflows/ci.yml', '.github/workflows/windows-ci.yml')
SIGNED_CHECKS = ('probe-verify', 'verify-previous', 'cold-build', 'package', 'verify-preview',
                 'cli-version', 'upgrade-rollback')


def full_commit(value):
    return isinstance(value, str) and re.fullmatch(r'[0-9a-f]{40}', value) is not None


def json_file(path):
    return json.loads(artifacts.read_file(path, 1024 * 1024), object_pairs_hook=artifacts.unique_object)


def package_input(receipt_path, commit):
    require(full_commit(commit), 'supply the full lowercase merged commit SHA')
    receipt = json_file(receipt_path)
    source = receipt['source']
    version, build, identity = source['version'], source['build'], receipt['certificate_sha1']
    artifacts.validate_identity_options(version, build, 'preview', identity, None)
    require(receipt['schema_version'] == 1 and receipt['status'] == 'ready' and source['commit'] == commit
            and receipt['signature'] == 'preview' and receipt['notarization'] == 'not_performed'
            and receipt['privacy_scan'] == 'passed' and receipt['cli_version'] == version
            and artifacts.valid_sha256(receipt['previous_archive_sha256']),
            'expected a ready signed preview receipt for the merged commit')
    for name in SIGNED_CHECKS:
        check = receipt['checks'][name]
        require(check['passed'] is True and check['status'] == 'completed' and check['exit_code'] == 0
                and check['cleanup_confirmed'] is True and check['left_descendants'] is False,
                f'preview check did not pass: {name}')
    archive = f'VoicePort-v{version}-macos-arm64.zip'
    files = receipt['attachments']
    require(set(files) == {archive, INSTALL, SUMS} and receipt['archive'] == archive,
            'expected exactly the three development preview attachments')
    for name, facts in files.items():
        require(set(facts) == {'bytes', 'sha256'} and type(facts['bytes']) is int
                and 0 < facts['bytes'] <= artifacts.MAX_ZIP and artifacts.valid_sha256(facts['sha256']),
                f'invalid attachment evidence: {name}')
    require(receipt['archive_sha256'] == files[archive]['sha256'], 'archive SHA-256 evidence disagrees')
    return {'commit': commit, 'tag': f'v{version}', 'version': version, 'build': build,
            'certificate_sha1': identity, 'archive': archive, 'files': files}


def check_source(target):
    def git_file(name):
        return subprocess.check_output(['git', 'show', f"{target['commit']}:{name}"], cwd=ROOT, timeout=30)

    info = plistlib.loads(git_file('resources/Info.plist'))
    cargo = tomllib.loads(git_file('Cargo.toml').decode())
    require((info['CFBundleShortVersionString'], info['CFBundleVersion'], cargo['workspace']['package']['version'])
            == (target['version'], target['build'], target['version']), 'merged source version/build mismatch')


class Rejected(ValueError):
    """GitHub returned a definitive rejection rather than an uncertain write result."""


class GitHub:
    def __init__(self):
        self.calls = 0

    def api(self, route, *, pages=False, method='GET', payload=None, upload=None):
        self.calls += 1
        endpoint = route if upload is not None else f'repos/{REPO}/{route}'
        argv = ['gh', 'api', '--hostname', 'github.com', '--method', method, endpoint]
        if pages:
            argv += ['--paginate', '--slurp']
        if method != 'GET':
            argv += ['--include']
        if payload is not None:
            argv += ['--input', '-', '--header', 'Content-Type: application/json']
        if upload is not None:
            argv += ['--input', str(upload), '--header', 'Content-Type: application/octet-stream',
                     '--header', f'Content-Length: {upload.stat().st_size}']
        env = dict(os.environ, GH_PROMPT_DISABLED='1')
        env.pop('GH_DEBUG', None)
        result = subprocess.run(argv, env=env, cwd=ROOT, input=json.dumps(payload) if payload is not None else '',
                                capture_output=True, text=True, timeout=120)
        output = result.stdout
        if method != 'GET':
            headers, _, output = output.partition('\n\n')
            status = re.match(r'HTTP/\S+ (\d{3})\b', headers)
            if result.returncode and status and int(status[1]) in (400, 401, 403, 404, 413, 415, 422):
                raise Rejected(f'{method} returned HTTP {status[1]}: {result.stderr.strip()}')
        require(result.returncode == 0, f'{method} {route} failed: {result.stderr.strip()}')
        value = json.loads(output, object_pairs_hook=artifacts.unique_object)
        if pages:
            require(isinstance(value, list) and value, 'invalid GitHub page list')
        return value

    def main_ci(self, commit):
        comparison = self.api(f'compare/{commit}...main?per_page=1')
        require(comparison['status'] in ('ahead', 'identical') and comparison['merge_base_commit']['sha'] == commit,
                'preview source is outside remote main history')
        query = f'actions/runs?branch=main&event=push&head_sha={commit}&per_page=100'
        runs = [run for page in self.api(query, pages=True) for run in page['workflow_runs']]
        proofs = {}
        for path in WORKFLOWS:
            candidates = [run for run in runs if run['path'] == path and run['head_sha'] == commit
                          and run['head_branch'] == 'main' and run['event'] == 'push'
                          and run['head_repository']['full_name'] == REPO]
            require(len(candidates) == 1 and candidates[0]['status'] == 'completed'
                    and candidates[0]['conclusion'] == 'success', f'missing successful exact main CI: {path}')
            run = candidates[0]
            proofs[path] = {'run_id': run['id'], 'attempt': run['run_attempt']}
        return proofs

    def tag_commit(self, tag):
        refs = self.api(f'git/matching-refs/tags/{tag}')
        matches = [ref for ref in refs if ref['ref'] == f'refs/tags/{tag}']
        if not matches:
            return None
        require(len(matches) == 1, 'ambiguous tag ref')
        obj = matches[0]['object']
        for _ in range(8):
            require(full_commit(obj['sha']), 'invalid tag object SHA')
            if obj['type'] == 'commit':
                return obj['sha']
            require(obj['type'] == 'tag', 'tag does not refer to a commit')
            obj = self.api(f"git/tags/{obj['sha']}")['object']
        raise ValueError('tag annotation chain exceeds limit')

    def release_state(self, target):
        tag = target['tag']
        commit = self.tag_commit(tag)
        require(commit in (None, target['commit']), 'tag points to a different commit')
        pages = self.api('releases?per_page=100', pages=True)
        releases = [release for page in pages for release in page if release['tag_name'] == tag]
        require(len(releases) <= 1, 'more than one Release has this tag')
        if not releases:
            return None, set()
        release = releases[0]
        release_id = release['id']
        require(type(release_id) is int and release_id > 0 and release['prerelease'] is False
                and type(release['draft']) is bool, 'unexpected preview Release metadata')
        if commit is None:
            require(release['draft'] and release['target_commitish'] == target['commit'],
                    'draft does not pin the merged SHA or public tag is missing')
        assets = set()
        for page in self.api(f'releases/{release_id}/assets?per_page=100', pages=True):
            for asset in page:
                name = asset['name']
                require(name in target['files'] and name not in assets, f'unexpected or duplicate asset: {name}')
                check_asset(asset, name, target['files'][name])
                assets.add(name)
        return release, assets


def check_asset(asset, name, facts):
    require(asset['name'] == name and asset['state'] == 'uploaded' and asset['size'] == facts['bytes']
            and asset.get('digest') == f"sha256:{facts['sha256']}", f'conflicting asset state, size or digest: {name}')


@contextmanager
def publication_lock(root, tag):
    root = real_path(root)
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    folder = root / tag
    folder.mkdir(mode=0o700, exist_ok=True)
    for path in (root, folder):
        info = path.lstat()
        require(stat.S_ISDIR(info.st_mode) and info.st_uid == os.geteuid() and stat.S_IMODE(info.st_mode) == 0o700,
                'publication state requires an owner-only directory')
    descriptor = os.open(folder / 'lock', os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
    try:
        info = os.fstat(descriptor)
        require(stat.S_ISREG(info.st_mode) and info.st_uid == os.geteuid() and info.st_nlink == 1
                and stat.S_IMODE(info.st_mode) == 0o600, 'invalid publication lock file')
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise ValueError(f'another publication of {tag} is active for this user on this host') from error
        yield folder / 'publication.json'
    finally:
        os.close(descriptor)


class Publication:
    def __init__(self, github, target, path):
        self.github, self.target, self.path = github, target, path
        self.state = json_file(path) if os.path.lexists(path) else {
            'target': target, 'release_id': None, 'assets': [], 'attempts': []}
        require(self.state['target'] == target, 'this version already has a different publication input')

    def save(self):
        write_report(self.path, self.state)
        # Preserve the intent across a process or machine restart before any HTTP write.
        descriptor = os.open(self.path.parent, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)

    def observe(self):
        release, assets = self.github.release_state(self.target)
        release_id = release['id'] if release else None
        public = release is not None and not release['draft']
        require(self.state['release_id'] in (None, release_id), 'previously observed Release is missing or changed')
        require(not self.state.get('public') or public, 'previously public Release is no longer observed as public')
        require(set(self.state['assets']) <= assets, 'previously matched Release asset is missing')
        attempts = self.state['attempts']
        pending = attempts[-1] if attempts and attempts[-1]['status'] == 'intent' else None
        if pending:
            action = pending['action']
            if action == 'create':
                landed = release is not None
            elif action == 'publish':
                landed = public
            else:
                landed = pending['name'] in assets
            require(landed, f"{action} result unresolved after remote read-back; retain {self.path}")
            pending.update(status='observed', finished_at=timestamp())
        if (pending or self.state['release_id'] != release_id or set(self.state['assets']) != assets
                or public != self.state.get('public', False)):
            self.state.update(release_id=release_id, assets=sorted(assets), public=public)
            self.save()
        return release, assets

    def write(self, action, route, *, payload=None, upload=None):
        attempt = {'action': action, 'status': 'intent', 'started_at': timestamp()}
        if upload is not None:
            attempt['name'] = upload.name
        if payload is not None:
            attempt['payload_sha256'] = artifacts.sha256(json.dumps(payload, sort_keys=True).encode())
        self.state['attempts'].append(attempt)
        self.save()
        try:
            result = self.github.api(route, method='PATCH' if action == 'publish' else 'POST',
                                     payload=payload, upload=upload)
            if action == 'create':
                require(type(result['id']) is int and result['id'] > 0 and result['draft'] is True
                        and result['tag_name'] == self.target['tag'], 'unexpected create response')
                self.state['release_id'] = result['id']
            elif action == 'upload':
                check_asset(result, upload.name, self.target['files'][upload.name])
                self.state['assets'].append(upload.name)
            else:
                require(result['id'] == self.state['release_id'] and result['draft'] is False,
                        'unexpected publish response')
                self.state['public'] = True
        except Rejected as error:
            attempt.update(status='rejected', finished_at=timestamp(), error=str(error))
            self.save()
            raise
        except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
            attempt['error'] = str(error)
            self.save()
            return self.observe()
        attempt.update(status='acknowledged', finished_at=timestamp())
        self.save()
        return None

    def publish(self, attachments, notes, stage):
        target = self.target
        release, assets = self.observe()
        if release is not None and not release['draft']:
            return release, assets
        missing = sorted(set(target['files']) - assets)
        if missing:
            artifacts.exact_directory(attachments, target['files'])
        for name in missing:
            # Only read local bytes that will be sent. Upload the verified private copy.
            facts = target['files'][name]
            data = artifacts.read_file(attachments / name, facts['bytes'])
            require(len(data) == facts['bytes'] and artifacts.sha256(data) == facts['sha256'],
                    f'local attachment differs from the signing receipt: {name}')
            (stage / name).write_bytes(data)
        if release is None:
            require(notes is not None, 'a new draft requires an approved --notes-file')
            body = artifacts.read_file(real_path(notes), 128 * 1024).decode()
            observed = self.write('create', 'releases', payload={
                'tag_name': target['tag'], 'target_commitish': target['commit'], 'name': f"VoicePort {target['tag']}",
                'body': body, 'draft': True, 'prerelease': False})
            release, assets = observed if observed is not None else self.observe()
            require(release is not None, 'created draft was not visible on read-back')
        release_id = release['id']
        for name in missing:
            if release['draft'] and name not in assets:
                url = f'https://uploads.github.com/repos/{REPO}/releases/{release_id}/assets?name={name}'
                observed = self.write('upload', url, upload=stage / name)
                if observed is not None:
                    release, assets = observed
        if assets != set(target['files']):
            release, assets = self.observe()
        require(release is not None and assets == set(target['files']), 'Release is missing preview assets')
        if release['draft']:
            observed = self.write('publish', f'releases/{release_id}', payload={'draft': False, 'make_latest': 'true'})
            release, assets = observed if observed is not None else self.observe()
        return release, assets


def verify_public(github, target, release, assets, directory, *, expect_latest):
    require(release is not None and not release['draft'] and assets == set(target['files']),
            'a public Release with all three matched assets is required')
    latest = github.api('releases/latest')['id'] == release['id']
    require(latest or not expect_latest, 'published Release is not Latest')
    directory.mkdir(mode=0o700)
    for name, facts in target['files'].items():
        url = f"https://github.com/{REPO}/releases/download/{target['tag']}/{name}"
        subprocess.run(['/usr/bin/curl', '-q', '--fail', '--silent', '--show-error', '--location',
                        '--proto', '=https', '--proto-redir', '=https', '--max-time', '90',
                        '--max-filesize', str(facts['bytes']), '--output', directory / name, url],
                       check=True, timeout=95, cwd=ROOT)
    archive = target['archive']
    # Pin the manifest to the original signing receipt. The verifier hashes the
    # downloads and safely extracts and verifies the App in one pass.
    manifest = json.dumps({'schema_version': 1, 'archive': archive, 'files': target['files']}).encode()
    (directory / artifacts.MANIFEST).write_bytes(manifest)
    app = directory.parent / APP
    artifacts.verify(directory, artifacts.sha256(manifest), version=target['version'], build=target['build'],
                     signature='preview', certificate=target['certificate_sha1'], extract_to=app)
    cli = subprocess.check_output([app / 'Contents/MacOS/voiceport', '--json', '--version'], cwd=ROOT, timeout=30)
    require(json.loads(cli)['data']['version'] == target['version'], 'public CLI version mismatch')
    return {'status': 'public-verified', 'repo': REPO, 'release_id': release['id'], 'latest': latest,
            'release_url': f"https://github.com/{REPO}/releases/tag/{target['tag']}",
            'commit': target['commit'], 'tag': target['tag'], 'version': target['version'], 'build': target['build'],
            'assets': target['files'], 'cli_version': target['version'], 'public_downloads': 3}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('receipt', type=Path, help='private preview.json from a successful preview build')
    parser.add_argument('--commit', required=True, help='full SHA of the merged release commit')
    parser.add_argument('--notes-file', type=Path, help='approved public release notes, required for a new draft')
    parser.add_argument('--verify-only', action='store_true', help='only read and verify an already public release')
    args = parser.parse_args()
    started = time.monotonic()
    github = GitHub()
    try:
        require(sys.platform == 'darwin' and os.uname().machine == 'arm64',
                'preview publication requires native arm64 macOS for public verification')
        receipt = real_path(args.receipt)
        target = package_input(receipt, args.commit)
        check_source(target)
        ci = github.main_ci(target['commit'])
        with tempfile.TemporaryDirectory(prefix='voiceport-publication-') as temp:
            stage = Path(temp).resolve()
            if args.verify_only:
                release, assets = github.release_state(target)
                report = verify_public(github, target, release, assets, stage / 'public', expect_latest=False)
            else:
                login_home = Path(pwd.getpwuid(os.geteuid()).pw_dir)
                root = login_home / '.local/state/voiceport/preview-publication'
                with publication_lock(root, target['tag']) as journal:
                    publication = Publication(github, target, journal)
                    release, assets = publication.publish(receipt.parent / 'attachments', args.notes_file, stage)
                    expect_latest = ('verified' not in publication.state and any(
                        attempt['action'] == 'publish' and attempt['status'] in ('observed', 'acknowledged')
                        for attempt in publication.state['attempts']))
                    report = verify_public(github, target, release, assets, stage / 'public', expect_latest=expect_latest)
                    publication.state['verified'] = dict(report, main_ci=ci, verified_at=timestamp())
                    publication.save()
        print(json.dumps(dict(report, main_ci=ci, github_api_commands=github.calls,
                              elapsed_seconds=round(time.monotonic() - started, 3))), flush=True)
    except (OSError, ValueError, TypeError, KeyError, zipfile.BadZipFile, subprocess.SubprocessError,
            KeyboardInterrupt) as error:
        print(f'Preview publication failed: {error or type(error).__name__}', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
