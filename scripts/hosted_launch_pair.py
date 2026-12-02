#!/usr/bin/env python3
"""One-time hosted Aqua control and paired launch receipt for Item 211."""
import ctypes
import errno
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import launch_performance as launch

CANDIDATE = 'f2985505c7355bd1e0496c9c7a8f1a66968f486b'
REF = 'refs/heads/ci/item211-launch-pair-aqua-startup-f2985505c735'
CERT = '1a1a00fbf1e9bebf01d4da85f0561f4bc18e2eaa'
BUILDS = (
    ('0.3.21', '27', 'ac12dc34a5e267fc07981f16ccbcf1344a3d7ad1',
     '66abb5bc324df2f0d9a1a188f0ea5dec1a5df62dd0ac64e1d89826c02462ec5c'),
    ('0.3.22', '28', '18bebd9d03951d9bb7641f81fcb972b7f87d1954',
     '58883e2a65f680df4989d705c6067d601bea312441f62a6a1164f391f340adb1'),
)
RUNS = 30
IDLE_SECONDS = 60
MEASUREMENT_TIMEOUT = 175 * 60
SYNTHETIC_ID = 'org.voiceport.synthetic.launchpair'
TEMP = Path(os.environ['RUNNER_TEMP']).resolve()
WORK = TEMP / 'voiceport-launch-pair'
RECEIPT = TEMP / 'voiceport-launch-pair-receipt' / 'receipt.json'
SOURCES = {
    '.github/workflows/item211-launch-pair-once.yml',
    'scripts/hosted_launch_pair.py',
    'scripts/hosted_launch_pair_menu.m',
}
TRACE = ctypes.CFUNCTYPE(None, ctypes.c_char_p, ctypes.c_int, ctypes.c_double)
TRACE_STAGES = {
    'AXSetMessagingTimeout', 'AXExtrasMenuBar', 'AXChildren', 'AXIdentifier', 'AXGetPid',
    'AXPosition', 'AXSize', 'AXHitAtPosition', 'AXShownMenuUIElement', 'AXTitle', 'AXEnabled',
    'AXCopyActionNames', 'AXCancel', 'AXPress', 'status_matches', 'target_matches', 'owner_matches',
    'button_on_screen', 'target_on_screen', 'click_dispatched', 'menu_closed',
}
BUTTON, CLOSED, OPEN, CLICK, PRESS = 0, 1, 2, 4, 5
CANNOT_COMPLETE = -25204
EVENTS = ('ready', 'right_mouse_up', 'target_action')


class Unavailable(ValueError):
    pass


def capture(*command, timeout=8):
    return subprocess.check_output(command, text=True, stdin=subprocess.DEVNULL, stderr=subprocess.PIPE,
                                   timeout=timeout).strip()


def boot_uuid(timeout=8):
    return capture('/usr/sbin/sysctl', '-n', 'kern.bootsessionuuid', timeout=timeout)


def aqua_context():
    if capture('/usr/sbin/sysctl', '-n', 'kern.hv_vmm_present') != '1':
        raise Unavailable('macos_guest_required')
    boot = boot_uuid()
    context = capture('/bin/launchctl', 'print', f'gui/{os.geteuid()}')
    match = re.search(r'(?ms)^\s*security context\s*=\s*\{([^{}]*)\}', context)
    asid = re.search(r'(?m)^\s*asid\s*=\s*(0x[0-9a-fA-F]+|[0-9]+)\s*$', match[1]) if match else None
    session = int(asid[1], 16 if asid[1].startswith('0x') else 10) if asid else 0
    if not boot or not 0 < session < 2**32 - 1:
        raise Unavailable('aqua_session_not_found')
    return boot, session


