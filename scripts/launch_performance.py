#!/usr/bin/env python3
"""Measure a staged macOS release bundle in a reserved, disposable Aqua VM."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import ctypes
import json
import os
from pathlib import Path
import platform
import plistlib
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from performance_baseline import file_identity, percentiles
from verification_run import (cleanup_group, deferred_termination, full_suite_lock,
                              run_check, termination_signals, write_report)

ROOT = Path(__file__).resolve().parents[1]
DEADLINE = 5
IDLE_SECONDS = 60
METRICS = ('ipc_ready_ms', 'menu_ready_ms', 'first_click_ms', 'warm_click_ms', 'idle')


def now():
    return time.clock_gettime(time.CLOCK_MONOTONIC)


def observation(status, **data):
    return {'status': status, **data}


def observe(process, start, condition):
    end = start + DEADLINE
    try:
        while now() < end and process.poll() is None:
            ready = condition(end - now())
            observed = now()
            if process.poll() is not None:
                break
            if ready and observed <= end:
                return observation('valid', ms=(observed - start) * 1000)
            time.sleep(0.01)
    except (OSError, ValueError, KeyError, TypeError) as error:
        return observation('failed', reason=str(error))
    if process.poll() is None:
        return observation('timeout')
    return observation('failed', exit_code=process.returncode)


def status(cli, bundle, sock, process, remaining, require_idle=False):
    try:
        result = subprocess.run([cli, '--socket', sock, '--json', 'status', '--expect-bundle',
                                 bundle, '--expect-pid', str(process.pid)], capture_output=True,
                                timeout=max(0.001, min(remaining, 0.5)), check=False)
    except subprocess.TimeoutExpired:
        return False
    reply = json.loads(result.stdout)
    if reply['schema_version'] == 1 and reply['status'] == 'error' and reply['error']['code'] in (
            'app_not_running', 'busy'):
        return False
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
    pid = process.pid
    row['menu_ready_ms'] = observe(process, start, lambda _: native.vp_button(pid, session, 0))
    if not native.vp_can_click():
        row.update(dict.fromkeys(clicks, observation('unavailable', reason='event_posting_unavailable')))
        return True
    if row['menu_ready_ms']['status'] != 'valid':
        return True
    for key in clicks:
        clicked = native.vp_button(pid, session, 1) if process.poll() is None else 0
        if not clicked:
            row[key] = observation('unavailable', reason='status_item_no_longer_targetable')
            break
        row[key] = observe(process, clicked, lambda _: native.vp_menu(pid, session, 0))
        if row[key]['status'] != 'valid' or not native.vp_menu(pid, session, 2) or observe(
                process, now(), lambda _: native.vp_menu(pid, session, 1))['status'] != 'valid':
            row['menu_reset'] = 'unconfirmed'
            return False
    return True


def idle_sample(native, process, ready):
    if observe(process, now(), ready)['status'] != 'valid':
        return observation('failed', reason='idle_state_unconfirmed_before_window')
    before, after = (ctypes.c_uint64 * 4)(), (ctypes.c_uint64 * 4)()
    if not native.vp_usage(process.pid, before):
        return observation('failed', reason='start_counters_unavailable')
    started = now()
    try:
        process.wait(timeout=IDLE_SECONDS)
        return observation('failed', reason='process_exited_during_idle', exit_code=process.returncode)
    except subprocess.TimeoutExpired:
        pass
    if not native.vp_usage(process.pid, after):
        return observation('failed', reason='end_counters_unavailable')
    elapsed = now() - started
    cpu, package, interrupt = (after[i] - before[i] for i in range(3))
    if elapsed < IDLE_SECONDS or min(cpu, package, interrupt) < 0:
        return observation('failed', reason='invalid_counter_window')
    if observe(process, now(), ready)['status'] != 'valid':
        return observation('failed', reason='idle_state_unconfirmed_after_window')
    return observation('valid', window_seconds=elapsed, cpu_pct_single_core=cpu / elapsed / 1e7,
                       package_idle_wakeups=package, interrupt_wakeups=interrupt, rss_bytes=after[3])


def sample(native, session, bundle, binary, cli, out, row):
    label = f"launch-{row['iteration']:02}"
    if not native.vp_console(session):
        raise ValueError('authorized Aqua console is no longer current')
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
            query = lambda remaining, idle=False: status(cli, bundle, sock, process, remaining, idle)
            with ThreadPoolExecutor(max_workers=1) as pool:
                ipc = pool.submit(observe, process, started, query)
                reset = menu_samples(native, process, session, started, row)
                row['ipc_ready_ms'] = ipc.result()
            if reset and row['ipc_ready_ms']['status'] == 'valid':
                row['idle'] = idle_sample(native, process, lambda remaining: (
                    native.vp_console(session) and native.vp_quiet(process.pid) and query(remaining, True)))
        finally:
            if process is not None:
                with deferred_termination() as pending:
                    row['cleanup_confirmed'] = cleanup_group(process)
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
    native.vp_button.argtypes = native.vp_menu.argtypes = (ctypes.c_int, ctypes.c_uint, ctypes.c_int)
    native.vp_button.restype = ctypes.c_double
    native.vp_usage.argtypes = (ctypes.c_int, ctypes.POINTER(ctypes.c_uint64))
    return native


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--authorized-isolated-vm', nargs=2, required=True, metavar=('BOOT_UUID', 'AQUA_SESSION_ID'))
    parser.add_argument('--app', type=Path, required=True, help='prebuilt staged VoicePort.app release bundle')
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
                bundle = args.app.resolve(strict=True)
                info = bundle / 'Contents/Info.plist'
                binary, cli = (bundle / 'Contents/MacOS' / name for name in ('voiceport-app', 'voiceport'))
                if bundle.name != 'VoicePort.app' or any(bundle.is_relative_to(path) for path in (
                        Path('/Applications'), Path.home() / 'Applications')):
                    raise ValueError('use a staged VoicePort.app outside the installation directories')
                metadata = plistlib.loads(info.read_bytes())
                if (metadata.get('CFBundleIdentifier') != 'io.github.forwaryan.voiceport'
                        or metadata.get('CFBundleExecutable') != binary.name or any(
                            path.resolve() != path or not path.is_file() or not os.access(path, os.X_OK)
                            for path in (binary, cli))):
                    raise ValueError('expected the release bundle identity and regular app/CLI executables')
                inputs = (info, binary, cli)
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
                report['status'] = 'completed'
            except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError, KeyboardInterrupt) as error:
                report.update(status='failed', error=str(error))
            finally:
                report['measurements'] = summarize(report['rows'], args.runs)
                write_report(out / 'report.json', report)
    except (OSError, ValueError, KeyboardInterrupt) as error:
        print(str(error), file=sys.stderr)
        return 1
    print(out / 'report.json')
    return int(report['status'] != 'completed' or any(
        row.get('menu_reset') or any(row[key]['status'] in ('failed', 'timeout') for key in METRICS)
        for row in report['rows']))


if __name__ == '__main__':
    sys.exit(main())
