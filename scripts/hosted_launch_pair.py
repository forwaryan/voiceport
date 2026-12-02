#!/usr/bin/env python3
"""One-time hosted Aqua preflight and paired launch receipt for Item 211."""
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import launch_performance as launch

CANDIDATE = 'a6e5967c1edd60be11240ab6d471767ff73e7ca6'
REF = 'refs/heads/ci/item211-launch-pair-a6e5967c1edd'
CERT = '1a1a00fbf1e9bebf01d4da85f0561f4bc18e2eaa'
BUILDS = (
    ('0.3.21', '27', 'ac12dc34a5e267fc07981f16ccbcf1344a3d7ad1',
     '66abb5bc324df2f0d9a1a188f0ea5dec1a5df62dd0ac64e1d89826c02462ec5c'),
    ('0.3.22', '28', '18bebd9d03951d9bb7641f81fcb972b7f87d1954',
     '58883e2a65f680df4989d705c6067d601bea312441f62a6a1164f391f340adb1'),
)
TEMP = Path(os.environ['RUNNER_TEMP']).resolve()
WORK = TEMP / 'voiceport-launch-pair'
RECEIPT = TEMP / 'voiceport-launch-pair-receipt' / 'receipt.json'
SOURCES = {
    '.github/workflows/item211-launch-pair-once.yml',
    'scripts/hosted_launch_pair.py',
    'scripts/hosted_launch_pair_menu.m',
}
OFFLINE = '(version 1) (allow default) (deny network* (remote ip))'


class Unavailable(ValueError):
    pass


def capture(*command):
    return subprocess.check_output(command, text=True, stdin=subprocess.DEVNULL, stderr=subprocess.PIPE,
                                   timeout=8).strip()


def aqua_context():
    if capture('/usr/sbin/sysctl', '-n', 'kern.hv_vmm_present') != '1':
        raise Unavailable('macos_guest_required')
    boot = capture('/usr/sbin/sysctl', '-n', 'kern.bootsessionuuid')
    context = capture('/bin/launchctl', 'print', f'gui/{os.geteuid()}')
    match = re.search(r'(?ms)^\s*security context\s*=\s*\{([^{}]*)\}', context)
    if not match:
        raise Unavailable('aqua_session_not_found')
    asid = re.search(r'(?m)^\s*asid\s*=\s*(0x[0-9a-fA-F]+|[0-9]+)\s*$', match[1])
    if not asid:
        raise Unavailable('aqua_session_id_not_found')
    return boot, int(asid[1], 16 if asid[1].startswith('0x') else 10)


def verify_runner():
    identity = {'GITHUB_REPOSITORY': 'forwaryan/voiceport', 'GITHUB_REF': REF, 'GITHUB_EVENT_NAME': 'push',
                'RUNNER_ENVIRONMENT': 'github-hosted', 'RUNNER_OS': 'macOS', 'RUNNER_ARCH': 'ARM64'}
    if any(os.environ.get(key) != value for key, value in identity.items()) or platform.machine() != 'arm64':
        raise Unavailable('unexpected_runner_or_ref')
    if capture('git', 'rev-parse', 'HEAD') != os.environ.get('GITHUB_SHA') or capture(
            'git', 'rev-parse', 'HEAD^') != CANDIDATE:
        raise Unavailable('unexpected_candidate_parent')
    changed = capture('git', 'diff', '--name-status', '--no-renames', CANDIDATE, 'HEAD').splitlines()
    if set(changed) != {f'A\t{name}' for name in SOURCES} or capture('git', 'status', '--porcelain'):
        raise Unavailable('unexpected_workflow_source_diff')