def verify_runner():
    identity = {'GITHUB_REPOSITORY': 'forwaryan/voiceport', 'GITHUB_REF': REF, 'GITHUB_EVENT_NAME': 'push',
                'GITHUB_RUN_ATTEMPT': '1', 'RUNNER_ENVIRONMENT': 'github-hosted', 'RUNNER_OS': 'macOS',
                'RUNNER_ARCH': 'ARM64'}
    if any(os.environ.get(key) != value for key, value in identity.items()) or platform.machine() != 'arm64':
        raise Unavailable('unexpected_runner_or_ref')
    sha = os.environ.get('GITHUB_SHA', '')
    event = json.loads(Path(os.environ['GITHUB_EVENT_PATH']).read_bytes())
    if (not re.fullmatch(r'[0-9a-f]{40}', sha) or event.get('ref') != REF or event.get('after') != sha
            or event.get('before') != '0' * 40 or event.get('created') is not True or event.get('deleted') is not False):
        raise Unavailable('unexpected_branch_creation_event')
    if capture('git', 'rev-list', '--parents', '-n', '1', 'HEAD').split() != [sha, CANDIDATE]:
        raise Unavailable('unexpected_candidate_parent')
    changed = capture('git', 'diff', '--name-status', '--no-renames', CANDIDATE, 'HEAD').splitlines()
    if set(changed) != {f'A\t{name}' for name in SOURCES} or capture('git', 'status', '--porcelain'):
        raise Unavailable('unexpected_workflow_source_diff')


def verify_sandbox():
    # The workflow runs both preflight and measure under the same policy.
    first, second = socket.socketpair()
    with first, second, socket.socket() as ip:
        second.settimeout(1)
        ip.settimeout(1)
        first.sendall(b'x')
        if second.recv(1) != b'x' or ip.connect_ex(('127.0.0.1', 1)) not in (errno.EACCES, errno.EPERM):
            raise Unavailable('sandbox_policy_unconfirmed')


def capabilities(native, session):
    return {'aqua_console': bool(native.vp_console(session)),
            'accessibility_observation': bool(native.vp_can_observe()),
            'event_posting': bool(native.vp_can_click())}


def fixture_library(build=False):
    path = WORK / 'fixture-diagnostics.dylib'
    if build:
        capture('/usr/bin/clang', '-DVP_HOSTED_AX', '-dynamiclib', '-fobjc-arc', '-Wall', '-Werror',
                '-framework', 'AppKit', '-framework', 'ApplicationServices', '-framework', 'Security',
                str(launch.ROOT / 'scripts/hosted_launch_pair_menu.m'), '-o', str(path), timeout=60)
    native = launch.load_native_probe(path)
    native.vp_fixture_identity.argtypes = (ctypes.c_int, ctypes.c_char_p, ctypes.c_char_p)
    native.vp_fixture_identity.restype = ctypes.c_uint
    native.vp_fixture_action.argtypes = (ctypes.c_int, ctypes.c_uint, ctypes.c_int, ctypes.c_double,
                                        ctypes.POINTER(ctypes.c_double), TRACE)
    return native


def event_times(log, nonce, pid, *, strict=False):
    with log.open('rb') as file:
        data = file.read(1025)
    lines = data.split(b'\n')
    # A concurrent append can have a partial final line. It cannot certify an event.
    if len(data) > 1024 or len(lines) > len(EVENTS) + 1 or (lines[-1] and (strict or len(lines) > len(EVENTS))):
        raise Unavailable('unexpected_fixture_receipt')
    times = []
    for stage, line in zip(EVENTS, lines[:-1]):
        prefix, _, timestamp = line.rpartition(b' ')
        if prefix != f'{stage} {nonce} {pid}'.encode('ascii') or not re.fullmatch(rb'[1-9][0-9]{0,19}', timestamp):
            raise Unavailable('unexpected_fixture_receipt')
        times.append(int(timestamp) / 1e9)
        if len(times) > 1 and times[-1] <= times[-2]:
            raise Unavailable('unexpected_fixture_receipt')
    return times


