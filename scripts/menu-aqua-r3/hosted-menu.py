"""One frozen synthetic menu test in a disposable GitHub macOS guest."""
import ctypes
from contextlib import closing
import json
import os
from pathlib import Path
import plistlib
import re
import select
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import time

ROOT = Path.cwd()
PROBE = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT / 'scripts'))
from verification_run import full_suite_lock, log_facts, run_check, termination_signals, write_report

HEAD = 'aef728b116b928c500cddeaf882a459d8c1ba603'
TREE = '81eae02c424663f68d6972f3e81bd0910c501a5e'
REF = 'refs/heads/ci/pr155-menu-aqua-aef728b-r3'
TARGET = 'org.voiceport.menu-daily-target-r3-ci'
CANDIDATE = 'org.voiceport.menu-daily-r3-ci'
DRIVER = 'org.voiceport.menu-daily-driver-r3-ci'
SANDBOX = ['/usr/bin/sandbox-exec', '-p', '(version 1) (allow default) (deny network* (remote ip))']
NOTE_EXITSTATUS = 0x04000000
POSITIVE = ['assert target_identity', 'assert regular_key_ax_selection']
REQUIRED = ('assert candidate_identity', 'assert popover_start', 'assert original_recording',
            'assert popover_stop', 'assert result submitted=1 confirmed=1 target_readback=true',
            'assert popover_start_after_result', 'assert invalidated_recording', 'assert popover_stop',
            'assert result submitted=0 confirmed=0 target_readback=true',
            'assert popover_result', 'assert explicit_private_copy', 'assert workbench_key')
ASSERTION = re.compile(r'(?:assert [a-z_.= 0-9-]{1,100}|capabilities aqua=(?:true|false) ax=(?:true|false) post=(?:true|false)|(?:stage|unavailable) [a-z_.=0-9-]{1,70})\Z')


def require(condition, stage):
    if not condition:
        raise ValueError(stage)


def command(*args):
    return subprocess.check_output(args, text=True, timeout=15).strip()


def markers(*files):
    found = []
    for file in files:
        if file.is_file():
            with file.open('rb') as stream:
                raw = stream.read(32769)
            require(len(raw) <= 32768, 'stage_log_limit')
            found.extend(line for line in raw.decode(errors='replace').splitlines() if ASSERTION.fullmatch(line))
    return found[:48]


def proven(rows):
    # Compare the full ordered list; permission-only and partial scenes must not pass.
    return [line for line in rows if line.startswith('assert ') and not line.startswith('assert status_item_click ')] == [*POSITIVE, *REQUIRED] and sum(line.startswith('assert status_item_click pid=') for line in rows) == 5


def bundle(work, label, identifier, basename, accessory=False):
    binary = work / label / 'Fixture.app' / 'Contents' / 'MacOS' / basename
    binary.parent.mkdir(parents=True)
    with binary.parents[1].joinpath('Info.plist').open('xb') as destination:
        plistlib.dump(dict(CFBundleExecutable=basename, CFBundleIdentifier=identifier,
                           CFBundleName=label, CFBundlePackageType='APPL',
                           CFBundleVersion='1', LSUIElement=accessory), destination)
    return binary


def replace(path, old, new, count=1):
    text = path.read_text()
    require(text.count(old) == count, 'unexpected_fixture_insertion_point')
    path.write_text(text.replace(old, new))


def prepare(work, check, env):
    source = work / 'source'
    source.mkdir()
    archive = work / 'candidate.tar'
    subprocess.run(['git', 'archive', '--format=tar', '-o', archive, HEAD], check=True, timeout=30)
    with tarfile.open(archive) as packed:
        packed.extractall(source, filter='data')
    archive.unlink()
    app = source / 'crates/voiceport-macos/src/app.rs'
    replace(app, 'pub fn run() {', '''pub fn run() {
    #[cfg(debug_assertions)]
    match std::env::args_os().collect::<Vec<_>>().as_slice() {
        [_, flag, path] if flag == "--hosted-menu-attest" => {
            hosted_menu_probe::attest(std::path::Path::new(path));
            return;
        }
        [_, flag, path, executable] if flag == "--hosted-menu-fixture" => {
            hosted_menu_probe::run(path.into(), executable.into());
        }
        _ => {}
    }
''')
    with app.open('a') as out:
        out.write('\n#[cfg(debug_assertions)]\n#[path = "app/hosted_menu_probe.rs"]\nmod hosted_menu_probe;\n')
    mac = source / 'crates/voiceport-macos/src'
    shutil.copyfile(PROBE / 'hosted-menu-app.rs', mac / 'app/hosted_menu_probe.rs')
    # This is the private staged archive, never the PR. Only the intentionally forced
    # offscreen test answer changes; native system trust is still queried normally.
    replace(mac / 'controller.rs', '''        #[cfg(debug_assertions)]
        if self.audio_lane.fixture.is_some() {
            return false;
        }
        Delivery::trusted()
''', '        Delivery::trusted()\n')
    replace(mac / 'delivery/native.rs', '    bundle != ORCA\n',
            '    bundle != ORCA && !voiceport_core::test_build::active()\n')
    replace(mac / 'app/quick_panel/recovery.rs', 'Delivery::copy(&transcript)',
            'self.copy_dictation_text(&transcript)', count=2)
    check('build_candidate', ['cargo', 'build', '--offline', '--locked', '-p', 'voiceport-macos',
                              '--bin', 'voiceport-macos'], cwd=source, env=env, timeout=480)
    product = bundle(work, 'VoicePort Menu Synthetic Candidate', CANDIDATE, 'voiceport-test-app', True)
    shutil.copy2(Path(env['CARGO_TARGET_DIR']) / 'debug/voiceport-macos', product)
    return product


