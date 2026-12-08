"""One-shot validation for a pinned candidate in a disposable GitHub macOS guest."""
import json
import os
from pathlib import Path
import plistlib
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile

ROOT = Path.cwd()
PROBE = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT / 'scripts'))
from verification_run import full_suite_lock, log_facts, run_check, termination_signals, write_report

CANDIDATE = 'aef728b116b928c500cddeaf882a459d8c1ba603'
TREE = '81eae02c424663f68d6972f3e81bd0910c501a5e'
BRANCH = 'refs/heads/ci/pr155-menu-aqua-aef728b'
POLICY = '(version 1) (allow default) (deny network* (remote ip))'
LOCAL = sys.argv[1:] == ['--build-only']


def command(*args):
    return subprocess.check_output(args, text=True, timeout=10).strip()


def bundle(directory, name, identifier, executable, *, accessory=False):
    contents = directory / f'{name}.app' / 'Contents'
    binary = contents / 'MacOS' / executable
    binary.parent.mkdir(parents=True)
    with (contents / 'Info.plist').open('wb') as destination:
        plistlib.dump({'CFBundleExecutable': executable, 'CFBundleIdentifier': identifier,
                       'CFBundleName': name, 'CFBundlePackageType': 'APPL',
                       'LSUIElement': accessory}, destination)
    return binary


def replace(path, old, new, count=1):
    text = path.read_text()
    if text.count(old) != count:
        raise ValueError('unexpected_fixture_insertion_point')
    path.write_text(text.replace(old, new))


def prepare(source, work, env):
    source.mkdir()
    archive = work / 'candidate.tar'
    subprocess.run(['git', 'archive', '--format=tar', '-o', archive, CANDIDATE], check=True, timeout=30)
    with tarfile.open(archive) as packed:
        packed.extractall(source, filter='data')
    archive.unlink()
    app = source / 'crates/voiceport-macos/src/app.rs'
    replace(app, 'pub fn run() {', '''pub fn run() {
    #[cfg(debug_assertions)]
    if let [_, flag, path] = std::env::args_os().collect::<Vec<_>>().as_slice()
        && flag == "--hosted-menu-fixture"
    {
        hosted_menu_probe::run(path.into());
    }
''')
    with app.open('a') as out:
        out.write('\n#[cfg(debug_assertions)]\n#[path = "app/hosted_menu_probe.rs"]\nmod hosted_menu_probe;\n')
    shutil.copyfile(PROBE / 'hosted-menu-app.rs', source / 'crates/voiceport-macos/src/app/hosted_menu_probe.rs')
    # The probe exercises verified AX delivery and explicit copy to a unique
    # pasteboard. Disable the compatibility route's system clipboard in this build.
    replace(source / 'crates/voiceport-macos/src/delivery/native.rs', '    bundle != ORCA\n',
            '    bundle != ORCA && !crate::test_build::active()\n'.replace('crate::test_build', 'voiceport_core::test_build'))
    replace(source / 'crates/voiceport-macos/src/app/quick_panel/recovery.rs',
            'Delivery::copy(&transcript)', 'self.copy_dictation_text(&transcript)', count=2)
    target_dir = Path(env['CARGO_TARGET_DIR'])
    check('build', ['cargo', 'build', '--offline', '--locked', '-p', 'voiceport-macos', '--bin', 'voiceport-macos'], cwd=source, env=env, timeout=480)
    product = bundle(work, 'VoicePort Menu Fixture', 'org.voiceport.menu-daily-ci', 'voiceport-test-app', accessory=True)
    shutil.copy2(target_dir / 'debug/voiceport-macos', product)
    check('sign_candidate', ['codesign', '--force', '--sign', '-', product.parents[2]], cwd=work)
    check('verify_candidate', ['codesign', '--verify', '--strict', product.parents[2]], cwd=work)
    report['candidate_binary_sha256'] = log_facts(product, None)[0]['sha256']
    return product


def check(name, argv, *, cwd, env=None, timeout=60, required=True):
    result, _ = run_check(argv, work / f'{name}.stdout', work / f'{name}.stderr', cwd=cwd, env=env, timeout=timeout)
    report['checks'][name] = {k: result[k] for k in ('exit_code', 'passed', 'cleanup_confirmed', 'timed_out')}
    if name in ('capabilities', 'drive'):
        lines = (work / f'{name}.stdout').read_text().splitlines()
        report['checks'][name]['assertions'] = [line for line in lines if line.startswith(('assert ', 'capabilities ', 'unavailable '))][:24]
    if required and not result['passed']:
        raise ValueError(name)
    return result['exit_code']


