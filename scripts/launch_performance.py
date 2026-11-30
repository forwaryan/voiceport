#!/usr/bin/env python3
"""Measure a staged macOS release bundle in a reserved, disposable Aqua VM."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import ctypes
import json
import os
from pathlib import Path
import platform
import signal
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from check_bundle import APP_NAME, CLI, MAIN, TEST_MAIN
from macos_artifacts import validate_identity_options, verify_app
from performance_baseline import file_identity, percentiles
from verification_run import (cleanup_group, deferred_termination, full_suite_lock,
                              run_check, termination_signals, write_report)

ROOT = Path(__file__).resolve().parents[1]
DEADLINE = 5
IDLE_SECONDS = 60
METRICS = ('ipc_ready_ms', 'menu_ready_ms', 'first_click_ms', 'warm_click_ms', 'idle')
BUTTON, CLOSED, OPEN, DISMISS, CLICK = range(5)  # Matches the native operation enum.


class FirstRunWindow(ValueError):
    pass


class ObservationError(ValueError):
    def __init__(self, reason, code, *, retry=False):
        super().__init__(reason)
        self.code = code
        self.retry = retry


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
    if not native.vp_can_observe():
        row.update(dict.fromkeys(('menu_ready_ms', *clicks), observation(
            'unavailable', reason='accessibility_observation_unavailable')))
        return True
    def menu(action, deadline, posted=None):
        result = native.vp_menu(process.pid, session, action, deadline, posted)
        if result < 0:
            raise ObservationError('AX observation failed', result)
        return result == 1

    row['menu_ready_ms'] = observe(process, start, lambda deadline: menu(BUTTON, deadline))
    if not native.vp_can_click():
        row.update(dict.fromkeys(clicks, observation('unavailable', reason='event_posting_unavailable')))
        return True
    if row['menu_ready_ms']['status'] != 'valid':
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
            if not posted.value:
                return False
        reset = now()
        dismissed = observe(process, reset, lambda deadline: menu(DISMISS, deadline), once=True)
        row['menu_reset'] = (observe(process, reset, lambda deadline: menu(CLOSED, deadline))
                             if dismissed['status'] == 'valid' else dismissed)
        if row['menu_reset']['status'] != 'valid' or row[key]['status'] != 'valid':
            return False
    return True


def idle_sample(native, process, ready):
    initial = observe(process, now(), ready)
    if initial['status'] != 'valid':
        return {**initial, 'phase': 'before_window'}
    before, after = (ctypes.c_uint64 * 4)(), (ctypes.c_uint64 * 4)()
    started, ended = ctypes.c_double(), ctypes.c_double()
    if not native.vp_usage(process.pid, before, ctypes.byref(started)):
        return observation('failed', reason='start_counters_unavailable')
    try:
        process.wait(timeout=IDLE_SECONDS)
        return observation('failed', reason='process_exited_during_idle', exit_code=process.returncode)
    except subprocess.TimeoutExpired:
        pass
    if not native.vp_usage(process.pid, after, ctypes.byref(ended)):
        return observation('failed', reason='end_counters_unavailable')
    elapsed = ended.value - started.value
    cpu, package, interrupt = (after[i] - before[i] for i in range(3))
    if elapsed < IDLE_SECONDS or min(cpu, package, interrupt) < 0:
        return observation('failed', reason='invalid_counter_window')
    final = observe(process, now(), ready, once=True)
    if final['status'] != 'valid':
        return {**final, 'phase': 'after_window'}
    return observation('valid', window_seconds=elapsed, cpu_pct_single_core=cpu / elapsed / 1e7,
                       package_idle_wakeups=package, interrupt_wakeups=interrupt, rss_bytes=after[3])


def refuse_running_app():
    commands = subprocess.check_output(['/bin/ps', '-axww', '-o', 'comm='], text=True, timeout=3)
    if any(Path(command.strip()).name in (MAIN, TEST_MAIN, 'voiceport-macos')
           for command in commands.splitlines()):
        raise ValueError('another VoicePort process is running in the guest')


def sample(native, session, bundle, binary, cli, out, row):
    label = f"launch-{row['iteration']:02}"
    if not native.vp_console(session):
        raise ValueError('authorized Aqua console is no longer current')
    refuse_running_app()
    with tempfile.TemporaryDirectory(prefix='vp-launch.', dir='/private/tmp') as private, (
            out / f'{label}.stdout').open('xb') as stdout, (out / f'{label}.stderr').open('xb') as stderr:
        sock = Path(private) / 'control.sock'
        env = dict(os.environ, VOICEPORT_CONTROL_SOCKET=str(sock), TMPDIR=private,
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

                row['idle'] = idle_sample(native, process, ready)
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


def summarize(rows, requested):
    summaries = {}
    for key in METRICS:
        observations = [row[key] for row in rows]
        counts = {state: sum(value['status'] == state for value in observations)
                  for state in ('valid', 'timeout', 'failed', 'unavailable', 'not_measured')}
        counts['not_measured'] += requested - len(rows)
        values = [value['ms'] for value in observations if 'ms' in value]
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
    native = ctypes.CDLL(str(library))
    native.vp_console.argtypes = (ctypes.c_uint,)
    native.vp_menu.argtypes = (ctypes.c_int, ctypes.c_uint, ctypes.c_int, ctypes.c_double,
                               ctypes.POINTER(ctypes.c_double))
    native.vp_window.argtypes = (ctypes.c_int, ctypes.c_double)
    native.vp_usage.argtypes = (ctypes.c_int, ctypes.POINTER(ctypes.c_uint64), ctypes.POINTER(ctypes.c_double))
    return native


def release_bundle(app, version, build, team_id):
    bundle = Path(os.path.abspath(app))
    if bundle.resolve(strict=True) != bundle or bundle.name != APP_NAME + '.app' or any(
            bundle.is_relative_to(path) for path in (Path('/Applications'), Path.home() / 'Applications')):
        raise ValueError('use an unlinked staged VoicePort.app outside the installation directories')
    validate_identity_options(version, build, 'distribution', None, team_id)
    verify_app(bundle, version=version, build=build, signature='distribution', team_id=team_id)
    return bundle


def finish_report(report):
    failed = 'error' in report or any(
        row['exit_before_cleanup'] is not None or not row['cleanup_confirmed']
        or row['exit_code'] not in (-signal.SIGTERM, -signal.SIGKILL)
        or ('menu_reset' in row and row['menu_reset']['status'] != 'valid')
        or any(row[key]['status'] in ('failed', 'timeout') for key in METRICS)
        for row in report['rows'])
    report.update(status='failed' if failed else 'completed', exit_code=int(failed),
                  measurements=summarize(report['rows'], report['runs']))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--authorized-isolated-vm', nargs=2, required=True, metavar=('BOOT_UUID', 'AQUA_SESSION_ID'))
    parser.add_argument('--app', type=Path, required=True, help='prebuilt staged VoicePort.app release bundle')
    parser.add_argument('--release', nargs=3, required=True, metavar=('VERSION', 'BUILD', 'TEAM_ID'))
    parser.add_argument('--evidence-dir', type=Path, required=True)
    parser.add_argument('--runs', type=int, default=30, choices=range(1, 31), metavar='1..30')
    args = parser.parse_args()
    boot, session = args.authorized_isolated_vm
    out = args.evidence_dir.resolve()
    report = dict(schema_version=1, mode='launch', status='running', checks=[], runs=args.runs,
                  idle_seconds=IDLE_SECONDS, rows=[], machine={'platform': platform.platform(),
                  'machine': platform.machine(), 'logical_cpus': os.cpu_count()})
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
                bundle = release_bundle(args.app, *args.release)
                report['release'] = dict(zip(('version', 'build', 'team_id'), args.release))
                binary, cli = (bundle / 'Contents/MacOS' / name for name in (MAIN, CLI))
                inputs = (bundle / 'Contents/Info.plist', binary, cli,
                          bundle / 'Contents/_CodeSignature/CodeResources')
                report['bundle'] = {path.name: file_identity(path) for path in inputs}
                for iteration in range(1, args.runs + 1):
                    row = {key: observation('not_measured') for key in METRICS}
                    row['iteration'] = iteration
                    report['rows'].append(row)
                    write_report(out / 'report.json', report)
                    sample(native, session, bundle, binary, cli, out, row)
                    if not row['cleanup_confirmed']:
                        raise ValueError('owned app process group cleanup unconfirmed')
                if any(file_identity(path) != report['bundle'][path.name] for path in inputs):
                    raise ValueError('release bundle inputs changed during measurement')
            except (OSError, ValueError, AssertionError, KeyError, TypeError,
                    subprocess.SubprocessError, KeyboardInterrupt) as error:
                report['error'] = str(error)
            finally:
                finish_report(report)
                write_report(out / 'report.json', report)
    except (OSError, ValueError, KeyboardInterrupt) as error:
        print(str(error), file=sys.stderr)
        return 1
    print(out / 'report.json')
    return report['exit_code']


if __name__ == '__main__':
    sys.exit(main())