def kernel_path(pid):
    function = ctypes.CDLL('/usr/lib/libproc.dylib').proc_pidpath
    function.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_uint32]
    buffer = ctypes.create_string_buffer(4096)
    return Path(os.fsdecode(buffer.value)).resolve() if function(pid, buffer, len(buffer)) > 0 else None


def group_absent(pid):
    try:
        os.killpg(pid, 0)
    except ProcessLookupError:
        return True
    except PermissionError:
        return False
    return False


def reap(process):
    if process is None:
        return None
    for time_limit, sig in ((3, signal.SIGTERM), (2, signal.SIGKILL)):
        try:
            return process.wait(timeout=time_limit)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(process.pid, sig)
            except ProcessLookupError:
                pass
    try:
        return process.wait(timeout=2)
    except subprocess.TimeoutExpired:
        return None


def live(work, product, tool, target, env, check, report):
    state = work / 'state'
    opener = candidate = target_pid = None
    target_observed = False
    target_executable = target.resolve(strict=True)
    report['positive_control'] = False
    report['scene_attempted'] = False
    report['cleanup'] = cleanup = {}
    with closing(select.kqueue()) as events:
        state.mkdir(mode=0o700)
        try:
            report['stage'] = 'regular_launch_services_positive_control'
            stdout, stderr = work / 'target.stdout', work / 'target.stderr'
            stdout.touch(mode=0o600, exist_ok=False)
            stderr.touch(mode=0o600, exist_ok=False)
            argv = ['/usr/bin/open', '-n', '-W', '--stdin', '/dev/null', '--stdout', stdout,
                    '--stderr', stderr, '--env', 'RUNNER_ENVIRONMENT=github-hosted',
                    target.parents[2], '--args', 'target', state, target]
            with (work / 'open.stdout').open('xb') as output, (work / 'open.stderr').open('xb') as error:
                opener = subprocess.Popen(argv, cwd=work, env=env, stdin=subprocess.DEVNULL,
                                          stdout=output, stderr=error, start_new_session=True)
            deadline = time.monotonic() + 10
            marker = state / 'target.pid'
            while not marker.is_file() and opener.poll() is None and time.monotonic() < deadline:
                time.sleep(0.04)
            require(marker.is_file(), 'regular_target_exited_or_unobserved' if opener.poll() is not None else 'regular_target_entry_timeout')
            text = marker.read_text()
            require(re.fullmatch(r'[0-9]{1,8}', text) is not None, 'regular_target_pid_marker')
            pid = int(text)
            require(pid > 1 and kernel_path(pid) == target_executable, 'regular_target_kernel_path')
            target_pid = pid
            report['target_pid'] = pid
            events.control([select.kevent(pid, filter=select.KQ_FILTER_PROC,
                                          flags=select.KQ_EV_ADD | select.KQ_EV_ONESHOT,
                                          fflags=select.KQ_NOTE_EXIT | NOTE_EXITSTATUS)], 0, 0)
            target_observed = True
            (state / 'target.go').touch(exist_ok=False)
            check('regular_positive', [*SANDBOX, tool, 'positive', state, str(pid), target], env=env, timeout=18)
            require(report['checks']['regular_positive']['markers'] == POSITIVE, 'regular_positive_markers')
            report['positive_control'] = True

            report['stage'] = 'candidate_status_item'
            with (work / 'candidate.stdout').open('xb') as output, (work / 'candidate.stderr').open('xb') as error:
                candidate = subprocess.Popen([*SANDBOX, product, '--hosted-menu-fixture', state, product], cwd=work,
                                             env=env, stdin=subprocess.DEVNULL, stdout=output, stderr=error,
                                             start_new_session=True)
            report['candidate_pid'] = candidate.pid
            stage_deadline = time.monotonic() + 4
            while time.monotonic() < stage_deadline and candidate.poll() is None:
                if kernel_path(candidate.pid) == product.resolve():
                    break
                time.sleep(0.03)
            require(candidate.poll() is None, 'candidate_process_early_exit')
            require(kernel_path(candidate.pid) == product.resolve(), 'candidate_kernel_path_mismatch')
            report['scene_attempted'] = True
            check('drive', [*SANDBOX, tool, 'drive', state, str(candidate.pid), product, str(pid), target],
                  env=env, timeout=61)
            require(proven(report['checks']['drive']['markers']), 'required_scene_markers')
            report['scene_assertions_passed'] = True
        finally:
            (state / 'done').touch()
            # Unblock an exact child even if positive proof failed after registering it.
            if target_observed:
                (state / 'target.go').touch()
            cleanup['candidate_exit'] = reap(candidate)
            cleanup['candidate_group_absent'] = bool(candidate and group_absent(candidate.pid))
            cleanup['target_exit'] = None
            if target_observed:
                event = events.control(None, 1, 3)
                if event and event[0].ident == target_pid and event[0].fflags & select.KQ_NOTE_EXIT:
                    cleanup['target_exit_observed'] = True
                    if event[0].fflags & NOTE_EXITSTATUS:
                        cleanup['target_exit'] = os.waitstatus_to_exitcode(event[0].data)
                if not cleanup.get('target_exit_observed') and kernel_path(target_pid) == target_executable:
                    os.kill(target_pid, signal.SIGTERM)
                    event = events.control(None, 1, 2)
                    cleanup['target_exit_observed'] = bool(event and event[0].ident == target_pid and event[0].fflags & select.KQ_NOTE_EXIT)
                    if cleanup['target_exit_observed'] and event[0].fflags & NOTE_EXITSTATUS:
                        cleanup['target_exit'] = os.waitstatus_to_exitcode(event[0].data)
            cleanup['opener_exit'] = reap(opener)
            cleanup['opener_group_absent'] = bool(opener and group_absent(opener.pid))
            cleanup['target_markers'] = markers(work / 'target.stdout', work / 'target.stderr')
            cleanup['candidate_markers'] = markers(work / 'candidate.stdout', work / 'candidate.stderr')
            cleanup['target_executable_gone'] = bool(target_pid and kernel_path(target_pid) != target_executable)
            target_absent = opener is None or cleanup['target_executable_gone']
            if target_absent and (candidate is None or cleanup['candidate_group_absent']):
                shutil.rmtree(state)
            cleanup['state_removed'] = not state.exists()
    require(cleanup['target_exit'] == cleanup['candidate_exit'] == cleanup['opener_exit'] == 0
            and cleanup['target_executable_gone'] and cleanup['candidate_group_absent']
            and cleanup['opener_group_absent'] and cleanup['state_removed']
            and 'stage target_cleaned' in cleanup['target_markers']
            and 'stage candidate_cleaned' in cleanup['candidate_markers'], 'process_or_surface_cleanup')
    return True