def control_actions(native, boot, session, process, binary, log, nonce, started, report):
    pid = process.pid
    bundle = binary.parents[2]

    def check(deadline, *, registering=False):
        remaining = deadline - launch.now()
        if remaining <= 0:
            raise Unavailable('synthetic_phase_timeout')
        if process.poll() is not None:
            raise Unavailable('synthetic_process_exited')
        if boot_uuid(timeout=min(remaining, 1)) != boot:
            raise Unavailable('aqua_boot_changed')
        if not all(capabilities(native, session).values()):
            raise Unavailable('synthetic_permissions_or_session_changed')
        identity = native.vp_fixture_identity(pid, os.fsencode(bundle), os.fsencode(binary))
        report['identity'] = dict(zip(('physical_executable', 'registered_bundle', 'registered_executable',
                                       'appkit_finished_launching'), (bool(identity & bit) for bit in (1, 2, 4, 8))))
        if identity != 15 and not registering:
            raise Unavailable('synthetic_process_identity_changed')
        return identity == 15

    def wait_for_events(expected, earliest, *, registering=False):
        deadline = launch.now() + launch.DEADLINE
        while launch.now() < deadline:
            identity = check(deadline, registering=registering)
            times = event_times(log, nonce, pid)
            observed = launch.now()
            if len(times) > expected or (len(times) == expected and not earliest <= times[-1] <= observed):
                raise Unavailable('unexpected_fixture_receipt')
            if len(times) == expected and identity and observed < deadline:
                report['callbacks'][EVENTS[expected - 1]] = round((times[-1] - started) * 1000, 3)
                return
            time.sleep(0.05)
        raise Unavailable('synthetic_readiness_unconfirmed' if registering else EVENTS[expected - 1] + '_unconfirmed')

    def probe(label, action, deadline, *, posted=None, attempt_budget=None):
        check(deadline)
        operations = []

        @TRACE
        def trace(stage, code, elapsed_ms):
            stage = stage.decode('ascii')
            if len(operations) < 64:
                operations.append({'stage': stage if stage in TRACE_STAGES else 'other',
                                   'code': code, 'elapsed_ms': round(elapsed_ms, 3)})

        call_start = launch.now()
        end = min(deadline, call_start + attempt_budget) if attempt_budget else deadline
        if call_start >= end:
            raise Unavailable('synthetic_phase_timeout')
        code = native.vp_fixture_action(pid, session, action, end, posted, trace)
        sample = {'code': code, 'elapsed_ms': round((launch.now() - call_start) * 1000, 3), 'ax': operations}
        if label == 'button':
            report['ax'].setdefault(label, []).append(sample)
        else:
            report['ax'][label] = sample
        if launch.now() >= deadline or (code == 1 and launch.now() >= end):
            raise Unavailable('synthetic_phase_timeout')
        if any(op['stage'] == 'owner_matches' and op['code'] != 1 or
               op['stage'] in ('status_matches', 'target_matches') and op['code'] > 1 for op in operations):
            raise Unavailable('synthetic_ax_identity_mismatch')
        if any(op['stage'] in ('button_on_screen', 'target_on_screen') and op['code'] == 0 for op in operations):
            if any(op['stage'] == 'AXHitAtPosition' and op['code'] == 0 for op in operations):
                raise Unavailable('synthetic_screen_hit_mismatch')
        return code

    def observe(label, action):
        deadline = launch.now() + launch.DEADLINE
        while launch.now() < deadline:
            code = probe(label, action, deadline)
            if code == 1:
                return
            if code != 0:
                break
            time.sleep(0.05)
        raise Unavailable(f'synthetic_{label}_unconfirmed')

    report.update(pid=pid, callbacks={}, ax={})
    wait_for_events(1, started, registering=True)
    deadline = launch.now() + launch.DEADLINE
    for attempt in range(3):
        code = probe('button', BUTTON, deadline, attempt_budget=1.25)
        if code == 1:
            break
        if code != CANNOT_COMPLETE or attempt == 2:
            raise Unavailable('synthetic_button_unconfirmed')
        time.sleep(0.1)
    if probe('initial_closed', CLOSED, launch.now() + launch.DEADLINE) != 1:
        raise Unavailable('synthetic_initial_menu_not_closed')
    if len(event_times(log, nonce, pid, strict=True)) != 1:
        raise Unavailable('unexpected_fixture_receipt')
    posted = ctypes.c_double()
    try:
        code = probe('click', CLICK, launch.now() + launch.DEADLINE, posted=ctypes.byref(posted))
    finally:
        report['right_click_submitted'] = bool(posted.value)
    if code != 1 or not posted.value:
        raise Unavailable('synthetic_click_dispatch_unconfirmed')
    wait_for_events(2, posted.value)
    observe('target', OPEN)
    if len(event_times(log, nonce, pid, strict=True)) != 2:
        raise Unavailable('unexpected_fixture_receipt')
    pressed = ctypes.c_double()
    try:
        code = probe('press', PRESS, launch.now() + launch.DEADLINE, posted=ctypes.byref(pressed))
    finally:
        report['ax_press_submitted'] = bool(pressed.value)
    if code != 1 or not pressed.value:
        raise Unavailable('synthetic_ax_press_unconfirmed')
    wait_for_events(3, pressed.value)
    observe('final_closed', CLOSED)