def public_observation(value):
    """Retain probe state and numerical observations, omitting free-form error text."""
    fields = ('status', 'ms', 'rss_bytes', 'window_seconds', 'cpu_pct_single_core', 'package_idle_wakeups',
              'interrupt_wakeups', 'phase', 'posted', 'error_code', 'prior_error_code', 'exit_code')
    published = {key: value[key] for key in fields if key in value}
    if value.get('reason') in {'accessibility_observation_unavailable', 'event_posting_unavailable',
                               'closed_owned_status_item_unconfirmed', 'first_run_window',
                               'condition_not_satisfied', 'process_exited_during_idle',
                               'start_counters_unavailable', 'end_counters_unavailable', 'invalid_counter_window'}:
        published['reason'] = value['reason']
    return published


def preflight(receipt):
    boot, session = aqua_context()
    with launch.termination_signals(), launch.full_suite_lock(launch.ROOT):
        native = launch.native_probe(WORK, {'checks': []})
        capabilities = receipt['preflight'] = {
            'aqua_console': bool(native.vp_console(session)),
            'accessibility_observation': bool(native.vp_can_observe()),
            'event_posting': bool(native.vp_can_click()),
        }
        if not capabilities['aqua_console']:
            raise Unavailable('aqua_console_unavailable')
        if not capabilities['accessibility_observation'] or not capabilities['event_posting']:
            raise Unavailable('runner_event_permissions_unavailable')
        capabilities['guest_account'] = launch.guest_account_state(native)
        if not all(capabilities['guest_account'].values()):
            raise Unavailable('guest_voiceport_account_not_empty')
        launch.refuse_running_app()
        app = WORK / 'MenuProbe.app' / 'Contents'
        binary = app / 'MacOS' / 'MenuProbe'
        binary.parent.mkdir(parents=True)
        (app / 'Info.plist').write_bytes(plistlib.dumps(dict(CFBundleExecutable='MenuProbe',
            CFBundleIdentifier='org.voiceport.synthetic.launchpair', CFBundleName='MenuProbe',
            CFBundlePackageType='APPL', LSUIElement=True)))
        capture('/usr/bin/clang', '-fobjc-arc', '-framework', 'AppKit',
                str(launch.ROOT / 'scripts/hosted_launch_pair_menu.m'), '-o', str(binary))
        row = {key: launch.observation('not_measured')
               for key in ('menu_usable_ms', 'menu_ready_ms', 'first_click_ms', 'warm_click_ms')}
        log = WORK / 'menu-event.stdout'
        process = None
        with log.open('xb') as output:
            try:
                with launch.deferred_termination() as pending:
                    start = launch.now()
                    process = subprocess.Popen([binary], stdin=subprocess.DEVNULL, stdout=output,
                                               stderr=subprocess.DEVNULL, start_new_session=True)
                if pending:
                    raise KeyboardInterrupt
                reset = launch.menu_samples(native, process, session, start, row)
            finally:
                if process is not None:
                    launch.settle_app(process, row)
        capabilities['observations'] = {key: public_observation(row[key]) for key in row
                                        if isinstance(row[key], dict)}
        capabilities['event_deliveries'] = log.read_bytes().splitlines().count(b'right_mouse_up')
        capabilities['cleanup_confirmed'] = row.get('cleanup_confirmed', False)
        capabilities['exit_before_cleanup'] = row.get('exit_before_cleanup')
        capabilities['exit_code'] = row.get('exit_code')
        if not reset or launch.process_failed(row) or capabilities['event_deliveries'] != 2:
            raise Unavailable('synthetic_menu_delivery_unconfirmed')
        launch.write_report(WORK / 'aqua.json', [boot, session])


