import ctypes
import json
from pathlib import Path
from types import SimpleNamespace
import subprocess
import sys
import tempfile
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
        with patch.object(probe, 'now', side_effect=[10, 16]):
            self.assertEqual(probe.observe(app, 10, lambda _: True), {'status': 'timeout'})
        app.poll.side_effect = [None, 9, 9]
        with patch.object(probe, 'now', side_effect=[10, 11]):
            self.assertEqual(probe.observe(app, 10, lambda _: True), {'status': 'failed', 'exit_code': 9})

    def test_first_and_warm_click_use_posted_clock_and_require_reset(self):
        native = Mock()
        app = SimpleNamespace(pid=22, poll=lambda: None)
        for can_close in (True, False):
            with self.subTest(can_close=can_close):
                epochs = iter([100.0, 200.0])
                calls = []

                def menu(pid, session, action, deadline, posted):
                    self.assertEqual((pid, session), (22, 7))
                    calls.append((action, deadline))
                    if action == probe.CLICK:
                        ctypes.cast(posted, ctypes.POINTER(ctypes.c_double))[0] = next(epochs)
                    return int(action != probe.CLOSED or can_close)

                def observe(process, start, condition, **options):
                    return {'status': 'valid' if condition(start + probe.DEADLINE) else 'timeout'}

                native.vp_menu.side_effect = menu
                with patch.object(probe, 'observe', side_effect=observe):
                    row = {'warm_click_ms': {'status': 'not_measured'}}
                    self.assertEqual(probe.menu_samples(native, app, 7, 9.0, row), can_close)
                self.assertEqual([op for op, _ in calls[:5]], [probe.BUTTON, probe.CLICK, probe.OPEN,
                                                              probe.DISMISS, probe.CLOSED])
                self.assertEqual(calls[3][1], calls[4][1])
                self.assertEqual([deadline for op, deadline in calls if op == probe.OPEN],
                                 [105, 205] if can_close else [105])
                self.assertEqual(row['warm_click_ms']['status'], 'valid' if can_close else 'not_measured')

    def test_ax_observation_failure_and_unconfirmed_target_never_become_click_samples(self):
        app = SimpleNamespace(pid=22, poll=lambda: None)
        for checks, expected in (([-25204], 'failed'), ([1, 0], 'unavailable')):
            native = Mock()
            native.vp_menu.side_effect = checks
            with patch.object(probe, 'now', return_value=10):
                row = {'first_click_ms': {'status': 'not_measured'}}
                probe.menu_samples(native, app, 7, 10, row)
            key = 'menu_ready_ms' if expected == 'failed' else 'first_click_ms'
            self.assertEqual(row[key]['status'], expected)
            self.assertNotIn(probe.OPEN, [call.args[2] for call in native.vp_menu.call_args_list])

    def test_no_ax_has_no_clicks_or_latency(self):
        native = Mock()
        native.vp_can_observe.return_value = 0
        row = {'ipc_ready_ms': {'status': 'valid', 'ms': 14}, 'idle': {'status': 'not_measured'}}
        self.assertTrue(probe.menu_samples(native, None, 0, 0, row))
        native.vp_menu.assert_not_called()
        report = probe.summarize([row], 2)
        self.assertEqual(report['ipc_ready_ms']['p95'], 14)
        self.assertEqual(report['first_click_ms']['n'], 0)
        self.assertEqual(report['first_click_ms']['counts']['unavailable'], 1)
        self.assertEqual(report['first_click_ms']['counts']['not_measured'], 1)

    def test_status_uses_remaining_stage_budget(self):
        with patch.object(probe.subprocess, 'run', side_effect=subprocess.TimeoutExpired('cli', 1)) as run:
            self.assertFalse(probe.status('voiceport', Path('/bundle'), 'private.sock',
                                          SimpleNamespace(pid=22), 2.75))
        self.assertEqual(run.call_args.kwargs['timeout'], 2.75)

    def test_idle_end_is_checked_once_even_if_state_recovers(self):
        native = Mock()
        app = Mock()
        app.poll.return_value = None
        clock = [10]

        def wait(timeout):
            clock[0] += timeout
            raise subprocess.TimeoutExpired('synthetic-app', timeout)

        app.wait.side_effect = wait
        ready = Mock(side_effect=[True, False, True])
        with patch.object(probe, 'now', side_effect=lambda: clock[0]):
            row = probe.idle_sample(native, app, ready)
        self.assertEqual([call.args[0] for call in ready.call_args_list], [15, 75])
        self.assertEqual(row, dict(status='failed', phase='after_window', reason='condition_not_satisfied'))

    def test_first_run_window_gets_its_own_reason_before_idle_sampling(self):
        native = Mock()
        app = SimpleNamespace(pid=22, poll=lambda: None)
        ready = Mock(side_effect=probe.FirstRunWindow)
        with patch.object(probe, 'now', return_value=10):
            self.assertEqual(probe.idle_sample(native, app, ready),
                             dict(status='unavailable', phase='before_window', reason='first_run_window'))
        native.vp_usage.assert_not_called()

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

    def test_preflight_requires_release_verifier_and_refuses_preexisting_app(self):
        native = Mock()
        with tempfile.TemporaryDirectory() as tmp, patch.object(probe, 'verify_app') as verify:
            bundle = Path(tmp).resolve() / 'VoicePort.app'
            bundle.mkdir()
            self.assertEqual(probe.release_bundle(bundle, '0.3.19', '25', 'A1B2C3D4E5'), bundle)
            verify.assert_called_once_with(bundle, version='0.3.19', build='25',
                                           signature='distribution', team_id='A1B2C3D4E5')
        with patch.object(probe.subprocess, 'check_output', return_value=' /old/VoicePort.app/Contents/MacOS/voiceport-app\n'), patch.object(
                probe.subprocess, 'Popen') as spawn:
            with self.assertRaisesRegex(ValueError, 'another VoicePort process'):
                probe.sample(native, 7, None, None, None, None, {'iteration': 1})
            spawn.assert_not_called()

    def test_exit_before_cleanup_and_terminal_status_survive_cleanup(self):
        app = Mock(returncode=7)
        app.poll.return_value = 7
        row = {key: {'status': 'not_measured'} for key in probe.METRICS}
        with patch.object(probe, 'cleanup_group', return_value=True) as cleanup:
            probe.settle_app(app, row)
        cleanup.assert_called_once_with(app)
        self.assertEqual((row['exit_before_cleanup'], row['exit_code'], row['cleanup_confirmed']), (7, 7, True))
        report = {'rows': [row], 'runs': 1}
        probe.finish_report(report)
        self.assertEqual((report['status'], report['exit_code']), ('failed', 1))
        row['exit_before_cleanup'] = None
        probe.finish_report(report)
        self.assertEqual((report['status'], report['exit_code']), ('failed', 1))
        row['exit_code'] = -15
        probe.finish_report(report)
        self.assertEqual((report['status'], report['exit_code']), ('completed', 0))
        row['ipc_ready_ms'] = {'status': 'timeout'}
        probe.finish_report(report)
        self.assertEqual((report['status'], report['exit_code']), ('failed', 1))