def synthetic_preferences_empty():
    preferences = plistlib.loads(launch.defaults('export', SYNTHETIC_ID, '-'))
    if not isinstance(preferences, dict):
        raise Unavailable('unexpected_fixture_preferences')
    return not preferences


def fixture_startup_reason(path):
    try:
        with path.open('rb') as stderr:
            record = stderr.read(80)
    except OSError:
        return 'unclassified'
    for reason in ('invalid_arguments', 'activation_policy_rejected', 'activation_policy_unconfirmed'):
        if record == f'fixture_startup:{reason}\n'.encode('ascii'):
            return reason
    return 'unclassified'


def synthetic_control(native, boot, session, report):
    if not synthetic_preferences_empty():
        raise Unavailable('synthetic_preferences_not_empty')
    directory = Path(tempfile.mkdtemp(prefix='synthetic-', dir=WORK))
    log = WORK / 'fixture.stdout'
    errors_log = WORK / 'fixture.stderr'
    process = None
    nonce = secrets.token_hex(16)
    cleanup = report['cleanup'] = {}
    try:
        app = directory / 'MenuProbe.app' / 'Contents'
        binary = app / 'MacOS' / 'MenuProbe'
        binary.parent.mkdir(parents=True)
        (app / 'Info.plist').write_bytes(plistlib.dumps(dict(CFBundleExecutable='MenuProbe',
            CFBundleIdentifier=SYNTHETIC_ID, CFBundleName='MenuProbe', CFBundlePackageType='APPL', LSUIElement=True)))
        capture('/usr/bin/clang', '-fobjc-arc', '-Wall', '-Werror', '-framework', 'AppKit',
                str(launch.ROOT / 'scripts/hosted_launch_pair_menu.m'), '-o', str(binary), timeout=60)
        with log.open('xb') as output, errors_log.open('xb') as errors:
            with launch.deferred_termination() as pending:
                started = launch.now()
                process = subprocess.Popen([binary, nonce], cwd=directory, stdin=subprocess.DEVNULL,
                                           stdout=output, stderr=errors, start_new_session=True,
                                           env={'PATH': os.defpath, 'TMPDIR': str(directory)})
            if pending:
                raise KeyboardInterrupt
            control_actions(native, boot, session, process, binary, log, nonce, started, report)
    finally:
        try:
            if process is not None:
                row = {}
                try:
                    launch.settle_app(process, row)
                finally:
                    cleanup.update({key: row[key] for key in ('cleanup_confirmed', 'exit_before_cleanup', 'exit_code')
                                    if key in row})
                    if 78 in (row.get('exit_before_cleanup'), row.get('exit_code')):
                        cleanup['fixture_startup_failure'] = fixture_startup_reason(errors_log)
                if not launch.process_failed(row):
                    cleanup['callback_sequence_confirmed'] = len(
                        event_times(log, nonce, process.pid, strict=True)) == len(EVENTS)
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            cleanup['process_check_error'] = type(error).__name__
        finally:
            if process is None or cleanup.get('cleanup_confirmed'):
                try:
                    if process is not None and not synthetic_preferences_empty():
                        launch.defaults('delete', SYNTHETIC_ID)
                    cleanup['synthetic_preferences_empty'] = synthetic_preferences_empty()
                    shutil.rmtree(directory)
                    cleanup['temporary_state_removed'] = not os.path.lexists(directory)
                except (OSError, ValueError, subprocess.SubprocessError) as error:
                    cleanup['state_cleanup_error'] = type(error).__name__
            try:
                cleanup['guest_account'] = launch.guest_account_state(native)
                cleanup['same_boot_and_session'] = aqua_context() == (boot, session) and bool(native.vp_console(session))
            except (OSError, ValueError, subprocess.SubprocessError) as error:
                cleanup['guest_check_error'] = type(error).__name__
            cleanup['private_logs'] = {path.name: launch.file_identity(path)
                                       for path in (log, errors_log) if path.is_file()}
    if not (cleanup.get('cleanup_confirmed') and cleanup.get('callback_sequence_confirmed')
            and cleanup.get('synthetic_preferences_empty') and cleanup.get('temporary_state_removed')
            and cleanup.get('same_boot_and_session') and all(cleanup.get('guest_account', {}).get(key) is True
                for key in ('recording_cache_empty', 'preferences_empty'))):
        raise Unavailable('synthetic_cleanup_unconfirmed')


