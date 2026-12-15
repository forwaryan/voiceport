import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


SCRIPT = Path(__file__).resolve().parents[2] / 'scripts/deliver_pr.py'
spec = importlib.util.spec_from_file_location('deliver_pr', SCRIPT)
pr = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pr)
TEMPLATE = f'人工说明 #42\n\n{pr.BEGIN}\n{pr.END}\n\n保留链接 [文档](docs/)\n\n{pr.SIGNATURE}'


class DeliveryTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(folder.name)
        env = {k: v for k, v in os.environ.items() if not k.startswith('GIT_')}
        env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1', GIT_ALLOW_PROTOCOL='file',
                   GIT_AUTHOR_NAME='test', GIT_AUTHOR_EMAIL='test@example.org',
                   GIT_COMMITTER_NAME='test', GIT_COMMITTER_EMAIL='test@example.org')
        self.patch(mock.patch.dict(os.environ, env, clear=True))
        self.git('init', '-q', '-b', 'main', 'work')
        self.git('init', '-q', '--bare', 'origin.git')
        os.chdir('work')
        self.git('remote', 'add', 'origin', '../origin.git')
        self.patch(mock.patch.object(pr, 'ORIGINS', {'../origin.git'}))
        self.base = self.commit('old', b'one\ntwo\n')
        self.git('push', 'origin', 'main')
        self.git('switch', '-qc', 'test/work')
        self.git('mv', 'old', 'new\nname')
        self.head = self.commit('binary', b'\0')
        Path('body').write_bytes(TEMPLATE.encode())
        self.draft = ['--draft', '测试', '--body-file', 'body']
        self.pull = ['--pr', '7']
        self.body = None
        self.writes = []
        self.reads = 0
        self.repo = dict(full_name=pr.REPO, default_branch='main')
        self.live_main = None
        self.after_list = lambda: None
        self.change = lambda response: None
        self.run_real = pr.run
        self.patch(mock.patch.object(pr, 'run', self.command))

    def patch(self, patcher):
        patcher.start()
        self.addCleanup(patcher.stop)

    def git(self, *args):
        return subprocess.run(['git', *args], capture_output=True, check=True).stdout.decode().strip()

    def commit(self, name, data):
        Path(name).write_bytes(data)
        self.git('add', name)
        self.git('commit', '-qm', 'fixture')
        return self.git('rev-parse', 'HEAD')

    def command(self, *argv, data=None):
        if argv[0] == 'git':
            if argv[1] == 'push':
                self.writes.append('push')
                self.assertEqual(argv[2:], ('--no-follow-tags', '--recurse-submodules=no',
                                            'origin', 'refs/heads/test/work'))
            return self.run_real(*argv, data=data)
        self.assertEqual(argv[:6], ('gh', 'api', '--hostname', 'github.com', '--include', '--method'))
        method, path = argv[6:8]
        if method != 'GET':
            self.writes.append(method)
            self.assertIn('Content-Type: application/json', argv)
            self.assertIn(f'Content-Length: {len(data)}', argv)
            fields = json.loads(data)
            if method == 'POST':
                self.assertEqual(path, pr.PULLS)
                self.assertTrue(fields['draft'])
                self.assertEqual((fields['head'], fields['base']), ('test/work', 'main'))
            else:
                self.assertEqual((method, path), ('PATCH', pr.PULLS + '/7'))
                self.assertFalse(any(arg.startswith('If-Match:') for arg in argv))
                self.assertEqual(set(fields), {'body'})
            self.body = fields['body']
        if path == 'repos/' + pr.REPO:
            result = self.repo
        elif path == f'repos/{pr.REPO}/git/ref/heads/main':
            sha = self.live_main or Path('../origin.git/refs/heads/main').read_text().strip()
            result = dict(ref='refs/heads/main', object=dict(type='commit', sha=sha))
        elif path.startswith(pr.PULLS + '?'):
            self.assertIn('head=forwaryan%3Atest%2Fwork', path)
            result = [] if self.body is None else [{'number': 7, 'draft': True, 'title': '测试'}]
            self.after_list()
        else:
            if method == 'GET':
                self.assertEqual(path, pr.PULLS + '/7')
                self.reads += 1
            result = dict(number=7, state='open', html_url=f'https://github.com/{pr.REPO}/pull/7',
                          body=self.body, draft=True)
            for side, ref in [('head', 'test/work'), ('base', 'main')]:
                sha = Path('../origin.git/refs/heads', ref).read_text().strip()
                result[side] = dict(ref=ref, sha=sha, repo={'full_name': pr.REPO})
            self.change(result)
        return b'HTTP/2.0 200 OK\nEtag: W/"current"\r\n\r\n' + json.dumps(result).encode()

    def invoke(self, *flags, ok=True, branch='test/work', head=None):
        argv = ['deliver_pr', '--branch', branch, '--head', head or self.head, *flags]
        stdout, stderr = io.StringIO(), io.StringIO()
        self.writes.clear()
        self.reads = 0
        with mock.patch.object(sys, 'argv', argv), contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            self.assertEqual(pr.main(), 0 if ok else 1, f'{stderr.getvalue()} writes={self.writes}')
        if ok:
            self.assertIn(self.head, stdout.getvalue())
        else:
            self.assertEqual(stdout.getvalue(), '')
            self.assertIn('未确认', stderr.getvalue())
        return stderr.getvalue()

    def test_draft_idempotence_and_real_stats(self):
        self.git('config', 'push.followTags', 'true')
        self.git('tag', '-a', 'private', '-m', 'do not publish')
        self.invoke(*self.draft, '--push')
        self.assertEqual(self.writes, ['push', 'POST'])
        self.assertFalse(self.git('ls-remote', '--tags', 'origin'))
        for text in (self.base, self.head, self.git('rev-parse', 'HEAD^{tree}'), 'source HEAD',
                     '2 个文件（含 1 个二进制文件）', '合计 0 行', '当前版本待验证'):
            self.assertIn(text, self.body)
        self.invoke(*self.draft, '--push')
        self.assertFalse(self.writes)
        self.invoke(*self.pull)
        self.assertFalse(self.writes)

    def draft_with_published_head(self, change=None):
        self.git('push', 'origin', 'test/work')
        if change:
            self.after_list = change
        self.invoke(*self.draft, '--push', '--base', self.base, '--scope', '本版通过', ok=change is None)
        if change:
            self.assertEqual(self.writes, [])
            self.assertIsNone(self.body)

    def test_draft_list_stable_creates_once_without_push(self):
        self.draft_with_published_head()
        self.assertEqual(self.writes, ['POST'])
        self.assertIn('本版通过', self.body)

    def advance_remote(self, branch, old):
        repo = '--git-dir=../origin.git'
        new = self.git(repo, 'commit-tree', old + '^{tree}', '-p', old, '-m', 'remote advance')
        self.git(repo, 'update-ref', 'refs/heads/' + branch, new, old)

    def test_draft_list_base_drift(self):
        self.draft_with_published_head(lambda: self.advance_remote('main', self.base))

    def test_draft_list_remote_head_drift(self):
        self.draft_with_published_head(lambda: self.advance_remote('test/work', self.head))

    def test_draft_list_local_head_drift(self):
        self.draft_with_published_head(lambda: self.commit('later', b'new head\n'))

    def test_draft_list_repository_drift(self):
        self.draft_with_published_head(lambda: self.git('remote', 'set-url', '--push', 'origin', '../other.git'))

    def test_draft_list_github_repository_drift(self):
        self.draft_with_published_head(lambda: self.repo.update(full_name='other/voiceport'))

    def test_draft_list_branch_published_by_another_writer(self):
        self.after_list = lambda: self.git('push', 'origin', 'test/work')
        self.invoke(*self.draft, '--push', ok=False)
        self.assertFalse(self.writes)
        self.assertIsNone(self.body)

    def test_sync_rechecks_refs_after_reading_body(self):
        self.invoke(*self.draft, '--push')
        original = self.body
        self.change = lambda result: self.advance_remote('main', self.base) if not self.writes and self.reads == 2 else None
        self.invoke(*self.pull, '--sync', '--base', self.base, '--scope', '本版通过', ok=False)
        self.assertFalse(self.writes)
        self.assertEqual(self.body, original)

    def test_sync_drift_during_patch_is_unconfirmed(self):
        self.invoke(*self.draft, '--push')
        self.change = lambda result: self.advance_remote('main', self.base) if self.writes and self.reads == 2 else None
        self.invoke(*self.pull, '--sync', '--base', self.base, '--scope', '本版通过', ok=False)
        self.assertEqual(self.writes, ['PATCH'])

    def assert_invalid_base_rejected(self, *flags):
        for base in ('', ' ', self.base[:8], 'g' * 40, self.base + ' '):
            with self.subTest(base=base):
                self.invoke(*flags, '--base', base, ok=False)
                self.assertFalse(self.writes)
        self.invoke(*flags, '--base', '', '--scope', '本版通过', ok=False)
        self.assertFalse(self.writes)

    def test_invalid_base_draft(self):
        self.assert_invalid_base_rejected(*self.draft, '--push')
        self.assertIsNone(self.body)

    def test_invalid_base_sync(self):
        self.git('push', 'origin', 'test/work')
        self.body = TEMPLATE
        self.assert_invalid_base_rejected(*self.pull, '--sync')
        self.assertEqual(self.body, TEMPLATE)
        self.invoke(*self.pull, '--sync', '--base', self.base)
        self.assertEqual(self.writes, ['PATCH'])
        self.assertIn('当前版本待验证', self.body)

    def test_sync_preserves_human_text_and_invalidates_old_result(self):
        self.invoke(*self.draft, '--push')
        self.body = TEMPLATE.replace('\n', '\r\n')
        flags = [*self.pull, '--base', self.base, '--scope', '单测通过']
        self.invoke(*flags, ok=False)
        self.assertFalse(self.writes)
        self.invoke(*flags, '--sync')
        self.assertEqual(self.writes, ['PATCH'])
        self.assertTrue(self.body.startswith('人工说明 #42\r\n\r\n'))
        self.assertTrue(self.body.endswith(TEMPLATE.split(pr.END)[1].replace('\n', '\r\n')))
        self.invoke(*self.pull, '--push')
        self.assertFalse(self.writes)
        self.assertIn('单测通过', self.body)
        self.head = self.commit('new\nname', b'three\n')
        self.invoke(*self.pull, '--push')
        self.assertEqual(self.writes, ['push', 'PATCH'])
        self.assertNotIn('单测通过', self.body)
        self.assertIn('新增 1 行，删除 2 行，合计 3 行', self.body)

    def test_base_drift_alone_resets_scope(self):
        self.invoke(*self.draft, '--push', '--base', self.base, '--scope', '旧版通过')
        self.git('switch', '-q', 'main')
        latest = self.commit('other', b'different\n')
        self.git('push', 'origin', 'main')
        self.git('switch', '-q', 'test/work')
        self.invoke(*self.pull, '--sync', '--base', self.base, '--scope', '旧版通过', ok=False)
        self.assertFalse(self.writes)
        self.invoke(*self.pull, '--sync')
        self.assertEqual(self.writes, ['PATCH'])
        self.assertNotIn('旧版通过', self.body)
        self.assertIn(latest, self.body)
        self.assertIn('合计 0 行', self.body)

    def test_local_and_remote_guards(self):
        for kwargs in [{'branch': 'main'}, {'branch': 'other'}, {'head': self.base}, {'head': 'HEAD'}]:
            self.invoke(*self.draft, '--push', ok=False, **kwargs)
            self.assertFalse(self.writes)
        for key, value in [('push', 'refs/heads/test/work:refs/heads/main'), ('mirror', 'true'),
                           ('pushurl', '../wrong.git'), ('url', '../wrong.git')]:
            self.git('config', 'remote.origin.' + key, value)
            self.invoke(*self.draft, '--push', ok=False)
            self.assertFalse(self.writes)
            self.git('config', '--unset', 'remote.origin.' + key)

    def test_rejected_push_stops_before_create(self):
        self.git('--git-dir=../origin.git', 'config', 'receive.denyCurrentBranch', 'refuse')
        self.git('--git-dir=../origin.git', 'config', 'core.bare', 'false')
        self.git('--git-dir=../origin.git', 'symbolic-ref', 'HEAD', 'refs/heads/test/work')
        self.assertIn('git push', self.invoke(*self.draft, '--push', ok=False))
        self.assertEqual(self.writes, ['push'])

    def test_wrong_exact_ref_and_readback_error(self):
        def fake(*argv, data=None):
            if argv[1] == 'ls-remote' and self.writes:
                return f'{self.base}\trefs/heads/main\n{self.head}\trefs/heads/test/work-extra\n'.encode()
            return self.command(*argv, data=data)
        with mock.patch.object(pr, 'run', fake):
            self.invoke(*self.draft, '--push', ok=False)
        self.assertEqual(self.writes, ['push'])
        self.invoke(*self.draft, '--push')
        self.assertEqual(self.writes, ['POST'])
        self.change = lambda result: result.update(body='被覆盖') if 'PATCH' in self.writes else None
        self.invoke(*self.pull, '--sync', '--base', self.base, '--scope', '通过', ok=False)
        self.assertEqual(self.writes, ['PATCH'])

    def test_unknown_write_and_failed_readback_never_retry(self):
        def interrupted(*argv, data=None):
            if argv[1] == 'ls-remote' and 'push' in self.writes:
                raise OSError('读回中断')
            result = self.command(*argv, data=data)
            if 'POST' in self.writes:
                raise OSError('创建回执中断')
            return result

        with mock.patch.object(pr, 'run', interrupted):
            self.assertIn('读回中断', self.invoke(*self.draft, '--push', ok=False))
            self.assertEqual(self.writes, ['push'])
            self.assertIn('创建回执中断', self.invoke(*self.draft, '--push', ok=False))
            self.assertEqual(self.writes, ['POST'])
        self.invoke(*self.draft)
        self.assertFalse(self.writes)

    def test_lagging_pr_then_read_only_recovery(self):
        self.invoke(*self.draft, '--push')
        old = self.head
        self.head = self.commit('addition', b'added\n')
        self.change = lambda result: result['head'].update(sha=old)
        self.invoke(*self.pull, '--push', ok=False)
        self.assertEqual(self.writes, ['push'])
        self.change = lambda result: None
        self.assertIn('待同步', self.invoke(*self.pull, ok=False))
        self.assertFalse(self.writes)
        self.invoke(*self.pull, '--sync')
        self.assertEqual(self.writes, ['PATCH'])

    def integrate_main(self):
        self.git('push', 'origin', 'test/work')
        self.body = TEMPLATE
        self.previous = self.head
        self.git('switch', '-q', 'main')
        self.latest = self.commit('upstream', b'new main\n')
        self.git('push', 'origin', 'main')
        self.git('switch', '-q', 'test/work')
        self.git('merge', '--no-ff', '-m', 'integrate main', self.latest)
        self.head = self.git('rev-parse', 'HEAD')
        self.change = self.stale_snapshot
        return [*self.pull, '--base', self.latest]

    def stale_snapshot(self, result):
        result['draft'] = False
        result['base']['sha'] = self.base

    def test_stale_base_catches_up_after_fast_forward(self):
        flags = self.integrate_main()
        def refresh_after_push(result):
            result['draft'] = False
            if 'push' not in self.writes:
                result['base']['sha'] = self.base

        self.change = refresh_after_push
        self.invoke(*flags, '--push', '--scope', '本版通过')
        self.assertEqual(self.writes, ['push', 'PATCH'])
        self.assertIn(self.latest, self.body)
        self.assertIn(self.head, self.body)
        self.assertNotIn(self.base, self.body)
        self.assertIn('本版通过', self.body)

    def test_stale_base_after_push_requires_readback_not_repush(self):
        flags = self.integrate_main()
        self.invoke(*flags, '--push', ok=False)
        self.assertEqual(self.writes, ['push'])
        self.assertEqual(self.body, TEMPLATE)
        self.assertEqual(self.git('--git-dir=../origin.git', 'rev-parse', 'test/work'), self.head)
        for mode in ([], ['--push'], ['--sync']):
            self.invoke(*flags, *mode, ok=False)
            self.assertFalse(self.writes)
        self.change = lambda result: None
        self.assertIn('待同步', self.invoke(*flags, ok=False))
        self.invoke(*flags, '--sync')
        self.assertEqual(self.writes, ['PATCH'])

    def test_stale_base_requires_explicit_pin_and_ready_pr(self):
        flags = self.integrate_main()
        for options in [self.pull + ['--push'], flags, flags + ['--sync'], self.draft + ['--push', '--base', self.latest]]:
            self.invoke(*options, ok=False)
            self.assertFalse(self.writes)
        self.change = lambda result: result['base'].update(sha=self.base)  # PR is still a draft.
        self.invoke(*flags, '--push', ok=False)
        self.assertFalse(self.writes)

    def test_stale_base_needs_both_histories_and_live_main(self):
        flags = self.integrate_main()
        self.live_main = self.base
        self.invoke(*flags, '--push', ok=False)
        self.assertFalse(self.writes)
        self.live_main = None
        for parent in (self.previous, self.latest):
            # Same proposed files, but one side's history is missing.
            tip = self.git('commit-tree', self.head + '^{tree}', '-p', parent, '-m', 'one parent')
            self.git('update-ref', 'HEAD', tip)
            self.invoke(*flags, '--push', head=tip, ok=False)
            self.assertFalse(self.writes)

    def test_stale_base_rejects_unrelated_or_invalid_commit(self):
        flags = self.integrate_main()
        for sha in (self.previous, '0' * 40, self.base[:8], self.git('rev-parse', 'HEAD^{tree}')):
            self.change = lambda result: result.update(draft=False, base={**result['base'], 'sha': sha})
            self.invoke(*flags, '--push', ok=False)
            self.assertFalse(self.writes)

    def test_stale_base_rechecks_before_push(self):
        flags = self.integrate_main()
        for drift in ('body', 'head', 'repo', 'base', 'main'):
            def change(result):
                self.stale_snapshot(result)
                if self.reads != 2:
                    return
                if drift == 'body':
                    result['body'] = '人工补充\n' + result['body']
                elif drift == 'head':
                    result['head']['sha'] = self.head
                elif drift == 'repo':
                    result['base']['repo']['full_name'] = 'other/voiceport'
                elif drift == 'base':
                    result['base']['sha'] = self.latest
                else:
                    self.advance_remote('main', self.latest)
            self.change = change
            self.invoke(*flags, '--push', ok=False)
            self.assertEqual(self.reads, 2)
            self.assertFalse(self.writes)

    def test_pr_identity_base_and_conflicts(self):
        self.invoke(*self.draft, '--push')
        self.head = self.commit('another', b'change\n')
        for side in ('head', 'base'):
            for override in [{'ref': 'wrong'}, {'repo': {'full_name': 'wrong/voiceport'}}, {'sha': '0' * 40}]:
                self.change = lambda result: result[side].update(override)
                self.invoke(*self.pull, '--push', ok=False)
                self.assertFalse(self.writes)
        self.change = lambda result: None
        for body in ['没有标记', TEMPLATE * 2, TEMPLATE.replace(pr.END, ''),
                     TEMPLATE.replace(pr.END, '人工文字\n' + pr.END), self.body.replace('待验证', '通过')]:
            self.body = body
            self.invoke(*self.pull, '--push', ok=False)
            self.assertFalse(self.writes)

    def test_gh_failure_reports_stage_without_echoing_body_or_headers(self):
        failed = subprocess.CompletedProcess([], 1, b'HTTP/2.0 412 Precondition Failed\r\nprivate', b'private')
        with mock.patch.object(subprocess, 'run', return_value=failed):
            with self.assertRaisesRegex(ValueError, '^gh api PATCH HTTP 412 退出码 1$'):
                self.run_real('gh', 'api', '--method', 'PATCH', pr.PULLS, data=b'private')

    def test_local_writer_and_changed_etag_block_writes(self):
        with Path('.git/voiceport-delivery.lock').open('a') as writer:
            pr.fcntl.flock(writer, pr.fcntl.LOCK_EX)
            self.invoke(*self.draft, '--push', ok=False)
            self.assertFalse(self.writes)
        self.invoke(*self.draft, '--push')

        def change_tag(*argv, data=None):
            response = self.command(*argv, data=data)
            if argv[0] == 'gh' and self.reads == 2:
                return response.replace(b'W/"current"', b'W/"changed"')
            return response

        with mock.patch.object(pr, 'run', change_tag):
            self.invoke(*self.pull, '--sync', '--base', self.base, '--scope', '通过', ok=False)
        self.assertFalse(self.writes)

    def test_concurrent_edit_before_patch(self):
        self.invoke(*self.draft, '--push')
        self.change = lambda result: result.update(body='另一作者\n' + self.body) if self.reads == 2 else None
        self.invoke(*self.pull, '--sync', '--base', self.base, '--scope', '通过', ok=False)
        self.assertFalse(self.writes)
