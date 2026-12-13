import argparse
from contextlib import nullcontext, redirect_stderr, redirect_stdout
from copy import deepcopy
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'scripts'))
import preview_macos as preview
import publish_preview_macos as publish

COMMIT = 'a' * 40
OTHER = 'b' * 40
TAG = 'v1.2.3'
ARCHIVE = f'VoicePort-{TAG}-macos-arm64.zip'
NAMES = (ARCHIVE, publish.INSTALL, publish.SUMS)


class FakeGitHub(publish.GitHub):
    def __init__(self):
        super().__init__()
        self.release = None
        self.tag = None
        self.assets = []
        self.writes = []
        self.latest_id = 0
        self.latest_after_publish = 100
        self.interrupt = None
        self.lost_reply = None
        self.late_effect = None
        self.bad_ci = None

    def create_draft(self):
        self.release = {'id': 100, 'tag_name': TAG, 'draft': True, 'target_commitish': COMMIT, 'prerelease': False}

    def asset(self, path):
        facts = publish.artifacts.read_file(path)
        return {'name': path.name, 'size': facts['bytes'], 'digest': f"sha256:{facts['sha256']}", 'state': 'uploaded'}

    def api(self, route, *, pages=False, method='GET', payload=None, upload=None):
        self.calls += 1
        if route.startswith('compare/'):
            return {'status': 'ahead', 'merge_base_commit': {'sha': COMMIT}}
        if route.startswith('actions/runs?'):
            runs = [{'path': workflow, 'head_sha': COMMIT, 'head_branch': 'main', 'event': 'push',
                     'head_repository': {'full_name': publish.REPO}, 'status': 'completed',
                     'conclusion': 'failure' if workflow == self.bad_ci else 'success', 'id': index, 'run_attempt': 2}
                    for index, workflow in enumerate(publish.WORKFLOWS, start=1)]
            return [{'workflow_runs': runs}]
        if route == f'git/matching-refs/tags/{TAG}':
            return [{'ref': f'refs/tags/{TAG}', 'object': deepcopy(self.tag)}] if self.tag else []
        if route == 'releases?per_page=100':
            return [[deepcopy(self.release)]] if self.release else [[]]
        if route == 'releases/100/assets?per_page=100':
            return [deepcopy(self.assets)]
        if route == 'releases/latest':
            return {'id': self.latest_id}
        if route == 'releases' and method == 'POST':
            assert payload['target_commitish'] == COMMIT and payload['draft'] is True and self.release is None
            action = 'create'
            self.create_draft()
            result = self.release
        elif upload is not None and method == 'POST':
            assert self.release['draft'] and upload.name not in {asset['name'] for asset in self.assets}
            assert route == f'https://uploads.github.com/repos/{publish.REPO}/releases/100/assets?name={upload.name}'
            action = upload.name
            result = self.asset(upload)
            self.assets.append(result)
        elif route == 'releases/100' and method == 'PATCH':
            assert payload == {'draft': False, 'make_latest': 'true'} and self.release['draft']
            assert {asset['name'] for asset in self.assets} == set(NAMES)
            action = 'publish'
            self.release['draft'] = False
            self.tag = {'type': 'commit', 'sha': COMMIT}
            self.latest_id = self.latest_after_publish
            result = self.release
        else:
            raise AssertionError((method, route))
        self.writes.append(action)
        if self.late_effect == action:
            self.tag = None
            self.latest_id = 0
            self.release['draft'] = True
        if self.lost_reply == action:
            raise subprocess.TimeoutExpired(['gh'], 120)
        if self.interrupt == action:
            raise KeyboardInterrupt
        return deepcopy(result)