def main(local):
    if not local:
        actual = os.environ['GITHUB_SHA']
        event = json.loads(Path(os.environ['GITHUB_EVENT_PATH']).read_text())
        require(os.environ.get('GITHUB_ACTIONS') == 'true' and os.environ.get('RUNNER_ENVIRONMENT') == 'github-hosted'
                and os.environ.get('GITHUB_REPOSITORY') == 'forwaryan/voiceport' and os.environ.get('GITHUB_REF') == REF
                and os.environ.get('GITHUB_RUN_ATTEMPT') == '1' and event.get('created') and event.get('after') == actual
                and command('git', 'rev-list', '--parents', '-n', '1', 'HEAD').split() == [actual, HEAD]
                and command('/usr/sbin/sysctl', '-n', 'kern.hv_vmm_present') == '1', 'guest_or_branch_identity')
        scratch = Path(os.environ['RUNNER_TEMP']).resolve(strict=True)
        out = scratch / 'voiceport-menu-aqua-receipt'
        out.mkdir(mode=0o700)
    else:
        scratch = ROOT / '.voiceport/evidence'
    work = Path(tempfile.mkdtemp(prefix='pr155-aqua-r3.', dir=scratch)).resolve()
    out = work if local else out
    print(work, flush=True)
    report = dict(candidate=HEAD, tree=TREE, workflow_head=None if local else actual,
                  run_id=os.environ.get('GITHUB_RUN_ID') if not local else None,
                  python=sys.version.split()[0], checks={}, stage='preflight', passed=False, local_build_only=local)
    write_report(out / 'report.json', report)
    env = dict(os.environ, CARGO_TARGET_DIR=str((ROOT / '.voiceport/target-native-ui') if local else work / 'cargo'),
               CARGO_NET_OFFLINE='true', CARGO_PROFILE_DEV_DEBUG='0', CARGO_INCREMENTAL='0', CARGO_BUILD_JOBS='2')
    home = work / 'home'
    home.mkdir(mode=0o700)
    isolated = {k: os.environ[k] for k in ('RUNNER_ENVIRONMENT', 'TMPDIR') if k in os.environ and not local}
    isolated.update(HOME=str(home), PATH='/usr/bin:/bin', TZ='UTC')

    def check(name, argv, *, cwd=work, env=None, timeout=45):
        stdout, stderr = (work / f'{name}.{kind}' for kind in ('stdout', 'stderr'))
        result, _ = run_check(argv, stdout, stderr, cwd=cwd, env=env, timeout=timeout)
        report['checks'][name] = {k: result[k] for k in ('exit_code', 'passed', 'cleanup_confirmed', 'timed_out')}
        if name in ('regular_positive', 'drive', 'capabilities', 'attest_driver', 'attest_target', 'attest_candidate'):
            report['checks'][name]['markers'] = markers(stdout, stderr)
        write_report(out / 'report.json', report)
        require(result['passed'] and result['cleanup_confirmed'], name)

    try:
        require(command('git', 'rev-parse', f'{HEAD}^{{tree}}') == TREE, 'candidate_tree')
        require(proven([*POSITIVE, *REQUIRED, *['assert status_item_click pid=123'] * 5])
                and not proven(['assert permission_denied_zero_write'])
                and not proven([*POSITIVE, *REQUIRED, *['assert status_item_click pid=123'] * 4])
                and not proven([*POSITIVE, *REQUIRED[:-1], *['assert status_item_click pid=123'] * 5]), 'receipt_self_test')
        with full_suite_lock(ROOT), termination_signals():
            report['lock_acquired'] = True
            tool = bundle(work, 'VoicePort Menu Synthetic Driver', DRIVER, 'menu-driver')
            target = bundle(work, 'VoicePort Menu Synthetic Input', TARGET, 'menu-target')
            check('build_driver', ['/usr/bin/xcrun', 'swiftc', PROBE / 'hosted-menu-driver.swift', '-o', tool])
            shutil.copy2(tool, target)
            product = prepare(work, check, env)
            report['bundles'] = {}
            for name, binary, identifier in [('driver', tool, DRIVER), ('target', target, TARGET), ('candidate', product, CANDIDATE)]:
                info = plistlib.loads(binary.parents[1].joinpath('Info.plist').read_bytes())
                require(info['CFBundleExecutable'] == binary.name and info['CFBundleIdentifier'] == identifier and binary.is_file(), name + '_manifest')
                check('sign_' + name, ['/usr/bin/codesign', '--force', '--sign', '-', binary.parents[2]])
                check('verify_' + name, ['/usr/bin/codesign', '--verify', '--strict', binary.parents[2]])
                report['bundles'][name] = dict(id=identifier, executable=binary.name, sha256=log_facts(binary, None)[0]['sha256'])
                args = ['--hosted-menu-attest', binary] if name == 'candidate' else ['attest', identifier, binary]
                check('attest_' + name, [*SANDBOX, binary, *args], env=isolated)
            if local:
                report['passed'] = True
            else:
                check('capabilities', [*SANDBOX, tool, 'capabilities'], env=isolated)
                report['passed'] = live(work, product, tool, target, isolated, check, report)
        report['stage'] = 'complete'
    except (ValueError, OSError, KeyboardInterrupt, subprocess.SubprocessError) as error:
        report['failure'] = str(error) if isinstance(error, ValueError) else type(error).__name__
    finally:
        report['lock_released'] = report.get('lock_acquired', False)
        write_report(out / 'report.json', report)
        # Do not publish logs, platform paths, or any desktop data.
        print(json.dumps(report, ensure_ascii=False), flush=True)
    return 0 if report['passed'] else (1 if local else 78)


if __name__ == '__main__':
    if sys.argv[1:] not in ([], ['--check']):
        sys.exit(2)
    sys.exit(main(sys.argv[1:] == ['--check']))