def drive(work, product, tool, target, env):
    processes = {}
    outcomes = {}
    state = work / 'state'
    state.mkdir()
    try:
        for name, argv in (('target', [target, 'target', state]),
                           ('candidate', [product, '--hosted-menu-fixture', state])):
            with (work / f'{name}.stdout').open('xb') as stdout, (work / f'{name}.stderr').open('xb') as stderr:
                processes[name] = subprocess.Popen(['/usr/bin/sandbox-exec', '-p', POLICY, *argv], cwd=work,
                                                   env=env, stdin=subprocess.DEVNULL, stdout=stdout,
                                                   stderr=stderr, start_new_session=True)
        report['pids'] = {name: process.pid for name, process in processes.items()}
        result = check('drive', ['/usr/bin/sandbox-exec', '-p', POLICY, tool, 'drive', state,
                                 str(processes['candidate'].pid), str(processes['target'].pid)],
                       cwd=work, env=env, timeout=65, required=False)
    finally:
        (state / 'done').touch()
        for name, process in processes.items():
            try:
                code = process.wait(timeout=4)
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGTERM)
                try:
                    code = process.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    os.killpg(process.pid, signal.SIGKILL)
                    code = process.wait(timeout=2)
            try:
                os.killpg(process.pid, 0)
            except ProcessLookupError:
                group_absent = True
            else:
                group_absent = False
            outcomes[name] = {'exit': code, 'group_absent': group_absent}
        report['process_cleanup'] = outcomes
        shutil.rmtree(state)
        report['state_removed'] = not state.exists()
    return result == 0 and all(p['exit'] == 0 and p['group_absent'] for p in outcomes.values())


if LOCAL:
    work = Path(tempfile.mkdtemp(prefix='hosted-menu-build.', dir=ROOT / '.voiceport/evidence'))
    publish = work
else:
    run_temp = Path(os.environ['RUNNER_TEMP'])
    publish = run_temp / 'voiceport-menu-aqua-receipt'
    publish.mkdir(mode=0o700)
    work = Path(tempfile.mkdtemp(prefix='voiceport-menu-aqua.', dir=run_temp))
print(work, flush=True)
report = {'candidate': CANDIDATE, 'tree': TREE, 'checks': {}, 'passed': False, 'real_window_launched': False}
exit_code = 1
try:
    if command('git', 'rev-parse', f'{CANDIDATE}^{{tree}}') != TREE:
        raise ValueError('candidate_tree')
    if not LOCAL:
        event = json.loads(Path(os.environ['GITHUB_EVENT_PATH']).read_text())
        actual = os.environ['GITHUB_SHA']
        if (os.environ.get('GITHUB_ACTIONS') != 'true' or os.environ.get('RUNNER_ENVIRONMENT') != 'github-hosted'
                or os.environ.get('GITHUB_REPOSITORY') != 'forwaryan/voiceport' or os.environ.get('GITHUB_REF') != BRANCH
                or os.environ.get('GITHUB_RUN_ATTEMPT') != '1' or not event.get('created') or event.get('after') != actual
                or command('git', 'rev-list', '--parents', '-n', '1', 'HEAD').split() != [actual, CANDIDATE]
                or command('/usr/sbin/sysctl', '-n', 'kern.hv_vmm_present') != '1'):
            raise ValueError('guest_or_branch_identity')
        report.update(workflow_head=actual, run_id=os.environ['GITHUB_RUN_ID'])
    env = dict(os.environ, CARGO_TARGET_DIR=str((ROOT / '.voiceport/target-native-ui') if LOCAL else work / 'cargo'),
               CARGO_NET_OFFLINE='true', CARGO_PROFILE_DEV_DEBUG='0', CARGO_INCREMENTAL='0', CARGO_BUILD_JOBS='2')
    with termination_signals(), full_suite_lock(ROOT):
        report['lock_acquired'] = True
        tool = bundle(work, 'VoicePort Menu Driver', 'org.voiceport.menu-daily-driver-ci', 'menu-driver')
        check('build_driver', ['xcrun', 'swiftc', PROBE / 'hosted-menu-driver.swift', '-o', tool], cwd=work)
        check('sign_driver', ['codesign', '--force', '--sign', '-', tool.parents[2]], cwd=work)
        target = bundle(work, 'VoicePort Synthetic Input', 'org.voiceport.menu-daily-target-ci', 'menu-target')
        shutil.copy2(tool, target)
        check('sign_target', ['codesign', '--force', '--sign', '-', target.parents[2]], cwd=work)
        if not LOCAL:
            check('capabilities', ['/usr/bin/sandbox-exec', '-p', POLICY, tool, 'capabilities'], cwd=work)
        product = prepare(work / 'source', work, env)
        if LOCAL:
            report['passed'] = True
        else:
            guest_home = work / 'home'
            guest_home.mkdir()
            driver_env = {k: os.environ[k] for k in ('RUNNER_ENVIRONMENT', 'TMPDIR') if k in os.environ}
            driver_env.update(HOME=str(guest_home), PATH='/usr/bin:/bin', TZ='UTC')
            report['real_window_launched'] = True
            report['passed'] = drive(work, product, tool, target, driver_env)
    exit_code = 0 if report['passed'] else 78
except (ValueError, subprocess.SubprocessError, OSError, KeyboardInterrupt) as error:
    report['failure_stage'] = str(error) if isinstance(error, ValueError) else type(error).__name__
    exit_code = 1 if LOCAL else 78
finally:
    report['lock_released'] = report.get('lock_acquired', False)
    write_report(publish / 'report.json', report)
    print(json.dumps(report, ensure_ascii=False), flush=True)
sys.exit(exit_code)