def preflight(receipt):
    boot, session = aqua_context()
    verify_sandbox()
    with launch.termination_signals(), launch.full_suite_lock(launch.ROOT):
        native = fixture_library(build=True)
        checks = receipt['preflight'] = capabilities(native, session)
        checks['sandbox_unix_allowed_ip_denied'] = True
        if not checks['aqua_console']:
            raise Unavailable('aqua_console_unavailable')
        if not checks['accessibility_observation'] or not checks['event_posting']:
            raise Unavailable('runner_event_permissions_unavailable')
        checks['guest_account_before'] = launch.guest_account_state(native)
        if not all(checks['guest_account_before'].values()):
            raise Unavailable('guest_voiceport_account_not_empty')
        launch.refuse_running_app(native, 'synthetic_preflight')
        checks['guest_process_check_clear'] = True
        synthetic_control(native, boot, session, checks)
        launch.write_report(WORK / 'aqua.json', [boot, session])


def public_observation(value):
    """Publish fixed probe fields, omitting exception text, paths and arbitrary error codes."""
    fields = ('status', 'ms', 'rss_bytes', 'window_seconds', 'cpu_pct_single_core', 'package_idle_wakeups',
              'interrupt_wakeups', 'phase', 'posted', 'error_code', 'prior_error_code', 'exit_code')
    published = {key: value[key] for key in fields if key in value}
    for key in ('error_code', 'prior_error_code'):
        if key in published and not (type(published[key]) is int or published[key] in ('timeout', 'busy', 'app_not_running')):
            del published[key]
    if value.get('error_operation') in TRACE_STAGES:
        published['error_operation'] = value['error_operation']
    if value.get('reason') in {'accessibility_observation_unavailable', 'event_posting_unavailable',
                               'closed_owned_status_item_unconfirmed', 'first_run_window',
                               'condition_not_satisfied', 'process_exited_during_idle',
                               'start_counters_unavailable', 'end_counters_unavailable', 'invalid_counter_window'}:
        published['reason'] = value['reason']
    return published


def formal_report(report, boot, session):
    if (report.get('status') != 'completed' or report.get('exit_code') != 0 or report.get('mode') != 'launch_pair'
            or report.get('control') != 'A/B' or report.get('runs') != RUNS or report.get('idle_seconds') != IDLE_SECONDS
            or report.get('smoke') is not False or report.get('guest') != {'boot_uuid': boot, 'aqua_session_id': session}):
        return False
    account = {'recording_cache_empty': True, 'preferences_empty': True}
    if report.get('guest_account') != {'before': account, 'after': account} or len(report.get('rows', [])) != 2 * RUNS:
        return False
    for side, (version, build, commit, _) in zip(('base', 'candidate'), BUILDS):
        identity = report['builds'][side]
        if not (identity['verified_before'] and identity['verified_after'] and
                (identity['version'], identity['build'], identity['commit']) == (version, build, commit)):
            return False
    for index, row in enumerate(report['rows']):
        side = ('base', 'candidate')[index % 2]
        identity = report['builds'][side]
        if not (row['iteration'] == index + 1 and row['round'] == index // 2 + 1 and row['side'] == side
                and row['cohort'] == ('first' if index < 2 else 'warm')
                and all(row[key] == identity[key] for key in ('version', 'build', 'commit'))
                and row['menu_usable_ms']['status'] == 'valid' and row['idle']['status'] == 'valid'
                and row['idle']['window_seconds'] >= IDLE_SECONDS and not launch.process_failed(row)
                and row['profile_cleanup_confirmed'] and row['recording_cache_empty']):
            return False
    for cohort, count in (('first', 1), ('warm', RUNS - 1)):
        for metric in ('menu_usable_ms', 'idle_rss_bytes'):
            summary = report['comparison'][cohort][metric]
            if summary['delta'] is None or any(summary[side]['n'] != count for side in ('base', 'candidate')):
                return False
    return True