class PublishTests(unittest.TestCase):
    def setUp(self):
        temp = self.enterContext(tempfile.TemporaryDirectory())
        self.root = Path(temp).resolve()
        self.attachments = self.root / 'attachments'
        self.attachments.mkdir()
        for name in NAMES:
            (self.attachments / name).write_bytes(name.encode())
        self.notes = self.root / 'notes.md'
        self.notes.write_text('A public release note.')
        self.stage = self.root / 'stage'
        self.stage.mkdir()
        self.journal = self.root / 'publication.json'
        self.receipt_path = self.root / 'preview.json'
        files = {name: publish.artifacts.read_file(self.attachments / name) for name in NAMES}
        check = {'status': 'completed', 'passed': True, 'exit_code': 0,
                 'cleanup_confirmed': True, 'left_descendants': False}
        self.receipt = {'schema_version': 1, 'status': 'ready', 'signature': 'preview', 'notarization': 'not_performed',
                        'privacy_scan': 'passed', 'source': {'commit': COMMIT, 'version': '1.2.3', 'build': '10'},
                        'certificate_sha1': 'D' * 40, 'checks': {name: check.copy() for name in publish.SIGNED_CHECKS},
                        'archive': ARCHIVE, 'archive_sha256': files[ARCHIVE]['sha256'], 'attachments': files,
                        'cli_version': '1.2.3', 'previous_archive_sha256': 'e' * 64}
        publish.write_report(self.receipt_path, self.receipt)
        self.target = publish.package_input(self.receipt_path, COMMIT)
        self.github = FakeGitHub()

    def publish(self):
        publication = publish.Publication(self.github, self.target, self.journal)
        release, assets, _ = publication.publish(self.attachments, self.notes, self.stage)
        return release, assets

    def matched_draft(self):
        self.github.create_draft()
        self.github.assets = [self.github.asset(self.attachments / name) for name in NAMES]

    def test_clean_and_repeat_use_five_then_zero_writes(self):
        result = self.publish()
        self.assertFalse(result[0]['draft'])
        self.assertEqual(result[1], set(NAMES))
        self.assertEqual(self.github.writes, ['create', *sorted(NAMES), 'publish'])
        self.assertEqual(self.github.calls, 16)
        self.assertEqual(self.publish(), result)
        self.assertEqual(len(self.github.writes), 5)
        self.assertEqual(self.github.calls, 19)

    def test_reuses_matched_draft_without_local_upload_bytes(self):
        self.matched_draft()
        for name in NAMES:
            (self.attachments / name).unlink()
        release, assets = self.publish()
        self.assertEqual(assets, set(NAMES))
        self.assertFalse(release['draft'])
        self.assertEqual(self.github.writes, ['publish'])
        self.assertEqual(self.github.calls, 7)

    def test_lost_draft_create_reply_reuses_observed_release(self):
        self.github.lost_reply = 'create'
        release, assets = self.publish()
        self.assertFalse(release['draft'])
        self.assertEqual(assets, set(NAMES))
        self.assertEqual(self.github.writes, ['create', *sorted(NAMES), 'publish'])
        self.assertEqual(publish.json_file(self.journal)['attempts'][0]['status'], 'observed')

    def test_interrupted_upload_resumes_after_read_back(self):
        self.github.interrupt = ARCHIVE
        with self.assertRaises(KeyboardInterrupt):
            self.publish()
        self.assertEqual(publish.json_file(self.journal)['attempts'][-1]['status'], 'intent')
        self.github.interrupt = None
        self.assertFalse(self.publish()[0]['draft'])
        self.assertEqual(self.github.writes, ['create', *sorted(NAMES), 'publish'])
        attempts = publish.json_file(self.journal)['attempts']
        self.assertEqual(next(attempt for attempt in attempts if attempt.get('name') == ARCHIVE)['status'], 'observed')

    def test_lost_publish_reply_reads_back_without_repeating_patch(self):
        self.matched_draft()
        self.github.lost_reply = 'publish'
        self.assertFalse(self.publish()[0]['draft'])
        self.assertFalse(self.publish()[0]['draft'])
        self.assertEqual(self.github.writes, ['publish'])
        self.assertEqual(publish.json_file(self.journal)['attempts'][-1]['status'], 'observed')

    def test_unknown_invisible_publish_stays_fenced_until_visible(self):
        self.matched_draft()
        self.github.lost_reply = self.github.late_effect = 'publish'
        for _ in range(2):
            with self.assertRaisesRegex(ValueError, 'publish result unresolved'):
                self.publish()
        self.github.release['draft'] = False
        self.github.tag = {'type': 'commit', 'sha': COMMIT}
        self.assertFalse(self.publish()[0]['draft'])
        self.assertEqual(self.github.writes, ['publish'])

    def run_publication_cli(self):
        args = ['publish_preview_macos.py', str(self.receipt_path), '--commit', COMMIT]
        stdout, stderr = io.StringIO(), io.StringIO()
        with patch.object(sys, 'argv', args), patch.object(publish, 'GitHub', return_value=self.github), \
             patch.object(publish, 'check_source'), \
             patch.object(publish, 'publication_lock', return_value=nullcontext(self.journal)), \
             redirect_stdout(stdout), redirect_stderr(stderr):
            result = publish.main()
        return result, stdout.getvalue(), stderr.getvalue()

    @unittest.skipUnless(sys.platform == 'darwin', 'publication CLI uses macOS')
    def test_cli_reports_interrupted_upload_and_resumes_without_repeating_it(self):
        self.github.create_draft()
        self.github.interrupt = ARCHIVE
        with patch.object(publish, 'verify_public', return_value={}) as verify:
            result, output, error = self.run_publication_cli()
            self.assertEqual((result, output, error), (1, '', 'Preview publication failed: KeyboardInterrupt\n'))
            attempt = publish.json_file(self.journal)['attempts'][-1]
            self.assertEqual((attempt['action'], attempt['name'], attempt['status']), ('upload', ARCHIVE, 'intent'))
            verify.assert_not_called()

            self.github.interrupt = None
            result, _, error = self.run_publication_cli()
            self.assertEqual(result, 0, error)
            verify.assert_called_once()
        self.assertEqual(self.github.writes, [*sorted(NAMES), 'publish'])
        attempts = publish.json_file(self.journal)['attempts']
        self.assertEqual([a['status'] for a in attempts if a.get('name') == ARCHIVE], ['observed'])

    @unittest.skipUnless(sys.platform == 'darwin', 'publication CLI uses macOS')
    def test_resumes_acknowledged_public_release_after_newer_latest(self):
        self.matched_draft()
        # The first call publishes as Latest but cannot download the public files.
        with patch.object(publish.subprocess, 'run', side_effect=OSError('interrupted download')) as download:
            result, _, error = self.run_publication_cli()
        self.assertEqual(result, 1)
        self.assertEqual(error, 'Preview publication failed: interrupted download\n')
        download.assert_called_once()
        state = publish.json_file(self.journal)
        self.assertEqual(state['attempts'][-1]['status'], 'acknowledged')
        self.assertNotIn('verified', state)

        self.github.latest_id = 200
        downloads = []

        def download_asset(command, **kwargs):
            destination, url = command[-2:]
            self.assertEqual(url, f'https://github.com/{publish.REPO}/releases/download/{TAG}/{destination.name}')
            destination.write_bytes((self.attachments / destination.name).read_bytes())
            downloads.append(destination.name)

        with patch.object(publish.subprocess, 'run', side_effect=download_asset), \
             patch.object(publish.artifacts, 'verify') as verify, \
             patch.object(publish.subprocess, 'check_output', return_value=b'{"data":{"version":"1.2.3"}}') as cli:
            result, output, error = self.run_publication_cli()
        self.assertEqual(result, 0, error)
        report = json.loads(output)
        self.assertEqual((report['status'], report['release_id'], report['latest']), ('public-verified', 100, False))
        self.assertEqual(set(downloads), set(NAMES))
        verify.assert_called_once()
        self.assertEqual(verify.call_args.kwargs['signature'], 'preview')
        self.assertEqual((verify.call_args.kwargs['version'], verify.call_args.kwargs['build']), ('1.2.3', '10'))
        self.assertEqual(cli.call_args.args[0][1:], ['--json', '--version'])
        self.assertFalse(publish.json_file(self.journal)['verified']['latest'])
        self.assertEqual(self.github.writes, ['publish'])

    @unittest.skipUnless(sys.platform == 'darwin', 'publication CLI uses macOS')
    def test_initial_publish_checks_latest_and_resume_rejects_conflicting_release_id(self):
        self.matched_draft()
        self.github.latest_after_publish = 200
        with patch.object(publish.subprocess, 'run') as download:
            result, _, error = self.run_publication_cli()
            self.assertEqual(result, 1)
            self.assertIn('published Release is not Latest', error)
            state = publish.json_file(self.journal)
            self.assertNotIn('verified', state)
            state['release_id'] = 300
            publish.write_report(self.journal, state)
            result, _, error = self.run_publication_cli()
            self.assertEqual(result, 1)
            self.assertIn('previously observed Release is missing or changed', error)
        download.assert_not_called()
        self.assertEqual(self.github.writes, ['publish'])

    def test_acknowledged_publish_never_retries_after_stale_read(self):
        self.matched_draft()
        self.assertFalse(self.publish()[0]['draft'])
        self.github.release['draft'] = True
        for _ in range(2):
            with self.assertRaisesRegex(ValueError, 'no longer observed as public'):
                self.publish()
        self.assertEqual(self.github.writes, ['publish'])

    def test_refuses_conflicts_and_preserves_remote_state(self):
        self.matched_draft()
        self.github.tag = {'type': 'commit', 'sha': OTHER}
        with self.assertRaisesRegex(ValueError, 'different commit'):
            self.publish()
        self.github.tag = None
        self.github.release['target_commitish'] = 'main'
        with self.assertRaisesRegex(ValueError, 'does not pin'):
            self.publish()
        self.github.release['target_commitish'] = COMMIT
        self.github.assets[0]['digest'] = f"sha256:{'0' * 64}"
        with self.assertRaisesRegex(ValueError, 'conflicting asset'):
            self.publish()
        self.assertFalse(self.github.writes)

    def test_bad_local_bytes_and_missing_machine_evidence_block_writes(self):
        (self.attachments / ARCHIVE).write_bytes(b'changed')
        with self.assertRaisesRegex(ValueError, 'local attachment differs'):
            self.publish()
        self.assertFalse(self.journal.exists())
        del self.receipt['checks']['upgrade-rollback']
        publish.write_report(self.receipt_path, self.receipt)
        with self.assertRaises(KeyError):
            publish.package_input(self.receipt_path, COMMIT)
        self.assertFalse(self.github.writes)

    def test_main_ci_requires_both_successes_on_the_same_commit(self):
        self.assertEqual(set(self.github.main_ci(COMMIT)), set(publish.WORKFLOWS))
        self.github.bad_ci = publish.WORKFLOWS[1]
        with self.assertRaisesRegex(ValueError, 'missing successful exact main CI'):
            self.github.main_ci(COMMIT)
        self.assertFalse(self.github.writes)

    def test_lock_applies_to_different_run_directories_of_same_version(self):
        locks = self.root / 'locks'
        with publish.publication_lock(locks, TAG):
            with self.assertRaisesRegex(ValueError, 'another publication'):
                with publish.publication_lock(locks, TAG):
                    self.fail('second writer acquired the same version lock')
            with publish.publication_lock(locks, 'v1.2.4'):
                pass
        with publish.publication_lock(locks, TAG):
            pass

    def test_public_download_uses_pinned_manifest_and_separate_cli_check(self):
        release, assets = self.publish()
        downloaded = []

        def download(command, **kwargs):
            self.assertEqual(command[:3], ['/usr/bin/curl', '-q', '--fail'])
            destination, url = command[-2:]
            self.assertEqual(url, f'https://github.com/{publish.REPO}/releases/download/{TAG}/{destination.name}')
            destination.write_bytes((self.attachments / destination.name).read_bytes())
            downloaded.append(destination.name)

        def verify(directory, digest, **kwargs):
            archive, files = publish.artifacts.read_manifest(directory, digest)
            self.assertEqual((archive, files), (ARCHIVE, self.target['files']))
            self.assertEqual((kwargs['version'], kwargs['build'], kwargs['certificate']), ('1.2.3', '10', 'D' * 40))
            self.assertEqual(kwargs['signature'], 'preview')
            for name in NAMES:
                self.assertEqual(publish.artifacts.read_file(directory / name), files[name])

        with patch.object(publish.subprocess, 'run', side_effect=download), \
             patch.object(publish.artifacts, 'verify', side_effect=verify) as verifier, \
             patch.object(publish.subprocess, 'check_output', return_value=b'{"data":{"version":"1.2.3"}}') as cli:
            report = publish.verify_public(self.github, self.target, release, assets, self.stage / 'public',
                                           expect_latest=True)
        self.assertEqual(set(downloaded), set(NAMES))
        self.assertEqual(report['status'], 'public-verified')
        self.assertTrue(report['latest'])
        verifier.assert_called_once()
        self.assertEqual(cli.call_args.args[0][1:], ['--json', '--version'])

    def test_api_upload_sends_exact_staged_file_and_length(self):
        path = self.attachments / ARCHIVE
        response = subprocess.CompletedProcess([], 0, 'HTTP/2.0 201 Created\nContent-Type: application/json\n\n{"id":7}', '')
        with patch.object(publish.subprocess, 'run', return_value=response) as run:
            github = publish.GitHub()
            url = f'https://uploads.github.com/repos/{publish.REPO}/releases/100/assets?name={path.name}'
            self.assertEqual(github.api(url, method='POST', upload=path), {'id': 7})
        argv = run.call_args.args[0]
        self.assertIn(str(path), argv)
        self.assertIn(f'Content-Length: {path.stat().st_size}', argv)
        self.assertIn(url, argv)

    def test_successful_preview_prints_continuation_json(self):
        argv = ['preview_macos.py', str(self.root), '--previous-source', 'previous', '--previous-zip', 'old.zip',
                '--previous-sha256', 'e' * 64, '--identity', 'D' * 40, '--signing-home', str(self.root),
                '--rust-bin', str(self.root)]
        stdout = io.StringIO()
        with patch.object(sys, 'argv', argv), patch.object(preview, 'prepare', return_value=self.receipt_path), \
             redirect_stdout(stdout), redirect_stderr(io.StringIO()):
            self.assertEqual(preview.main(), 0)
        self.assertEqual(json.loads(stdout.getvalue()), {'status': 'ready', 'receipt': str(self.receipt_path),
                                                        'commit': COMMIT, 'version': '1.2.3', 'build': '10'})
