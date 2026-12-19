#!/usr/bin/env python3
"""Measure one or two staged macOS bundles in a reserved, disposable Aqua VM."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import ctypes
import errno
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import signal
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from check_bundle import APP_ID, APP_NAME, CLI, MAIN, TEST_MAIN
from macos_artifacts import validate_identity_options, verify_app
from performance_baseline import file_identity, percentiles
from verification_run import (cleanup_group, deferred_termination, full_suite_lock,
                              run_check, termination_signals, write_report)

ROOT = Path(__file__).resolve().parents[1]
DEADLINE = 5
IDLE_SECONDS = 60
METRICS = ('ipc_ready_ms', 'menu_ready_ms', 'first_click_ms', 'warm_click_ms', 'idle')
PAIRED_METRICS = {'menu_usable_ms': 'ms', 'idle': 'rss_bytes'}
PAIR_PROFILE = {'didShowFirstRunChecks': True, 'automaticallyCheckForUpdates': False,
                'automaticPaste': False}
BUTTON, CLOSED, OPEN, DISMISS, CLICK = range(5)  # Matches the native operation enum.


class FirstRunWindow(ValueError):
    pass


class ObservationError(ValueError):
    def __init__(self, reason, code, *, retry=False, operation=None):
        super().__init__(reason)
        self.code = code
        self.retry = retry
        self.operation = operation


class ProcessCheckError(ValueError):
    def __init__(self, stage, result, operation):
        self.receipt = {'stage': stage, 'status': 'occupied' if result == 1 else 'unavailable'}
        if result != 1:
            self.receipt['operation'] = {1: 'table_size', 2: 'table_allocate', 3: 'table_read',
                                         4: 'table_validate', 5: 'executable_name'}.get(operation, 'unknown')
            self.receipt['errno'] = -result if result < 0 else errno.EIO
        super().__init__('another VoicePort process is running in the guest' if result == 1 else
                         'guest process check unavailable')


def now():
    return time.clock_gettime(time.CLOCK_MONOTONIC)


def observation(status, **data):
    return {'status': status, **data}


def observe(process, start, condition, *, once=False):
    end = start + DEADLINE
    detail = {}
    while now() < end and process.poll() is None:
        error = None
        try:
            ready = condition(end)
        except (OSError, ValueError, KeyError, TypeError) as failure:
            error = failure
            ready = False
        observed = now()
        if error is not None:
            detail = {'reason': str(error)}
            if isinstance(error, ObservationError):
                detail['error_code'] = error.code
                if error.operation:
                    detail['error_operation'] = error.operation
        if observed > end:
            return observation('timeout', **detail)
        if process.poll() is not None:
            break
        if ready:
            prior = {'prior_error_code': detail['error_code']} if 'error_code' in detail else {}
            return observation('valid', ms=(observed - start) * 1000, **prior)
        if isinstance(error, FirstRunWindow):
            return observation('unavailable', reason='first_run_window')
        if isinstance(error, ObservationError) and error.retry:
            if once:
                return observation('timeout', **detail)
        elif error is not None or once:
            return observation('failed', **(detail or {'reason': 'condition_not_satisfied'}))
        time.sleep(min(0.01, end - observed))
    if process.poll() is None:
        return observation('timeout', **detail)
    return observation('failed', exit_code=process.returncode, **detail)


def status(cli, bundle, sock, process, remaining, require_idle=False):
    if remaining <= 0:
        return False
    try:
        result = subprocess.run([cli, '--socket', sock, '--json', 'status', '--expect-bundle',
                                 bundle, '--expect-pid', str(process.pid)], capture_output=True,
                                timeout=remaining, check=False)
    except subprocess.TimeoutExpired:
        return False
    reply = json.loads(result.stdout)
    if reply['schema_version'] == 1 and reply['status'] == 'error':
        code = reply['error']['code']
        if code in ('app_not_running', 'busy'):
            return False
        raise ObservationError('CLI status returned an error', code, retry=code == 'timeout')
    if reply['schema_version'] != 1 or result.returncode or reply['status'] != 'ok':
        raise ValueError('unexpected CLI status response')
    data = reply['data']
    if data['readiness']['instance'] != 'matched' or data['pid'] != process.pid or data['bundle_path'] != str(bundle):
        raise ValueError('CLI status did not match the launched process and bundle')
    return not require_idle or (data['state'] == 'idle' and data['busy'] is False and data['discovering'] is False)


def menu_samples(native, process, session, start, row):
    clicks = ('first_click_ms', 'warm_click_ms')
    usable = 'menu_usable_ms' in row
    if not native.vp_can_observe():
        missing = ('menu_ready_ms', *clicks, *(['menu_usable_ms'] if usable else []))
        row.update(dict.fromkeys(missing, observation('unavailable', reason='accessibility_observation_unavailable')))
        return True
    operation = ctypes.create_string_buffer(48)

    def menu(action, deadline, posted=None):
        operation.value = b''
        result = native.vp_menu(process.pid, session, action, deadline, posted, operation, len(operation))
        if result < 0:
            raise ObservationError('AX observation failed', result, operation=operation.value.decode('ascii'))
        return result == 1

    row['menu_ready_ms'] = observe(process, start, lambda deadline: menu(BUTTON, deadline))
    if not native.vp_can_click():
        missing = (*clicks, *(['menu_usable_ms'] if usable else []))
        row.update(dict.fromkeys(missing, observation('unavailable', reason='event_posting_unavailable')))
        return True
    if row['menu_ready_ms']['status'] != 'valid':
        if usable:
            row['menu_usable_ms'] = row['menu_ready_ms']
        return True
    for key in clicks:
        posted = ctypes.c_double()
        check = observe(process, now(), lambda deadline: menu(CLICK, deadline, ctypes.byref(posted)), once=True)
        if check['status'] == 'valid' and posted.value:
            row[key] = observe(process, posted.value, lambda deadline: menu(OPEN, deadline))
        else:
            if check['status'] == 'valid' or check.get('reason') == 'condition_not_satisfied':
                check = observation('unavailable', reason='closed_owned_status_item_unconfirmed')
            row[key] = {**check, 'phase': 'click_dispatch', 'posted': bool(posted.value)}
        if usable and key == 'first_click_ms':
            first = row[key]
            row['menu_usable_ms'] = ({**first, 'ms': (posted.value - start) * 1000 + first['ms']}
                                     if first['status'] == 'valid' else first)
        if not posted.value:
            return False
        reset = now()
        dismissed = observe(process, reset, lambda deadline: menu(DISMISS, deadline), once=True)
        row['menu_reset'] = (observe(process, reset, lambda deadline: menu(CLOSED, deadline))
                             if dismissed['status'] == 'valid' else dismissed)
        if row['menu_reset']['status'] != 'valid' or row[key]['status'] != 'valid':
            return False
    return True


def idle_sample(native, process, ready, seconds=IDLE_SECONDS):
    initial = observe(process, now(), ready)
    if initial['status'] != 'valid':
        return {**initial, 'phase': 'before_window'}
    before, after = (ctypes.c_uint64 * 4)(), (ctypes.c_uint64 * 4)()
    started, ended = ctypes.c_double(), ctypes.c_double()
    if not native.vp_usage(process.pid, before, ctypes.byref(started)):
        return observation('failed', reason='start_counters_unavailable')
    try:
        process.wait(timeout=seconds)
        return observation('failed', reason='process_exited_during_idle', exit_code=process.returncode)
    except subprocess.TimeoutExpired:
        pass
    if not native.vp_usage(process.pid, after, ctypes.byref(ended)):
        return observation('failed', reason='end_counters_unavailable')
    elapsed = ended.value - started.value
    cpu, package, interrupt = (after[i] - before[i] for i in range(3))
    if elapsed < seconds or min(cpu, package, interrupt) < 0:
        return observation('failed', reason='invalid_counter_window')
    final = observe(process, now(), ready, once=True)
    if final['status'] != 'valid':
        return {**final, 'phase': 'after_window'}
    return observation('valid', window_seconds=elapsed, cpu_pct_single_core=cpu / elapsed / 1e7,
                       package_idle_wakeups=package, interrupt_wakeups=interrupt, rss_bytes=after[3])


def refuse_running_app(native, stage):
    operation = ctypes.c_int()
    result = native.vp_running_app(MAIN.encode('ascii'), TEST_MAIN.encode('ascii'), b'voiceport-macos',
                                   ctypes.byref(operation))
    if result:
        raise ProcessCheckError(stage, result, operation.value)


def sample(native, session, bundle, binary, cli, out, row, *, idle_seconds=IDLE_SECONDS):
    label = f"launch-{row['iteration']:02}"
    if not native.vp_console(session):
        raise ValueError('authorized Aqua console is no longer current')
    refuse_running_app(native, 'before_spawn')
    with tempfile.TemporaryDirectory(prefix='vp-launch.', dir='/private/tmp') as private, (
            out / f'{label}.stdout').open('xb') as stdout, (out / f'{label}.stderr').open('xb') as stderr:
        sock = Path(private) / 'control.sock'
        inherited = {'HOME': private, 'PATH': os.defpath} if 'side' in row else os.environ
        env = dict(inherited, VOICEPORT_CONTROL_SOCKET=str(sock), TMPDIR=private,
                   VOICEPORT_DIAGNOSTICS_PATH=str(Path(private) / 'diagnostics'),
                   VOICEPORT_SOURCES_PATH=str(Path(private) / 'sources.json'),
                   VOICEPORT_MODELS_PATH=str(Path(private) / 'models'),
                   CODEX_HOME=str(Path(private) / 'absent-codex'))
        process = None
        try:
            with deferred_termination() as pending:
                started = now()
                process = subprocess.Popen([binary], env=env, cwd=private, stdout=stdout,
                                           stderr=stderr, stdin=subprocess.DEVNULL, start_new_session=True)
                row['pid'] = process.pid
            if pending:
                raise KeyboardInterrupt
            def query(deadline, idle=False):
                return status(cli, bundle, sock, process, deadline - now(), idle)

            with ThreadPoolExecutor(max_workers=1) as pool:
                ipc = pool.submit(observe, process, started, query)
                reset = menu_samples(native, process, session, started, row)
                row['ipc_ready_ms'] = ipc.result()
            if reset and row['ipc_ready_ms']['status'] == 'valid':
                def ready(deadline):
                    if not native.vp_console(session):
                        raise ValueError('authorized Aqua console is no longer current')
                    window = native.vp_window(process.pid, deadline)
                    if window == 2:
                        raise FirstRunWindow
                    if window < 0:
                        raise ObservationError('app window observation failed', window)
                    return window == 1 and query(deadline, True)

                row['idle'] = idle_sample(native, process, ready, idle_seconds)
        finally:
            if process is not None:
                settle_app(process, row)


def settle_app(process, row):
    with deferred_termination() as pending:
        row['exit_before_cleanup'] = process.poll()
        row['cleanup_confirmed'] = False
        try:
            row['cleanup_confirmed'] = cleanup_group(process)
        except OSError as error:
            row['cleanup_error'] = str(error)
            try:
                if process.poll() is None:
                    process.kill()
                    process.wait(timeout=2)
            except (OSError, subprocess.SubprocessError) as child_error:
                row['direct_child_cleanup_error'] = str(child_error)
        finally:
            row['exit_code'] = process.returncode
    if pending:
        raise KeyboardInterrupt


def summarize(rows, requested, metrics=None):
    summaries = {}
    for key, field in (metrics or dict.fromkeys(METRICS, 'ms')).items():
        observations = [row[key] for row in rows]
        counts = {state: sum(value['status'] == state for value in observations)
                  for state in ('valid', 'timeout', 'failed', 'unavailable', 'not_measured')}
        counts['not_measured'] += requested - len(rows)
        values = [value[field] for value in observations if value['status'] == 'valid' and field in value]
        summaries[key] = {'counts': counts, **(percentiles(values) if values else {'n': counts['valid']})}
    return summaries


def native_probe(out, report):
    library = out / 'launch_performance.dylib'
    check, _ = run_check(['/usr/bin/clang', '-dynamiclib', '-fobjc-arc', '-O2', '-Wall', '-Werror',
                          *[arg for name in ('Foundation', 'ApplicationServices', 'Security')
                            for arg in ('-framework', name)], ROOT / 'scripts/launch_performance.m', '-o', library],
                         out / 'build.stdout', out / 'build.stderr', cwd=ROOT, timeout=60)
    report['checks'].append({'label': 'build-native-probe', **check})
    if not check['passed']:
        raise ValueError('native probe build failed')
    return load_native_probe(library)


def load_native_probe(library):
    native = ctypes.CDLL(str(library))
    native.vp_running_app.argtypes = (ctypes.c_char_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.POINTER(ctypes.c_int))
    native.vp_console.argtypes = (ctypes.c_uint,)
    native.vp_menu.argtypes = (ctypes.c_int, ctypes.c_uint, ctypes.c_int, ctypes.c_double,
                               ctypes.POINTER(ctypes.c_double), ctypes.c_char_p, ctypes.c_size_t)
    native.vp_window.argtypes = (ctypes.c_int, ctypes.c_double)
    native.vp_usage.argtypes = (ctypes.c_int, ctypes.POINTER(ctypes.c_uint64), ctypes.POINTER(ctypes.c_double))
    return native


def release_bundle(app, version, build, signer, *, preview=False):
    bundle = Path(os.path.abspath(app))
    if bundle.resolve(strict=True) != bundle or bundle.name != APP_NAME + '.app' or any(
            bundle.is_relative_to(path) for path in (Path('/Applications'), Path.home() / 'Applications')):
        raise ValueError('use an unlinked staged VoicePort.app outside the installation directories')
    signature = 'preview' if preview else 'distribution'
    identity = {'certificate': signer} if preview else {'team_id': signer}
    validate_identity_options(version, build, signature, identity.get('certificate'), identity.get('team_id'))
    verify_app(bundle, version=version, build=build, signature=signature, **identity)
    return bundle


def bundle_identity(bundle):
    contents = bundle / 'Contents'
    return {path.name: file_identity(path) for path in (
        contents / 'Info.plist', contents / 'MacOS' / MAIN, contents / 'MacOS' / CLI,
        contents / '_CodeSignature/CodeResources')}


def defaults(*args, **kwargs):
    return subprocess.check_output(['/usr/bin/defaults', *args], timeout=5, **kwargs)


def app_preferences():
    preferences = plistlib.loads(defaults('export', APP_ID, '-'))
    if not isinstance(preferences, dict):
        raise ValueError('unexpected guest preference export')
    return preferences


def clean_owned_preferences(row):
    errors = {}
    with deferred_termination() as pending:
        try:
            has_preferences = bool(app_preferences())
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            errors['before_delete'] = str(error)
            has_preferences = True  # A successful import already established ownership.
        if has_preferences:
            try:
                defaults('delete', APP_ID)
            except (OSError, subprocess.SubprocessError) as error:
                errors['delete'] = str(error)
        try:
            row['profile_cleanup_confirmed'] = not app_preferences()
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            errors['readback'] = str(error)
        if errors:
            row['profile_cleanup_errors'] = errors
    if pending:
        raise KeyboardInterrupt


def paired_sample(native, session, bundle, out, row, idle_seconds):
    if not native.vp_console(session):
        raise ValueError('authorized Aqua console is no longer current')
    refuse_running_app(native, 'before_profile')
    if app_preferences():
        raise ValueError('VoicePort preferences already exist; use a fresh disposable guest account')
    row['profile_cleanup_confirmed'] = False
    owned = False
    try:
        with deferred_termination() as pending:
            defaults('import', APP_ID, '-', input=plistlib.dumps(PAIR_PROFILE))
            owned = True
        if pending:
            raise KeyboardInterrupt
        if app_preferences() != PAIR_PROFILE:
            raise ValueError('guest preferences did not match the paired launch profile')
        binary, cli = (bundle / 'Contents/MacOS' / name for name in (MAIN, CLI))
        sample(native, session, bundle, binary, cli, out, row, idle_seconds=idle_seconds)
    finally:
        if owned and ('pid' not in row or row.get('cleanup_confirmed')):
            clean_owned_preferences(row)


def guest_account_state(native):
    return {'recording_cache_empty': bool(native.vp_recording_cache_empty()),
            'preferences_empty': not app_preferences()}


def run_pair(native, session, args, out, report):
    version, build, signer = args.release
    inputs = zip(('base', 'candidate'), (args.app, args.candidate_app),
                 ((version, build), args.candidate_release), args.pair_commits)
    bundles = {}
    for side, path, release, commit in inputs:
        bundles[side] = bundle = release_bundle(path, *release, signer, preview=args.preview)
        report['builds'][side] = dict(version=release[0], build=release[1], commit=commit,
                                      bundle=bundle_identity(bundle), verified_before=True, verified_after=False)
    if bundles['base'].samefile(bundles['candidate']):
        raise ValueError('stage two separate VoicePort.app bundles, including for an A/A control')
    base, candidate = (report['builds'][side]['bundle'] for side in ('base', 'candidate'))
    report['control'] = 'A/A' if base == candidate else 'A/B'
    for round_number in range(1, args.runs + 1):
        for side, bundle in bundles.items():
            row = {key: observation('not_measured') for key in (*METRICS, 'menu_usable_ms')}
            identity = report['builds'][side]
            row.update(iteration=len(report['rows']) + 1, round=round_number, side=side,
                       cohort='first' if round_number == 1 else 'warm',
                       **{key: identity[key] for key in ('version', 'build', 'commit')})
            report['rows'].append(row)
            write_report(out / 'report.json', report)
            paired_sample(native, session, bundle, out, row, report['idle_seconds'])
            if not row['cleanup_confirmed'] or not row['profile_cleanup_confirmed']:
                raise ValueError('owned process or disposable preferences cleanup unconfirmed')
            if 'profile_cleanup_errors' in row:
                raise ValueError('disposable preferences cleanup reported errors')
            row['recording_cache_empty'] = bool(native.vp_recording_cache_empty())
            if not row['recording_cache_empty']:
                raise ValueError('native guest recording cache changed during measurement')
    for side, bundle in bundles.items():
        identity = report['builds'][side]
        if bundle_identity(bundle) != identity['bundle']:
            raise ValueError(f'{side} bundle inputs changed during measurement')
        try:
            release_bundle(bundle, identity['version'], identity['build'], signer, preview=args.preview)
        except (OSError, ValueError, AssertionError, subprocess.SubprocessError) as error:
            raise ValueError(f'{side} bundle failed post-measurement verification: {error}') from error
        identity['verified_after'] = True


def process_failed(row):
    return (row.get('exit_before_cleanup') is not None or not row.get('cleanup_confirmed')
            or row.get('exit_code') not in (-signal.SIGTERM, -signal.SIGKILL)
            or ('menu_reset' in row and row['menu_reset']['status'] != 'valid'))


def finish_pair(report):
    rows = report['rows']
    comparable = 'error' not in report and len(rows) == 2 * report['runs'] and all(
        not process_failed(row) and row.get('profile_cleanup_confirmed') for row in rows)
    complete = comparable
    comparison = report['comparison'] = {}
    for cohort, requested in (('first', 1), ('warm', report['runs'] - 1)):
        if not requested:
            continue
        comparison[cohort] = {}
        sides = {side: summarize([row for row in rows if row['side'] == side and row['cohort'] == cohort],
                                 requested, PAIRED_METRICS) for side in ('base', 'candidate')}
        for key in PAIRED_METRICS:
            metric = comparison[cohort]['idle_rss_bytes' if key == 'idle' else key] = {
                side: metrics[key] for side, metrics in sides.items()}
            base, candidate = metric['base'], metric['candidate']
            paired = comparable and base['n'] == candidate['n'] == requested
            metric['delta'] = ({p: candidate[p] - base[p] for p in ('p50', 'p95')} if paired else None)
            complete = complete and paired
    report.update(status='completed' if complete else 'failed', exit_code=int(not complete))


def finish_report(report):
    failed = 'error' in report or any(
        process_failed(row) or any(row[key]['status'] in ('failed', 'timeout') for key in METRICS)
        for row in report['rows'])
    report.update(status='failed' if failed else 'completed', exit_code=int(failed),
                  measurements=summarize(report['rows'], report['runs']))


def run_single(native, session, args, out, report):
    bundle = release_bundle(args.app, *args.release)
    report['release'] = dict(zip(('version', 'build', 'team_id'), args.release))
    binary, cli = (bundle / 'Contents/MacOS' / name for name in (MAIN, CLI))
    report['bundle'] = bundle_identity(bundle)
    for iteration in range(1, args.runs + 1):
        row = {key: observation('not_measured') for key in METRICS}
        row['iteration'] = iteration
        report['rows'].append(row)
        write_report(out / 'report.json', report)
        sample(native, session, bundle, binary, cli, out, row)
        if not row['cleanup_confirmed']:
            raise ValueError('owned app process group cleanup unconfirmed')
    if bundle_identity(bundle) != report['bundle']:
        raise ValueError('release bundle inputs changed during measurement')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--authorized-isolated-vm', nargs=2, required=True, metavar=('BOOT_UUID', 'AQUA_SESSION_ID'))
    parser.add_argument('--app', type=Path, required=True, help='prebuilt staged VoicePort.app release bundle')
    parser.add_argument('--release', nargs=3, required=True, metavar=('VERSION', 'BUILD', 'SIGNER'),
                        help='base version, build and Developer ID team (certificate SHA-1 with --preview)')
    parser.add_argument('--candidate-app', type=Path, help='enable pairing with a second staged VoicePort.app')
    parser.add_argument('--candidate-release', nargs=2, metavar=('VERSION', 'BUILD'), help='same signer as base')
    parser.add_argument('--pair-commits', nargs=2, metavar=('BASE_SHA', 'CANDIDATE_SHA'))
    parser.add_argument('--preview', action='store_true', help='measure two verified preview bundles')
    parser.add_argument('--evidence-dir', type=Path, required=True)
    parser.add_argument('--runs', type=int, default=30, choices=range(1, 31), metavar='1..30')
    parser.add_argument('--idle-seconds', type=int, default=IDLE_SECONDS, choices=range(1, IDLE_SECONDS + 1),
                        metavar='1..60', help='shorter paired windows for smoke only')
    args = parser.parse_args()
    paired = args.candidate_app is not None
    if paired:
        if not args.candidate_release or not args.pair_commits or not all(
                re.fullmatch(r'[0-9a-f]{40}', commit) for commit in args.pair_commits):
            parser.error('pairing requires --candidate-release and two full lowercase SHAs in --pair-commits')
    elif args.candidate_release or args.pair_commits or args.preview or args.idle_seconds != IDLE_SECONDS:
        parser.error('paired options require --candidate-app')
    boot, session = args.authorized_isolated_vm
    out = args.evidence_dir.resolve()
    report = dict(schema_version=1, mode='launch_pair' if paired else 'launch', status='running',
                  checks=[], runs=args.runs, idle_seconds=args.idle_seconds, rows=[],
                  machine={'platform': platform.platform(), 'machine': platform.machine(),
                           'logical_cpus': os.cpu_count()})
    if paired:
        report.update(builds={}, profile=PAIR_PROFILE, signature='preview' if args.preview else 'distribution',
                      signer=args.release[2], smoke=args.idle_seconds < IDLE_SECONDS)
    try:
        with termination_signals(), full_suite_lock(ROOT):
            out.mkdir(mode=0o700)
            write_report(out / 'report.json', report)
            try:
                def sysctl(name):
                    return subprocess.check_output(['/usr/sbin/sysctl', '-n', name], text=True, timeout=3).strip()

                if sys.platform != 'darwin' or sysctl('kern.hv_vmm_present') != '1':
                    raise ValueError('macOS virtual guest required before any app launch')
                if not (boot and boot == sysctl('kern.bootsessionuuid') and session.isascii() and session.isdecimal()
                        and 0 < int(session) < 2**32 - 1):
                    raise ValueError('invalid guest boot or Aqua session authorization')
                session = int(session)
                native = native_probe(out, report)
                if not native.vp_console(session):
                    raise ValueError('current Aqua console does not match the authorized session')
                if paired:
                    report['guest'] = dict(boot_uuid=boot, aqua_session_id=session)
                    account = report['guest_account'] = {'before': guest_account_state(native)}
                    if not all(account['before'].values()):
                        raise ValueError('native guest recording cache and VoicePort preferences must be empty')
                    try:
                        run_pair(native, session, args, out, report)
                    finally:
                        try:
                            account['after'] = guest_account_state(native)
                        except (OSError, ValueError, subprocess.SubprocessError) as error:
                            account['after_error'] = str(error)
                    if 'after_error' in account or not all(account['after'].values()):
                        raise ValueError('native guest recording cache or preferences failed final verification')
                else:
                    run_single(native, session, args, out, report)
            except (OSError, ValueError, AssertionError, KeyError, TypeError,
                    subprocess.SubprocessError, KeyboardInterrupt) as error:
                report['error'] = str(error)
                if isinstance(error, ProcessCheckError):
                    report['process_check'] = error.receipt
            finally:
                (finish_pair if paired else finish_report)(report)
                write_report(out / 'report.json', report)
    except (OSError, ValueError, KeyboardInterrupt) as error:
        print(str(error), file=sys.stderr)
        return 1
    print(out / 'report.json')
    return report['exit_code']


if __name__ == '__main__':
    sys.exit(main())