def measurement_summary(report, out, formal):
    result = {key: report[key] for key in ('status', 'mode', 'exit_code', 'builds', 'profile', 'control', 'machine',
                                         'runs', 'idle_seconds', 'smoke') if key in report}
    result['coverage'] = 'formal_30_pairs' if formal else 'incomplete'
    check = report.get('process_check', {})
    if check.get('stage') in ('before_profile', 'before_spawn') and check.get('status') in ('occupied', 'unavailable'):
        result['process_check'] = {key: check[key] for key in ('stage', 'status')}
        if (check.get('operation') in ('table_size', 'table_allocate', 'table_read', 'table_validate', 'executable_name')
                and type(check.get('errno')) is int and 0 < check['errno'] < 256):
            result['process_check'].update(operation=check['operation'], errno=check['errno'])
    result['guest_account'] = {stage: report['guest_account'][stage] for stage in ('before', 'after')
                               if stage in report.get('guest_account', {})}
    result['raw_logs'] = {file.name: launch.file_identity(file) for file in out.iterdir()
                          if re.fullmatch(r'launch-[0-9]{2}\.(stdout|stderr)', file.name)}
    result['comparison'] = {
        cohort: {metric: {**summary, 'delta': summary['delta'] if formal else None}
                 for metric, summary in values.items()}
        for cohort, values in report.get('comparison', {}).items()}
    metrics = (*launch.METRICS, 'menu_usable_ms', 'menu_reset')
    properties = ('round', 'iteration', 'side', 'cohort', 'commit', 'version', 'build', 'pid',
                  'cleanup_confirmed', 'profile_cleanup_confirmed', 'recording_cache_empty',
                  'exit_before_cleanup', 'exit_code')
    result['rows'] = [{**{key: row[key] for key in properties if key in row},
                       **{key: public_observation(row[key]) for key in metrics if key in row}}
                      for row in report['rows']]
    return result


def run_measurement(command, receipt):
    # Give the unchanged probe time to settle its separate app group and write its final report.
    with (WORK / 'measurement.stdout').open('xb') as stdout, (WORK / 'measurement.stderr').open('xb') as stderr:
        with launch.termination_signals():
            with launch.deferred_termination() as pending:
                process = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=stdout, stderr=stderr,
                                           start_new_session=True)
            try:
                if pending:
                    raise KeyboardInterrupt
                receipt['measurement_status'] = 'started'
                launch.write_report(RECEIPT, receipt)
                process.wait(timeout=MEASUREMENT_TIMEOUT)
            except (KeyboardInterrupt, OSError, subprocess.TimeoutExpired) as error:
                receipt['measurement_interrupted'] = type(error).__name__
                with launch.deferred_termination():
                    process.terminate()
                    try:
                        process.wait(timeout=45)
                    except subprocess.TimeoutExpired:
                        receipt['measurement_forced_stop'] = True
                        process.kill()
                        process.wait(timeout=2)
            finally:
                receipt['measurement_exit_code'] = process.returncode


