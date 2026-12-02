import ctypes
import errno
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

                def menu(pid, session, action, deadline, posted, operation, size):
                    self.assertEqual((pid, session), (22, 7))
                    calls.append((action, deadline))
                    if action == probe.CLICK:
                        ctypes.cast(posted, ctypes.POINTER(ctypes.c_double))[0] = next(epochs)
                    return int(action != probe.CLOSED or can_close)

                def observe(process, start, condition, **options):
                    return {'status': 'valid', 'ms': 2} if condition(start + probe.DEADLINE) else {'status': 'timeout'}

                native.vp_menu.side_effect = menu
                with patch.object(probe, 'observe', side_effect=observe):
                    row = {'warm_click_ms': {'status': 'not_measured'}, 'menu_usable_ms': {'status': 'not_measured'}}
                    self.assertEqual(probe.menu_samples(native, app, 7, 9.0, row), can_close)
                self.assertEqual([op for op, _ in calls[:5]], [probe.BUTTON, probe.CLICK, probe.OPEN,
                                                              probe.DISMISS, probe.CLOSED])
                self.assertEqual(calls[3][1], calls[4][1])
                self.assertEqual([deadline for op, deadline in calls if op == probe.OPEN],
                                 [105, 205] if can_close else [105])
                self.assertEqual(row['warm_click_ms']['status'], 'valid' if can_close else 'not_measured')
                self.assertEqual(row['menu_usable_ms'], {'status': 'valid', 'ms': 91002})

    def test_posted_click_must_finish_within_its_dispatch_deadline(self):
        app = SimpleNamespace(pid=22, poll=lambda: None)
        for late_click, openings in ((1, 0), (2, 1), (None, 2)):
            with self.subTest(late_click=late_click):
                native = Mock()
                clock = [10.0]
                calls = []

                def menu(pid, session, action, deadline, posted, operation, size):
                    calls.append((action, deadline))
                    if action == probe.CLICK:
                        click = sum(op == probe.CLICK for op, _ in calls)
                        clock[0] = deadline + 1 if click == late_click else deadline - 4
                        ctypes.cast(posted, ctypes.POINTER(ctypes.c_double))[0] = clock[0]
                    if action == probe.OPEN:
                        clock[0] += 0.125
                    return 1

                native.vp_menu.side_effect = menu
                row = {'warm_click_ms': {'status': 'not_measured'}}
                with patch.object(probe, 'now', side_effect=lambda: clock[0]):
                    completed = probe.menu_samples(native, app, 7, 10, row)
                timely = {'status': 'valid', 'ms': 125}
                late = {'status': 'timeout', 'phase': 'click_dispatch', 'posted': True}
                self.assertEqual(row['first_click_ms'], late if late_click == 1 else timely)
                warm = {1: {'status': 'not_measured'}, 2: late, None: timely}
                self.assertEqual(row['warm_click_ms'], warm[late_click])
                self.assertEqual(completed, late_click is None)
                self.assertEqual(row['menu_reset']['status'], 'valid')
                operations = [op for op, _ in calls]
                self.assertEqual(operations.count(probe.CLICK), 1 if late_click == 1 else 2)
                self.assertEqual(operations.count(probe.OPEN), openings)
                self.assertEqual([op for op, _ in calls[-2:]], [probe.DISMISS, probe.CLOSED])
                self.assertEqual(calls[-2][1], calls[-1][1])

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

    def test_structured_ipc_timeout_keeps_its_code_and_retries_within_budget(self):
        bundle = Path('/synthetic/VoicePort.app')
        process = SimpleNamespace(pid=22, poll=lambda: None)
        timeout = subprocess.CompletedProcess([], 1, json.dumps(dict(
            schema_version=1, status='error', error={'code': 'timeout'})))
        ready = subprocess.CompletedProcess([], 0, json.dumps(dict(schema_version=1, status='ok', data=dict(
            pid=22, bundle_path=str(bundle), readiness={'instance': 'matched'}))))
        for once, duration, expected in ((False, 1, 'valid'), (False, 5, 'timeout'), (True, 1, 'timeout')):
            with self.subTest(once=once, duration=duration):
                clock = [10]
                outcomes = iter([timeout, ready])

                def run(*args, **kwargs):
                    clock[0] += duration
                    return next(outcomes)

                with patch.object(probe, 'now', side_effect=lambda: clock[0]), patch.object(
                        probe.subprocess, 'run', side_effect=run) as client, patch.object(probe.time, 'sleep'):
                    observed = probe.observe(process, 10, lambda deadline: probe.status(
                        'voiceport', bundle, 'private.sock', process, deadline - probe.now()), once=once)
                self.assertEqual(observed['status'], expected)
                code_key = 'prior_error_code' if expected == 'valid' else 'error_code'
                self.assertEqual(observed[code_key], 'timeout')
                self.assertEqual([call.kwargs['timeout'] for call in client.call_args_list],
                                 [5, 4] if expected == 'valid' else [5])

    def test_late_ax_error_preserves_native_code_as_timeout(self):
        app = SimpleNamespace(pid=22, poll=lambda: None)
        native = Mock()
        def failed(pid, session, action, deadline, posted, operation, size):
            self.assertEqual(size, len(operation))
            operation.value = b'AXHitAtPosition'
            return -25204

        native.vp_menu.side_effect = failed
        with patch.object(probe, 'now', side_effect=[10, 16]):
            row = {}
            self.assertTrue(probe.menu_samples(native, app, 7, 10, row))
        self.assertEqual(row['menu_ready_ms']['status'], 'timeout')
        self.assertEqual(row['menu_ready_ms']['error_code'], -25204)
        self.assertEqual(row['menu_ready_ms']['error_operation'], 'AXHitAtPosition')
        self.assertEqual([call.args[2] for call in native.vp_menu.call_args_list], [probe.BUTTON])

    def test_process_check_refuses_before_profile_and_spawn_with_safe_receipt(self):
        native = Mock()

        def denied(main, test, raw, operation):
            self.assertEqual((main, test, raw), (b'voiceport-app', b'voiceport-test-app', b'voiceport-macos'))
            ctypes.cast(operation, ctypes.POINTER(ctypes.c_int))[0] = 3
            return -errno.EPERM

        native.vp_running_app.side_effect = denied
        with (patch.object(probe, 'app_preferences') as preferences,
              patch.object(probe.subprocess, 'Popen') as spawn):
            for stage, call in (
                ('before_profile', lambda: probe.paired_sample(native, 7, None, None, {}, 60)),
                ('before_spawn', lambda: probe.sample(native, 7, None, None, None, None, {'iteration': 1})),
            ):
                with self.subTest(stage=stage), self.assertRaises(probe.ProcessCheckError) as denied_check:
                    call()
                self.assertEqual(denied_check.exception.receipt,
                                 {'stage': stage, 'status': 'unavailable', 'operation': 'table_read', 'errno': errno.EPERM})
            preferences.assert_not_called()
            spawn.assert_not_called()

    def test_guest_process_presence_is_rejected_and_clear_snapshot_is_accepted(self):
        native = Mock()
        native.vp_running_app.side_effect = [1, 0]
        with self.assertRaises(probe.ProcessCheckError) as occupied:
            probe.refuse_running_app(native, 'synthetic_preflight')
        self.assertEqual(occupied.exception.receipt, {'stage': 'synthetic_preflight', 'status': 'occupied'})
        probe.refuse_running_app(native, 'synthetic_preflight')

    def test_idle_end_is_checked_once_even_if_state_recovers(self):
        native = Mock()
        app = Mock()
        app.poll.return_value = None
        clock = [10]

        def wait(timeout):
            clock[0] += timeout
            raise subprocess.TimeoutExpired('synthetic-app', timeout)

        app.wait.side_effect = wait

        def usage(pid, values, sampled):
            ctypes.cast(sampled, ctypes.POINTER(ctypes.c_double))[0] = clock[0]
            return 1

        native.vp_usage.side_effect = usage
        ready = Mock(side_effect=[True, False, True])
        with patch.object(probe, 'now', side_effect=lambda: clock[0]):
            row = probe.idle_sample(native, app, ready)
        self.assertEqual([call.args[0] for call in ready.call_args_list], [15, 75])
        self.assertEqual(row, dict(status='failed', phase='after_window', reason='condition_not_satisfied'))

    def test_idle_interval_includes_pause_after_first_counter_read(self):
        native = Mock()
        clock = [0]

        def usage(pid, values, sampled=None):
            values[0] = clock[0] * 1_000_000_000
            if sampled is not None:
                ctypes.cast(sampled, ctypes.POINTER(ctypes.c_double))[0] = clock[0]
            if clock[0] == 0:
                clock[0] += 6
            return 1

        def wait(timeout):
            clock[0] += timeout
            raise subprocess.TimeoutExpired('synthetic-app', timeout)

        native.vp_usage.side_effect = usage
        app = Mock()
        app.wait.side_effect = wait
        app.poll.return_value = None
        with patch.object(probe, 'now', side_effect=lambda: clock[0]):
            row = probe.idle_sample(native, app, lambda _: True)
        self.assertEqual((row['status'], row['window_seconds'], row['cpu_pct_single_core']), ('valid', 66, 100))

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
        snapshots = iter([(0, (0, 3, 4, 100)), (60, (6_000_000_000, 7, 11, 300))])

        def usage(pid, values, sampled):
            stamp, counters = next(snapshots)
            values[:] = counters
            ctypes.cast(sampled, ctypes.POINTER(ctypes.c_double))[0] = stamp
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
        native.vp_running_app.return_value = 1
        with patch.object(probe.subprocess, 'Popen') as spawn:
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

    def test_pair_alternates_pinned_builds_and_compares_first_and_warm_separately(self):
        args = SimpleNamespace(app=Path('/base/VoicePort.app'), candidate_app=Path('/candidate/VoicePort.app'),
                               release=('0.3.21', '27', 'A1B2C3D4E5'), candidate_release=('0.3.22', '28'),
                               pair_commits=('a' * 40, 'b' * 40), runs=3, preview=False)
        report = {'rows': [], 'builds': {}, 'runs': args.runs, 'idle_seconds': 60}

        def launch(native, session, bundle, out, row, seconds):
            self.assertEqual(seconds, 60)
            row.update(cleanup_confirmed=True, profile_cleanup_confirmed=True, exit_code=-15,
                       menu_usable_ms=probe.observation('valid', ms=row['iteration'] * 10),
                       idle=probe.observation('valid', rss_bytes=row['iteration'] * 100))

        with (patch.object(probe, 'release_bundle', side_effect=lambda path, *a, **k: path) as verify,
              patch.object(Path, 'samefile', return_value=False),
              patch.object(probe, 'bundle_identity', side_effect=str), patch.object(probe, 'write_report'),
              patch.object(probe, 'paired_sample', side_effect=launch) as sample):
            probe.run_pair(Mock(), 7, args, Path('/out'), report)
            self.assertEqual([call.args[0] for call in verify.call_args_list], [args.app, args.candidate_app] * 2)
            self.assertTrue(all(build['verified_after'] for build in report['builds'].values()))
        self.assertEqual([call.args[2] for call in sample.call_args_list], [args.app, args.candidate_app] * 3)
        self.assertEqual([(row['round'], row['side'], row['build'], row['commit']) for row in report['rows']],
                         [(i, side, build, sha) for i in range(1, 4) for side, build, sha in
                          (('base', '27', 'a' * 40), ('candidate', '28', 'b' * 40))])
        probe.finish_pair(report)
        self.assertEqual(report['exit_code'], 0)
        self.assertEqual(report['comparison']['first']['menu_usable_ms']['base']['n'], 1)
        warm = report['comparison']['warm']['menu_usable_ms']
        self.assertEqual((warm['base']['n'], warm['base']['p50'], warm['base']['p95']), (2, 30, 50))
        self.assertEqual(warm['delta'], {'p50': 10, 'p95': 10})
        self.assertEqual(report['comparison']['warm']['idle_rss_bytes']['delta'], {'p50': 100, 'p95': 100})
        report['rows'][-1]['menu_usable_ms'] = probe.observation('unavailable')
        probe.finish_pair(report)
        self.assertEqual(report['exit_code'], 1)
        warm = report['comparison']['warm']
        self.assertIsNone(warm['menu_usable_ms']['delta'])
        self.assertEqual(warm['menu_usable_ms']['candidate']['counts']['unavailable'], 1)
        self.assertIsNotNone(warm['idle_rss_bytes']['delta'])
        report['rows'][-1]['profile_cleanup_confirmed'] = False
        probe.finish_pair(report)
        self.assertIsNone(report['comparison']['warm']['idle_rss_bytes']['delta'])

    def test_pair_never_writes_an_existing_preferences_domain(self):
        with (patch.object(probe, 'refuse_running_app'),
              patch.object(probe, 'app_preferences', return_value={'existing': True}),
              patch.object(probe, 'defaults') as defaults, patch.object(probe, 'sample') as launch):
            with self.assertRaisesRegex(ValueError, 'preferences already exist'):
                probe.paired_sample(Mock(), 7, Path('/app'), Path('/out'), {}, 60)
        defaults.assert_not_called()
        launch.assert_not_called()

    def test_pair_removes_owned_preferences_after_failed_launch(self):
        row = {}
        with (patch.object(probe, 'refuse_running_app'), patch.object(probe, 'app_preferences',
              side_effect=[{}, probe.PAIR_PROFILE, probe.PAIR_PROFILE, {}]), patch.object(
              probe, 'defaults') as defaults, patch.object(probe, 'sample', side_effect=OSError('launch failure'))):
            with self.assertRaisesRegex(OSError, 'launch failure'):
                probe.paired_sample(Mock(), 7, Path('/app'), Path('/out'), row, 60)
        self.assertTrue(row['profile_cleanup_confirmed'])
        self.assertEqual([call.args[0] for call in defaults.call_args_list], ['import', 'delete'])

    def test_pair_cleans_owned_preferences_despite_pre_delete_read_timeout(self):
        timeout = subprocess.TimeoutExpired(['defaults', 'export'], 5)
        row = {}
        with (patch.object(probe, 'refuse_running_app'), patch.object(probe, 'app_preferences',
              side_effect=[{}, probe.PAIR_PROFILE, timeout, {}]), patch.object(probe, 'defaults') as defaults,
              patch.object(probe, 'sample', side_effect=OSError('launch failure'))):
            with self.assertRaisesRegex(OSError, 'launch failure'):
                probe.paired_sample(Mock(), 7, Path('/app'), Path('/out'), row, 60)
        self.assertEqual([call.args[0] for call in defaults.call_args_list], ['import', 'delete'])
        self.assertTrue(row['profile_cleanup_confirmed'])
        self.assertEqual(row['profile_cleanup_errors'], {'before_delete': str(timeout)})

    def test_pair_does_not_delete_preferences_after_unconfirmed_import(self):
        row = {}
        with (patch.object(probe, 'refuse_running_app'), patch.object(probe, 'app_preferences', return_value={}),
              patch.object(probe, 'defaults', side_effect=subprocess.TimeoutExpired('import', 5)) as defaults,
              patch.object(probe, 'sample') as launch):
            with self.assertRaises(subprocess.TimeoutExpired):
                probe.paired_sample(Mock(), 7, Path('/app'), Path('/out'), row, 60)
        self.assertEqual([call.args[0] for call in defaults.call_args_list], ['import'])
        self.assertFalse(row['profile_cleanup_confirmed'])
        launch.assert_not_called()
