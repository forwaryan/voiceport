import json
from pathlib import Path
from types import SimpleNamespace
import subprocess
import sys
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'scripts'))
import launch_performance as probe


class LaunchPerformanceTests(unittest.TestCase):
    def test_status_requires_the_pid_and_bundle_even_on_cli_exit_zero(self):
        bundle = Path('/synthetic/VoicePort.app')
        process = SimpleNamespace(pid=22)
        data = dict(pid=21, bundle_path=str(bundle), readiness={'instance': 'matched'},
                    state='idle', busy=False, discovering=False)
        with patch.object(probe.subprocess, 'run') as run:
            def respond():
                run.return_value = subprocess.CompletedProcess([], 0, json.dumps(
                    dict(schema_version=1, status='ok', data=data)))
            respond()
            with self.assertRaisesRegex(ValueError, 'did not match'):
                probe.status('voiceport', bundle, 'private.sock', process, 1)
            data['pid'], data['discovering'] = 22, True
            respond()
            self.assertTrue(probe.status('voiceport', bundle, 'private.sock', process, 1))
            self.assertFalse(probe.status('voiceport', bundle, 'private.sock', process, 1, True))

    def test_late_readiness_and_process_exit_never_become_samples(self):
        app = Mock(returncode=9)
        app.poll.return_value = None
        with patch.object(probe, 'now', side_effect=[10, 10, 16, 16]), patch.object(probe.time, 'sleep'):
            self.assertEqual(probe.observe(app, 10, lambda _: True), {'status': 'timeout'})
        app.poll.side_effect = [None, 9, 9]
        with patch.object(probe, 'now', side_effect=[10, 10, 11]):
            self.assertEqual(probe.observe(app, 10, lambda _: True), {'status': 'failed', 'exit_code': 9})

    def test_first_and_warm_click_have_separate_epochs_and_need_reset(self):
        native = Mock()
        native.vp_button.side_effect = [100.0, 200.0]
        app = SimpleNamespace(pid=22, poll=lambda: None)
        with patch.object(probe, 'observe', return_value={'status': 'valid'}) as observe:
            self.assertTrue(probe.menu_samples(native, app, 1, 9.0, {}))
        self.assertEqual([observe.call_args_list[i].args[1] for i in (0, 1, 3)], [9.0, 100.0, 200.0])
        native.vp_button.reset_mock(side_effect=True)
        native.vp_menu.return_value = 0
        with patch.object(probe, 'observe', return_value={'status': 'valid'}):
            row = {'warm_click_ms': {'status': 'not_measured'}}
            self.assertFalse(probe.menu_samples(native, app, 1, 9.0, row))
        self.assertEqual(row['warm_click_ms']['status'], 'not_measured')
        self.assertEqual(native.vp_button.call_count, 1)

    def test_no_ax_has_no_clicks_or_latency(self):
        native = Mock()
        native.vp_can_observe.return_value = 0
        row = {'ipc_ready_ms': {'status': 'valid', 'ms': 14}, 'idle': {'status': 'not_measured'}}
        self.assertTrue(probe.menu_samples(native, None, 0, 0, row))
        native.vp_button.assert_not_called()
        report = probe.summarize([row], 2)
        self.assertEqual(report['ipc_ready_ms']['p95'], 14)
        self.assertEqual(report['first_click_ms']['n'], 0)
        self.assertEqual(report['first_click_ms']['counts']['unavailable'], 1)
        self.assertEqual(report['first_click_ms']['counts']['not_measured'], 1)

    def test_idle_uses_counter_deltas_and_end_rss(self):
        native = Mock()
        snapshots = iter([(0, 3, 4, 100), (6_000_000_000, 7, 11, 300)])

        def usage(pid, values):
            values[:] = next(snapshots)
            return 1

        native.vp_usage.side_effect = usage
        app = Mock()
        app.wait.side_effect = subprocess.TimeoutExpired('synthetic-app', 60)
        with patch.object(probe, 'now', side_effect=[0, 0, 60, 60]), patch.object(
                probe, 'observe', return_value={'status': 'valid'}):
            self.assertEqual(probe.idle_sample(native, app, lambda _: True), dict(
                status='valid', window_seconds=60, cpu_pct_single_core=10,
                package_idle_wakeups=4, interrupt_wakeups=7, rss_bytes=300))