def measure(receipt):
    if receipt.get('status') != 'preflight_passed':
        raise Unavailable('synthetic_menu_delivery_unconfirmed')
    boot, session = aqua_context()
    if [boot, session] != json.loads((WORK / 'aqua.json').read_bytes()):
        raise Unavailable('aqua_session_changed')
    apps = []
    for version, build, commit, expected_digest in BUILDS:
        directory = WORK / version
        archive = directory / f'VoicePort-v{version}-macos-arm64.zip'
        if launch.file_identity(archive)['sha256'] != expected_digest:
            raise Unavailable('release_archive_digest_mismatch')
        destination = directory / 'unpacked'
        destination.mkdir(mode=0o700)
        capture('/usr/bin/ditto', '-x', '-k', str(archive), str(destination))
        apps.append(destination / 'VoicePort.app')
    first, second = BUILDS
    out = WORK / 'raw'
    offline_python = ['/usr/bin/sandbox-exec', '-p', OFFLINE, sys.executable, '-I', '-B']
    network_check = ('import errno,socket; a,b=socket.socketpair(); a.sendall(b"x"); '
                     'assert b.recv(1)==b"x"; ip=socket.socket(); '
                     'assert ip.connect_ex(("127.0.0.1",1)) in (errno.EACCES,errno.EPERM)')
    capture(*offline_python, '-c', network_check)
    receipt['sandbox_unix_ipc_allowed_and_ip_socket_denied'] = True
    result = subprocess.run([*offline_python, str(launch.ROOT / 'scripts/launch_performance.py'),
                             '--authorized-isolated-vm', boot, str(session), '--app', apps[0],
                             '--release', first[0], first[1], CERT, '--candidate-app', apps[1],
                             '--candidate-release', second[0], second[1], '--pair-commits', first[2], second[2],
                             '--preview', '--runs', '2', '--evidence-dir', out], check=False,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=360)
    receipt['measurement_exit_code'] = result.returncode
    report_path = out / 'report.json'
    if report_path.is_file():
        report = json.loads(report_path.read_bytes())
        receipt['raw_report_identity'] = launch.file_identity(report_path)
        receipt['measurement'] = {key: report[key] for key in
                                  ('status', 'mode', 'exit_code', 'builds', 'profile', 'control', 'machine',
                                   'runs', 'idle_seconds', 'smoke', 'comparison') if key in report}
        receipt['measurement']['guest_account'] = {
            stage: report['guest_account'][stage] for stage in ('before', 'after')
            if stage in report.get('guest_account', {})}
        receipt['measurement']['raw_logs'] = {file.name: launch.file_identity(file) for file in out.glob('launch-*')}
        metrics = (*launch.METRICS, 'menu_usable_ms', 'menu_reset')
        properties = ('round', 'iteration', 'side', 'cohort', 'commit', 'version', 'build', 'pid',
                      'cleanup_confirmed', 'profile_cleanup_confirmed', 'recording_cache_empty',
                      'exit_before_cleanup', 'exit_code')
        receipt['measurement']['rows'] = [
            {**{key: row[key] for key in properties if key in row},
             **{key: public_observation(row[key]) for key in metrics if key in row}}
            for row in report['rows']]
    if result.returncode or not report_path.is_file() or receipt['measurement']['status'] != 'completed':
        raise Unavailable('benchmark_incomplete')


def main():
    os.umask(0o077)
    mode = sys.argv[1]
    receipt = {'schema_version': 1, 'candidate': CANDIDATE, 'run': os.environ.get('GITHUB_RUN_ID'),
               'checkout': os.environ.get('GITHUB_SHA')}
    try:
        if mode == 'preflight':
            RECEIPT.parent.mkdir(mode=0o700)
        verify_runner()
        if mode == 'preflight':
            WORK.mkdir(mode=0o700)
            preflight(receipt)
        else:
            receipt = json.loads(RECEIPT.read_bytes())
            measure(receipt)
        receipt['status'] = 'preflight_passed' if mode == 'preflight' else 'completed'
        receipt['exit_code'] = 0
    except (OSError, ValueError, subprocess.SubprocessError, KeyboardInterrupt) as error:
        receipt.update(status='not_measured' if mode == 'preflight' else 'incomplete', exit_code=1,
                       reason=str(error) if isinstance(error, Unavailable) else type(error).__name__)
    if RECEIPT.parent.is_dir():
        launch.write_report(RECEIPT, receipt)
    print(f"{mode}: {receipt['status']} ({receipt.get('reason', 'ok')})")
    return receipt['exit_code']


if __name__ == '__main__':
    sys.exit(main())
