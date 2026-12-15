import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

METHODS = 'docs/LOOP_METHODS.md'
LESSONS = 'docs/LOOP_LESSONS.md'
ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location('ci_scope', ROOT / 'scripts/ci_scope.py')
ci_scope = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ci_scope)


class ScopeTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='voiceport-ci-scope-')
        self.addCleanup(self.temp.cleanup)
        self.repo = Path(self.temp.name)
        self.git('init', '-q')
        self.git('config', 'user.email', 'ci-test@example.invalid')
        self.git('config', 'user.name', 'CI test')
        for name in ['README.md', 'docs/images/README.md', 'docs/TRANSCRIPTION_PLUGINS.md', 'crates/core.rs']:
            self.write(name)
        self.write(METHODS, '# 3.1. 一个 PR，多个任务\n[复盘](LOOP_LESSONS.md#复盘)\n')
        self.write(LESSONS, '# 复盘\n[任务](LOOP_METHODS.md#31-一个-pr多个任务)\n')
        self.write('docs/附 录.md', '# 说明\n')
        self.base = self.commit()
        self.event = {'pull_request': {'base': {'sha': self.base}}}

    def git(self, *args):
        return subprocess.check_output(['git', *args], cwd=self.repo, stderr=subprocess.PIPE).decode().strip()

    def write(self, name, text='initial\n'):
        path = self.repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def commit(self):
        self.git('add', '-A')
        self.git('commit', '-qm', 'fixture')
        return self.git('rev-parse', 'HEAD')

    def full(self, event_name='pull_request', event=None):
        return ci_scope.scope(event_name, self.event if event is None else event, self.repo)[0]

    def test_readme_and_documentation_images_take_fast_path(self):
        self.write('README.md', 'updated\n')
        self.write('docs/images/new image.webp')
        self.write('docs/images/a\nmultiline.md')
        self.commit()
        self.assertFalse(self.full())

    def test_source_configuration_tests_and_unknown_files_require_full_checks(self):
        for path in ['crates/core.rs', 'Cargo.lock', '.github/workflows/ci.yml',
                     '.claude/hooks/hook.py', 'Tests/test.py', 'scripts/build.sh',
                     'resources/icon.png', 'docs/tool.py', 'docs/guide.md',
                     'docs/images/tool.py', 'unknown']:
            with self.subTest(path=path):
                self.git('reset', '--hard', self.base)
                self.write(path, 'changed\n')
                self.commit()
                self.assertTrue(self.full())

    def test_mixed_docs_and_source_requires_full_checks(self):
        self.write('README.md', 'updated\n')
        self.write('crates/core.rs', 'changed\n')
        self.commit()
        self.assertTrue(self.full())

    def test_rename_from_source_to_docs_cannot_hide_source_deletion(self):
        self.git('mv', 'crates/core.rs', 'docs/renamed.md')
        self.commit()
        self.assertTrue(self.full())

    def test_source_deletion_requires_full_checks(self):
        (self.repo / 'crates/core.rs').unlink()
        self.commit()
        self.assertTrue(self.full())

    def test_process_documents_alone_and_together_take_fast_path_only_on_pr(self):
        for paths in [(METHODS,), (LESSONS,), (METHODS, LESSONS), (LESSONS, 'README.md')]:
            with self.subTest(paths=paths):
                self.git('reset', '--hard', self.base)
                for path in paths:
                    self.write(path, (self.repo / path).read_text() + 'changed\n')
                self.commit()
                self.assertFalse(self.full())
                self.assertTrue(self.full('push'))

    def test_process_document_mixed_with_other_inputs_runs_full_checks(self):
        for path in ['docs/LOOP_EXECUTION.md', 'docs/LOOP_METHODS_copy.md', 'docs/TRANSCRIPTION_PLUGINS.md',
                     '.github/workflows/windows-ci.yml', 'scripts/ci_scope.py', 'crates/core.rs']:
            with self.subTest(path=path):
                self.git('reset', '--hard', self.base)
                self.write(LESSONS, 'changed\n')
                self.write(path, 'changed\n')
                self.commit()
                self.assertTrue(self.full())

    def test_deletion_and_rename_even_between_allowed_paths_run_full_checks(self):
        (self.repo / 'docs/images/README.md').unlink()
        self.commit()
        self.assertTrue(self.full())
        self.git('reset', '--hard', self.base)
        self.git('mv', METHODS, 'docs/images/moved.md')
        self.commit()
        self.assertTrue(self.full())

    def test_mode_and_type_changes_and_new_symlinks_run_full_checks(self):
        (self.repo / METHODS).chmod(0o755)
        self.commit()
        self.assertTrue(self.full())
        for path in [LESSONS, 'docs/images/new.md']:
            with self.subTest(path=path):
                self.git('reset', '--hard', self.base)
                link = self.repo / path
                link.unlink(missing_ok=True)
                link.symlink_to('../README.md')
                self.commit()
                self.assertTrue(self.full())

    def test_submodule_cannot_be_hidden_by_diff_config(self):
        self.git('config', 'diff.ignoreSubmodules', 'all')
        self.write(METHODS, 'changed\n')
        self.git('add', METHODS)
        self.git('update-index', '--add', '--cacheinfo', '160000', self.base, 'docs/images/vendor.md')
        self.git('commit', '-qm', 'add gitlink')
        self.assertTrue(self.full())

    def test_failed_or_incomplete_comparison_runs_full_checks(self):
        for result in [subprocess.CalledProcessError(1, 'git diff'),
                       subprocess.TimeoutExpired('git diff', 60), b':100644 100644',
                       b'unexpected\0README.md\0']:
            with self.subTest(result=result), patch.object(ci_scope, 'git', side_effect=[b'commit\n', result]):
                self.assertTrue(self.full())

    def test_tree_object_is_not_a_base_commit(self):
        tree = self.git('rev-parse', 'HEAD^{tree}')
        self.write(METHODS, 'changed\n')
        self.commit()
        self.assertTrue(self.full(event={'pull_request': {'base': {'sha': tree}}}))

    def test_embedded_document_change_requires_full_checks(self):
        self.write('docs/TRANSCRIPTION_PLUGINS.md', 'changed embedded CLI content\n')
        self.commit()
        self.assertTrue(self.full())

    def test_embedded_document_deletion_requires_full_checks(self):
        (self.repo / 'docs/TRANSCRIPTION_PLUGINS.md').unlink()
        self.commit()
        self.assertTrue(self.full())

    def test_shallow_checkout_fetches_exact_missing_base(self):
        self.write('README.md', 'PR update\n')
        self.commit()
        checkout = self.repo / 'shallow-checkout'
        self.git('clone', '-q', '--depth=1', self.repo.as_uri(), str(checkout))
        missing = subprocess.run(['git', 'cat-file', '-e', self.base + '^{commit}'],
                                 cwd=checkout, capture_output=True)
        self.assertNotEqual(missing.returncode, 0)
        full, base, _ = ci_scope.scope('pull_request', self.event, checkout)
        self.assertFalse(full)
        self.assertEqual(base, self.base)
        subprocess.run(['git', 'cat-file', '-e', self.base + '^{commit}'],
                       cwd=checkout, check=True, capture_output=True)

    def test_push_and_unknown_events_always_run_full_checks(self):
        self.write('README.md', 'changed\n')
        self.commit()
        for event_name in ['push', 'workflow_dispatch', '', 'pull_request_target']:
            self.assertTrue(self.full(event_name))

    def test_empty_diff_runs_full_checks(self):
        self.assertTrue(self.full())

    def test_missing_or_malformed_base_runs_full_checks(self):
        for event in [{}, None, [], {'pull_request': None},
                      {'pull_request': {'base': {'sha': '--help'}}},
                      {'pull_request': {'base': {'sha': 42}}}]:
            with self.subTest(event=event):
                self.assertTrue(ci_scope.scope('pull_request', event, self.repo)[0])

    def test_unavailable_base_runs_full_checks(self):
        # This local repository has no origin, so a missing base cannot be
        # fetched. A truncated checkout must not become a docs-only pass.
        event = {'pull_request': {'base': {'sha': 'f' * 40}}}
        self.assertTrue(self.full(event=event))

    def test_actual_merge_checkout_includes_base_changes(self):
        self.git('checkout', '-qb', 'pr')
        self.write('README.md', 'PR update\n')
        self.commit()
        self.git('checkout', '-qb', 'base', self.base)
        self.write('crates/core.rs', 'new base code\n')
        self.commit()
        self.git('merge', '--no-ff', '-qm', 'synthetic merge', 'pr')
        self.assertTrue(self.full(), 'classify the actual tested tree, not only PR head')

    def fast_path_entrypoint(self, text):
        self.write('README.md', text)
        self.commit()
        self.write('scripts/ci_scope.py', (ROOT / 'scripts/ci_scope.py').read_text())
        event_path = self.repo / 'event.json'
        event_path.write_text(json.dumps(self.event))
        result = subprocess.run(
            [sys.executable, '-I', str(self.repo / 'scripts/ci_scope.py')],
            env=dict(os.environ, GITHUB_EVENT_NAME='pull_request', GITHUB_EVENT_PATH=str(event_path)),
            capture_output=True, text=True, check=True,
        )
        outputs = dict(line.split('=', 1) for line in result.stdout.splitlines())
        self.assertEqual(outputs['full'], 'false')
        self.assertEqual(outputs['base'], self.base)
        return subprocess.run(['git', 'diff', '--check', outputs['base'], 'HEAD', '--'],
                              cwd=self.repo, capture_output=True)

    def test_fast_path_entrypoint_and_documentation_check(self):
        self.assertEqual(self.fast_path_entrypoint('updated README\n').returncode, 0)

    def test_documentation_whitespace_error_fails_fast_path_check(self):
        self.assertNotEqual(self.fast_path_entrypoint('trailing whitespace \n').returncode, 0)

    def process_check(self, text):
        self.write(LESSONS, text)
        self.commit()
        self.assertFalse(self.full())
        script = self.repo / 'scripts/ci_scope.py'
        self.write('scripts/ci_scope.py', (ROOT / 'scripts/ci_scope.py').read_text())
        return subprocess.run([sys.executable, '-I', str(script), '--check-links', self.base],
                              capture_output=True, text=True)

    def test_process_links_use_tracked_files_and_markdown_headings(self):
        result = self.process_check(
            '# 复盘\n## 复盘\n[本页](#复盘-1) [源码](../crates/core.rs) '
            '[跨页](LOOP_METHODS.md#31-一个-pr多个任务) [外链](https://example.invalid)\n'
            '```text\n[示意](missing.md)\n```\n`[示意](missing.md)`\n')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('checked 3 local links', result.stdout)

    def test_missing_local_file_fails_documentation_step(self):
        result = self.process_check('# 复盘\n[错误](../scripts/ci_scope.py)\n')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('missing local file', result.stderr)  # Untracked script exists on disk.

    def test_removed_heading_breaks_link_from_unchanged_peer(self):
        result = self.process_check('# 其他\n```md\n## 复盘\n```\n')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('LOOP_LESSONS.md#复盘', result.stderr)

    def test_invalid_same_page_fragment_fails_documentation_step(self):
        result = self.process_check('# 复盘\n[错误](#missing)\n')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('missing Markdown anchor', result.stderr)

    def test_complete_destinations_in_angle_brackets_and_across_lines(self):
        for link, error in [
            ('[原文](<LOOP_METHODS.md 副本.md>)', 'missing local file.*副本'),
            ('[规则](<LOOP_METHODS.md #31-一个-pr多个任务>)', 'missing local file.*md #31'),
            ('[规则](\n  no-such-file.md)', 'missing local file.*no-such-file'),
            ('[跳转](\n  #no-such-anchor)', 'missing Markdown anchor.*no-such-anchor'),
        ]:
            with self.subTest(link=link):
                self.write(LESSONS, f'# 复盘\n\n{link}\n')
                self.commit()
                with self.assertRaisesRegex(SystemExit, error):
                    ci_scope.check_process_links(self.repo, self.base)
        result = self.process_check('# 复盘\n\n[跳转](\n  <附 录.md#说明> "标题")\n')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f'{LESSONS}: checked 1 local links', result.stdout)

    def test_commonmark_code_examples_and_list_continuations(self):
        result = self.process_check(
            '# 复盘\n\n    [示例](missing.md)\n\n``[示例](missing.md)``\n\n'
            '> ```md\n> [示例](missing.md)\n> ```\n\n- 列表\n\n      [示例](missing.md)\n')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f'{LESSONS}: checked 0 local links', result.stdout)

    def test_four_spaces_after_list_item_still_render_a_live_link(self):
        result = self.process_check('# 复盘\n\n- 列表\n\n    [链接](missing.md)\n')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('missing local file', result.stderr)

    def test_visible_heading_text_resolves_same_page_and_unchanged_peer_links(self):
        # METHODS still links to #复盘. Link markup and closing hashes are invisible.
        result = self.process_check(
            '# [复盘](LOOP_METHODS.md)\n\n## [规则](LOOP_METHODS.md)\n\n[规则](#规则)\n\n'
            '## 条目 ##\n\n[目录](#条目)\n')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f'{LESSONS}: checked 4 local links', result.stdout)

    def test_missing_parser_fails_validation_but_does_not_affect_scope(self):
        self.write(LESSONS, '# 复盘\n')
        self.commit()
        with patch('ctypes.util.find_library', return_value=None) as lookup:
            self.assertFalse(self.full())
            self.assertTrue(self.full('push'))
            self.write('crates/core.rs', 'changed\n')
            self.commit()
            self.assertTrue(self.full())
            lookup.assert_not_called()
            with self.assertRaisesRegex(SystemExit, 'libcmark-gfm'):
                ci_scope.render_markdown(b'# Title')

    def test_parser_failure_cannot_be_treated_as_zero_links(self):
        with patch('ctypes.CDLL') as library:
            library.return_value.cmark_markdown_to_html.return_value = None
            with self.assertRaisesRegex(SystemExit, 'Could not render Markdown'):
                ci_scope.render_markdown(b'# Title')

    def test_missing_event_file_emits_full_scope(self):
        result = subprocess.run(
            [sys.executable, '-I', str(ROOT / 'scripts/ci_scope.py')],
            env=dict(os.environ, GITHUB_EVENT_NAME='pull_request',
                     GITHUB_EVENT_PATH=str(self.repo / 'missing-event.json')),
            capture_output=True, text=True, check=True,
        )
        self.assertIn('full=true\n', result.stdout)

    def test_malformed_event_file_emits_full_scope(self):
        event_path = self.repo / 'event.json'
        event_path.write_text('{broken')
        result = subprocess.run(
            [sys.executable, '-I', str(ROOT / 'scripts/ci_scope.py')],
            env=dict(os.environ, GITHUB_EVENT_NAME='pull_request', GITHUB_EVENT_PATH=str(event_path)),
            capture_output=True, text=True, check=True,
        )
        self.assertIn('full=true\n', result.stdout)


if __name__ == '__main__':
    unittest.main()