def measure(receipt):
    if receipt.get('status') != 'preflight_passed' or receipt.get('exit_code') != 0:
        raise Unavailable('synthetic_positive_control_unconfirmed')
    verify_sandbox()
    boot, session = aqua_context()
    if [boot, session] != json.loads((WORK / 'aqua.json').read_bytes()):
        raise Unavailable('aqua_session_changed')
    apps = []
    for version, _, _, expected_digest in BUILDS:
        directory = WORK / version
        archive = directory / f'VoicePort-v{version}-macos-arm64.zip'
        if launch.file_identity(archive)['sha256'] != expected_digest:
            raise Unavailable('release_archive_digest_mismatch')
        destination = directory / 'unpacked'
        destination.mkdir(mode=0o700)
        capture('/usr/bin/ditto', '-x', '-k', str(archive), str(destination), timeout=60)
        apps.append(destination / 'VoicePort.app')
    native = fixture_library()
    if aqua_context() != (boot, session) or not all(capabilities(native, session).values()):
        raise Unavailable('measurement_permissions_or_session_changed')
    if not all(launch.guest_account_state(native).values()) or not synthetic_preferences_empty():
        raise Unavailable('guest_account_changed_before_measurement')
    launch.refuse_running_app(native, 'measurement_preflight')
    receipt['measurement_process_check_clear'] = True
    first, second = BUILDS
    out = WORK / 'raw'
    results = out / 'report.json'
    command = [sys.executable, '-I', '-B', str(launch.ROOT / 'scripts/launch_performance.py'),
               '--authorized-isolated-vm', boot, str(session), '--app', apps[0],
               '--release', first[0], first[1], CERT, '--candidate-app', apps[1],
               '--candidate-release', second[0], second[1], '--pair-commits', first[2], second[2],
               '--preview', '--runs', str(RUNS), '--idle-seconds', str(IDLE_SECONDS), '--evidence-dir', out]
    receipt.update(status='measurement_running', measurement_status='starting')
    launch.write_report(RECEIPT, receipt)
    run_measurement(command, receipt)
    receipt['private_measurement_logs'] = {name: launch.file_identity(WORK / name)
                                           for name in ('measurement.stdout', 'measurement.stderr')}
    formal = False
    if results.is_file():
        report = json.loads(results.read_bytes())
        formal = (receipt['measurement_exit_code'] == 0 and 'measurement_interrupted' not in receipt
                  and formal_report(report, boot, session))
        receipt['raw_report_identity'] = launch.file_identity(results)
        receipt['measurement'] = measurement_summary(report, out, formal)
    receipt['measurement_status'] = 'completed' if formal else 'incomplete'
    if not formal:
        raise Unavailable('benchmark_incomplete')


def main():
    os.umask(0o077)
    if len(sys.argv) != 2 or sys.argv[1] not in ('preflight', 'measure'):
        return 2
    mode = sys.argv[1]
    receipt = {'schema_version': 4, 'candidate': CANDIDATE, 'run': os.environ.get('GITHUB_RUN_ID'),
               'checkout': os.environ.get('GITHUB_SHA'), 'measurement_status': 'skipped',
               'requested': {'pairs': RUNS, 'idle_seconds': IDLE_SECONDS, 'timeout_seconds': MEASUREMENT_TIMEOUT}}
    try:
        if mode == 'preflight':
            RECEIPT.parent.mkdir(mode=0o700)
        verify_runner()
        if mode == 'preflight':
            WORK.mkdir(mode=0o700)
            preflight(receipt)
        else:
            previous = json.loads(RECEIPT.read_bytes())
            if any(previous.get(key) != receipt[key] for key in ('schema_version', 'candidate', 'run', 'checkout', 'requested')):
                raise Unavailable('unexpected_preflight_receipt')
            receipt = previous
            measure(receipt)
        receipt['status'] = 'preflight_passed' if mode == 'preflight' else 'completed'
        receipt['exit_code'] = 0
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError, KeyboardInterrupt) as error:
        if receipt['measurement_status'] in ('starting', 'started'):
            receipt['measurement_status'] = 'incomplete'
        receipt.update(status='not_measured' if mode == 'preflight' else 'incomplete', exit_code=1,
                       reason=str(error) if isinstance(error, Unavailable) else type(error).__name__)
        if isinstance(error, launch.ProcessCheckError):
            receipt['process_check'] = error.receipt
    if RECEIPT.parent.is_dir():
        launch.write_report(RECEIPT, receipt)
    print(f"{mode}: {receipt['status']} ({receipt.get('reason', 'ok')})")
    return receipt['exit_code']


if __name__ == '__main__':
    sys.exit(main())
