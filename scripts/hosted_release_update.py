"""One anonymous update check on a dedicated GitHub-hosted arm64 Aqua runner."""
import ctypes
import hashlib
import json
import os
from pathlib import Path
import platform
import plistlib
import pwd
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time


BASE = '4885181bf7fe49709ef8cfe0b56623d48a476e71'
REF = 'refs/heads/ci/voiceport-update-0319-0320-once-4885181'
ROOT = Path(__file__).resolve().parent.parent
BUNDLE = 'io.github.forwaryan.voiceport'
RELEASES = 'https://github.com/forwaryan/voiceport/releases'
LEAF = '44bf0236e27f8587b539b2958b7b4af74b3e1ed520e76ab28c01482f2bf372f6'
PINS = {
    '0.3.19': ('25', 'a28adb0abbd260b42e98785fa9c525eb4b27280feeb61377338539e1686a4eb4'),
    '0.3.20': ('26', '6fb47d44763652cb579dbeb7a208676823e8df4d4dc7af65a4a3cb18da52d790'),
}
CHANGES = {
    'A\t.github/workflows/voiceport-update-0319-0320-once.yml',
    'A\tscripts/hosted_release_update.py',
    'A\tscripts/hosted_release_update_ax.m',
}
TOKEN_KEYS = ('GH_TOKEN', 'GITHUB_TOKEN', 'GH_ENTERPRISE_TOKEN', 'GITHUB_ENTERPRISE_TOKEN',
              'ACTIONS_RUNTIME_TOKEN', 'ACTIONS_ID_TOKEN_REQUEST_TOKEN', 'VOICEPORT_CONTROL_SOCKET')
REASONS = {
    'GitHub 限制了公开查询，且未找到 GitHub CLI（gh）；请稍后重试。': 'rate_limited_403_or_429',
    'GitHub 未公开可用发行，且未找到 GitHub CLI（gh）；私有发布需要登录并拥有仓库权限。':
        'restricted_401_403_or_404',
    'GitHub CLI 尚未登录 GitHub，请使用有仓库访问权限的账号登录。': 'restricted_or_rate_limited_gh_unauthenticated',
    'GitHub CLI 查询失败，请检查 GitHub 登录状态、仓库权限和网络。': 'restricted_or_rate_limited_gh_failed',
    '无法连接 GitHub 或查询超时，请检查网络后重试。': 'network_error',
    'GitHub 返回了异常的发布响应，请稍后重试。': 'unexpected_response',
}

sys.path.insert(0, str(ROOT / 'scripts'))
import macos_artifacts as artifacts
from verification_run import full_suite_lock, termination_signals, write_report


class Preflight(Exception):
    pass


def require(condition, failure='assertion'):
    if not condition:
        raise Preflight(failure)


def command(*argv, env=None, cwd=ROOT, timeout=8, check=True):
    return subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True, text=True,
                          env=env, cwd=cwd, timeout=timeout, check=check)


def read(*argv, **kwargs):
    return command(*argv, **kwargs).stdout.strip()


def exists(path):
    return os.path.lexists(path)


def check_source():
    head = os.environ['GITHUB_SHA']
    event = json.loads(Path(os.environ['GITHUB_EVENT_PATH']).read_bytes())
    require(re.fullmatch(r'[0-9a-f]{40}', head) and os.environ.get('GITHUB_REF') == REF
            and os.environ.get('GITHUB_RUN_ATTEMPT') == '1' and os.environ.get('GITHUB_EVENT_NAME') == 'push'
            and event.get('created') is True and event.get('deleted') is False and event.get('ref') == REF
            and event.get('after') == head and event.get('repository', {}).get('id') == 1445329392
            and event.get('repository', {}).get('private') is False, 'one_shot_event')
    require(read('git', 'rev-list', '--parents', '-1', 'HEAD').split() == [head, BASE]
            and set(read('git', 'diff', '--no-renames', '--name-status', BASE, head).splitlines()) == CHANGES
            and not read('git', 'status', '--porcelain', '--untracked-files=all'), 'frozen_inputs')
    return head, read('git', 'rev-parse', 'HEAD^{tree}')


def runner():
    require(os.environ.get('RUNNER_ENVIRONMENT') == 'github-hosted'
            and os.environ.get('RUNNER_OS') == 'macOS' and os.environ.get('RUNNER_ARCH') == 'ARM64'
            and sys.platform == 'darwin' and platform.machine() == 'arm64'
            and os.geteuid() != 0 and os.getuid() == os.geteuid()
            and pwd.getpwuid(os.getuid()).pw_name == 'runner', 'standard_arm64_runner')
    version = read('/usr/bin/sw_vers', '-productVersion')
    require(re.fullmatch(r'15\.\d+(?:\.\d+)?', version)
            and read('/usr/sbin/sysctl', '-n', 'kern.hv_vmm_present') == '1', 'ventura_or_newer_guest')
    boot = read('/usr/sbin/sysctl', '-n', 'kern.bootsessionuuid')
    require(re.fullmatch(r'[0-9a-fA-F-]{36}', boot), 'boot_identity')
    return version, boot


class GUI:
    def __init__(self, scratch):
        library = scratch / 'ui.dylib'
        command('/usr/bin/xcrun', 'clang', '-fobjc-arc', '-Wall', '-Wextra', '-Werror', '-dynamiclib',
                'scripts/hosted_release_update_ax.m', '-framework', 'AppKit', '-framework', 'ApplicationServices',
                '-framework', 'Security', '-o', str(library), timeout=35)
        self.native = ctypes.CDLL(str(library))
        uint, number, text, real = ctypes.c_uint, ctypes.c_int, ctypes.c_char_p, ctypes.c_double
        functions = {
            'vp_update_session': (uint, []),
            'vp_can_observe': (number, []),
            'vp_can_click': (number, []),
            'vp_update_process': (number, [number, text]),
            'vp_menu': (number, [number, uint, number, real, ctypes.POINTER(real)]),
            'vp_update_menu_open_page': (number, [number, uint, real]),
            'vp_update_ax': (number, [number, uint, real, number, text, text, ctypes.c_void_p, ctypes.c_size_t]),
        }
        for name, (output, inputs) in functions.items():
            call = getattr(self.native, name)
            call.restype, call.argtypes = output, inputs
        self.session = self.native.vp_update_session()
        record = read('/bin/launchctl', 'print', f'gui/{os.getuid()}')
        contexts = re.findall(r'(?ms)^\s*security context\s*=\s*\{([^{}]*)\}', record)
        ids = re.findall(r'(?m)^\s*asid\s*=\s*(0[xX][0-9a-fA-F]+|[0-9]+)\s*$', contexts[0]) if len(contexts) == 1 else []
        require(self.session and len(ids) == 1 and int(ids[0], 16 if ids[0].lower().startswith('0x') else 10)
                == self.session, 'native_aqua_windowserver')

    def same(self):
        require(self.native.vp_update_session() == self.session, 'aqua_changed')

    def menu(self, pid, action):
        posted = ctypes.c_double(0)
        result = self.native.vp_menu(pid, self.session, action, time.monotonic() + 1.5, ctypes.byref(posted))
        return result == 1

    def page(self, pid, key, *, mode=0, dialog=''):
        output = ctypes.create_string_buffer(1024)
        name = key if mode == 2 else f'voiceport.update.{key}'
        hit = self.native.vp_update_ax(pid, self.session, time.monotonic() + 1.5, mode,
                                       name.encode(), dialog.encode(), output, len(output))
        if mode == 0:
            return output.value.decode('utf-8') if hit == 1 else None
        return hit == 1


def wait_for(read_value, valid, seconds, name):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        value = read_value()
        if valid(value):
            return value
        time.sleep(0.12)
    raise Preflight(name)


def safe_dir(path):
    info = path.lstat()
    require(stat.S_ISDIR(info.st_mode) and info.st_uid == os.getuid() and not info.st_mode & 0o022
            and path.resolve(strict=True) == path, 'owner_path')
    acl = read('/bin/ls', '-lde', str(path)).splitlines()[1:]
    require(all(re.fullmatch(r'\s*\d+: .+ deny .+', entry) for entry in acl), 'acl_grant_or_unknown')


def gh_unauthenticated(home, app_env):
    for key in TOKEN_KEYS:
        state = command('/bin/launchctl', 'getenv', key, env=app_env, check=False)
        require(state.returncode in (0, 1) and not state.stdout.strip() and not state.stderr.strip(),
                'launch_services_credential_or_socket')
    gh = next((path for path in (Path('/opt/homebrew/bin/gh'), Path('/usr/local/bin/gh'), home / '.local/bin/gh')
               if path.is_file() and path.stat().st_mode & 0o111), None)
    if gh is None:
        return 'absent'
    # Product clears the environment and scans these paths in the same order.
    # These CLI releases require auth in PersistentPreRunE before api runs.
    version_line = read(str(gh), '--version', env=app_env).splitlines()[0]
    version = re.match(r'gh version (2\.(?:105|106)\.0)\b', version_line)
    require(version and not exists(home / '.config/gh/hosts.yml')
            and not exists(home / 'Library/Application Support/gh/hosts.yml'), 'unreviewed_gh_or_configured_host')
    gh_env = dict(HOME=str(home), PATH='/usr/bin:/bin', GH_PROMPT_DISABLED='1',
                  GH_NO_UPDATE_NOTIFIER='1', GH_NO_EXTENSION_UPDATE_NOTIFIER='1')
    # No auth refresh and no network lookup. Never capture token stdout.
    status = subprocess.run([str(gh), 'auth', 'token', '--hostname', 'github.com', '--no-refresh'], env=gh_env,
                            cwd='/', stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                            text=True, timeout=8)
    require(status.returncode == 1 and 'no oauth token found for github.com' in status.stderr, 'gh_auth_not_absent')
    return version[1]


def process_ids():
    found = set()
    for line in read('/bin/ps', '-axo', 'pid=,uid=,comm=').splitlines():
        fields = line.split(None, 2)
        if len(fields) == 3 and fields[1] == str(os.getuid()) and Path(fields[2]).name in {'VoicePort', 'voiceport-app'}:
            found.add(int(fields[0]))
    return found


def bundle_version(bundle, version, scratch):
    build, _ = PINS[version]
    gui, cli = artifacts.bundle.validate_layout(bundle)
    info = plistlib.loads((bundle / 'Contents/Info.plist').read_bytes())
    require(info['CFBundleIdentifier'] == BUNDLE and info['CFBundleExecutable'] == 'voiceport-app'
            and info['CFBundleShortVersionString'] == version and info['CFBundleVersion'] == build, 'bundle_identity')
    command('/usr/bin/codesign', '--verify', '--deep', '--strict', str(bundle))
    for executable, name in ((gui, BUNDLE), (cli, 'voiceport')):
        require(read('/usr/bin/lipo', '-archs', str(executable)) == 'arm64', 'signed_architecture')
        prefix = str(scratch / f'{name}-leaf-')
        command('/usr/bin/codesign', '--display', f'--extract-certificates={prefix}', str(executable))
        leaf = Path(prefix + '0')
        require(hashlib.sha256(leaf.read_bytes()).hexdigest() == LEAF, 'fixed_leaf_certificate')
        leaf.unlink()
    contents = bundle / 'Contents'
    return {str(file.relative_to(contents)): hashlib.sha256(file.read_bytes()).hexdigest()
            for file in contents.rglob('*') if file.is_file()}


def signed_archives(scratch, env):
    inputs = {}
    for version, (_, digest) in PINS.items():
        name = f'VoicePort-v{version}-macos-arm64.zip'
        directory = scratch / version
        directory.mkdir(mode=0o700)
        archive = directory / name
        command('/usr/bin/curl', '-q', '--fail', '--silent', '--show-error', '--location', '--proto', '=https',
                '--proto-redir', '=https', '--max-redirs', '3', '--connect-timeout', '10', '--max-time', '30',
                '--max-filesize', str(artifacts.MAX_ZIP), '--output', str(archive),
                f'{RELEASES}/download/v{version}/{name}', env=env, timeout=35)
        data = artifacts.read_file(archive, artifacts.MAX_ZIP)
        require(hashlib.sha256(data).hexdigest() == digest, 'pinned_public_zip_digest')
        validation = directory / 'validation'
        validation.mkdir(mode=0o700)
        validated = artifacts.extract_zip(data, validation, 'VoicePort.app')
        validated_files = bundle_version(validated, version, scratch)
        target = directory / 'expanded'
        target.mkdir(mode=0o700)
        # Preserve metadata on the actual test copy. The ZIP has already been
        # pinned and its entries validated in a separate empty directory.
        command('/usr/bin/ditto', '-x', '-k', str(archive), str(target), env=env, timeout=20)
        bundle = target / 'VoicePort.app'
        require(bundle_version(bundle, version, scratch) == validated_files, 'expanded_original_bytes')
        inputs[version] = bundle, validated_files
    for relative in ('.', 'Contents/MacOS/voiceport'):
        old = inputs['0.3.19'][0] / relative
        display = command('/usr/bin/codesign', '--display', '-r-', str(old))
        rules = [line.removeprefix('designated => ') for line in (display.stdout + display.stderr).splitlines()
                 if line.startswith('designated => ')]
        require(len(rules) == 1 and ('certificate' in rules[0] or 'anchor' in rules[0]), 'old_designated_requirement')
        command('/usr/bin/codesign', '--verify', '--strict', f'-R={rules[0]}', str(inputs['0.3.20'][0] / relative))
    return inputs


def cli(app, env, *words):
    try:
        reply = command(str(app / 'Contents/MacOS/voiceport'), '--json', *words, timeout=3, env=env, check=False)
        if reply.returncode != 0:
            return None
        result = json.loads(reply.stdout)
        return result.get('data') if result.get('status') == 'ok' and result.get('schema_version') == 1 else None
    except (OSError, ValueError, subprocess.TimeoutExpired):
        return None


def running(gui, app, socket, env, version, old=None):
    data = cli(app, env, 'app', 'status')
    if not data or data.get('version') != version or data.get('bundle_path') != str(app) or data.get('socket') != str(socket):
        return None
    pid = data.get('pid')
    if not isinstance(pid, int) or pid == old or pid not in process_ids():
        return None
    require(gui.native.vp_update_process(pid, os.fsencode(app / 'Contents/MacOS/voiceport-app')), 'live_executable_path')
    actual = read('/bin/ps', 'eww', '-p', str(pid), '-o', 'command=')
    require(not any(re.search(rf'(?:^|\s){key}=\S', actual) for key in TOKEN_KEYS), 'credential_or_socket_in_app')
    return pid


def page_click(gui, pid, key, dialog='', seconds=8):
    # Poll only until dispatch. A sent click is never replayed, even if its result is unknown.
    wait_for(lambda: gui.page(pid, key, mode=2 if dialog else 1, dialog=dialog), bool, seconds, 'gui_action_not_dispatched')


def observe(gui, app, socket, env, report, receipt):
    def before(stage):
        report.update(stage=stage, pending_action=stage)
        write_report(receipt, report)

    attrs = read('/usr/bin/xattr', str(app)).splitlines()
    report['app_quarantine_present'] = 'com.apple.quarantine' in attrs
    before('launchservices_original')
    opener = command('/usr/bin/open', '-n', '-a', str(app), env=env, check=False, timeout=10)
    report['opener_exit'] = opener.returncode
    require(opener.returncode == 0, 'launchservices_denied')
    pid = wait_for(lambda: running(gui, app, socket, env, '0.3.19'), bool, 20, 'published_app_did_not_start')
    report.update(original_pid=pid, original_version='0.3.19', original_build=25, original_signature=True)
    report.pop('pending_action')
    report['stage'] = 'menu_navigation'
    wait_for(lambda: gui.menu(pid, 0), bool, 8, 'status_menu_not_on_screen')
    require(gui.menu(pid, 4), 'right_click_not_dispatched')
    wait_for(lambda: gui.native.vp_update_menu_open_page(pid, gui.session, time.monotonic() + 1.5) == 1,
             bool, 8, 'software_update_menu_not_hit')
    report['menu_hit'] = True
    wait_for(lambda: gui.page(pid, 'versions'), lambda value: value == '当前 0.3.19 · 最新版本未知',
             8, 'update_page_missing')
    init = cli(app, env, 'app', 'update', 'status')
    require(init and init['state'] == 'idle' and init['last_check_state'] is None and init['latest_version'] is None,
            'update_state_not_fresh')
    gui.same()
    before('check_one_shot')
    page_click(gui, pid, 'check')
    report['gui_check_dispatched'] = 1
    write_report(receipt, report)
    terminal = wait_for(lambda: cli(app, env, 'app', 'update', 'status'),
                        lambda x: x and not x['busy'] and x['last_check_state'] in
                        ('failed', 'update_available', 'up_to_date', 'local_newer', 'incompatible'),
                        130, 'check_result_not_observed')
    report.pop('pending_action')
    report['check_state'] = terminal['last_check_state']
    if terminal['last_check_state'] == 'failed':
        require(gui.page(pid, 'status') == '无法检查更新', 'gui_failed_state_missing')
        reason = gui.page(pid, 'detail')
        require(reason is not None and reason == terminal['reason'], 'gui_failure_detail_missing')
        report.update(gui_status='无法检查更新', check_http_status=None,
                      response_category=REASONS.get(reason, 'unknown_reason'),
                      gui_reason=reason if reason in REASONS else 'other product reason omitted',
                      release_button_enabled_and_hit=gui.page(pid, 'release', mode=3))
        return 'query_failed_observed'
    require(terminal['last_check_state'] == 'update_available' and terminal['latest_version'] == '0.3.20'
            and not terminal['latest_version_stale'], 'unexpected_latest_stop')
    require(gui.page(pid, 'versions') == '当前 0.3.19 · 最新 0.3.20'
            and gui.page(pid, 'status') == '发现新版本', 'expected_update_gui')
    report.update(gui_versions='当前 0.3.19 · 最新 0.3.20', gui_status='发现新版本')
    report['stage'] = 'download_confirmation'
    page_click(gui, pid, 'download')
    page_click(gui, pid, '下载并校验', '发现 VoicePort 新版本')
    report['download_confirmed'] = True
    report['stage'] = 'download_and_stage'

    def ready():
        state = cli(app, env, 'app', 'update', 'status')
        metrics = gui.page(pid, 'metrics')
        if metrics and re.fullmatch(r'已下载 [0-9.]+ (?:B|KB|MB) · (?:[0-9]{1,3}%|总量未知)(?: · <?[0-9.]+ (?:B|KB|MB)/s)?', metrics):
            if 'progress_with_rate' not in report and metrics.endswith('/s'):
                report['progress_with_rate'] = metrics
            if 'first_progress' not in report and state and state['state'] == 'downloading':
                report['first_progress'] = metrics
        return state and state['state'] == 'ready_to_install'

    wait_for(ready, bool, 110, 'verified_download_not_observed')
    require(gui.page(pid, 'status') == '更新已校验，可以安装', 'staged_gui_not_observed')
    report['staged_gui'] = True
    report['stage'] = 'install_confirmation'
    page_click(gui, pid, 'install')
    before('install_and_restart')
    page_click(gui, pid, '安装并重启', '安装 VoicePort v0.3.20？')
    report['install_confirmed'] = True
    report['stage'] = 'app_managed_restart'
    write_report(receipt, report)
    new = wait_for(lambda: running(gui, app, socket, env, '0.3.20', old=pid), bool, 45, 'new_app_not_observed')
    require(pid not in process_ids(), 'original_pid_still_alive')
    wait_for(lambda: gui.menu(new, 0), bool, 8, 'new_status_menu_not_on_screen')
    report.update(new_pid=new, new_version='0.3.20', new_build=26)
    report.pop('pending_action')
    return 'relaunched'


def test_paths(home, applications, socket):
    return [applications / 'VoicePort.app', socket.parent,
            home / 'Library/Application Support/VoicePort', home / f'Library/Preferences/{BUNDLE}.plist',
            home / f'Library/Caches/{BUNDLE}', home / 'Library/Logs/VoicePort',
            home / f'Library/Saved Application State/{BUNDLE}.savedState']


def cleanup(gui, app, applications, socket, env, paths):
    if not exists(app):
        return not any(exists(path) for path in paths)
    gui.same()
    data = cli(app, env, 'app', 'status')
    if data:
        pid = data.get('pid')
        require(isinstance(pid, int) and data['bundle_path'] == str(app)
                and gui.native.vp_update_process(pid, os.fsencode(app / 'Contents/MacOS/voiceport-app')),
                'cleanup_unowned_process')
        cli(app, env, 'app', 'quit')
    wait_for(process_ids, lambda found: not found, 24, 'owned_process_exit_unconfirmed')
    if exists(socket) or exists(applications / '.voiceport-install.lock'):
        return False
    for path in [*paths, *applications.glob('.voiceport-update-*')]:
        if not exists(path):
            continue
        info = path.lstat()
        require(not path.is_symlink() and path.resolve(strict=True) == path and info.st_uid == os.getuid(),
                'cleanup_path_changed')
        if stat.S_ISDIR(info.st_mode):
            shutil.rmtree(path)
        else:
            require(stat.S_ISREG(info.st_mode), 'cleanup_unknown_file_type')
            path.unlink()
    return not any(exists(path) for path in paths) and not list(applications.glob('.voiceport-update-*'))


def hosted_main(out, report):
    report.update(stage='frozen_source')
    report['head'], report['tree'] = check_source()
    report['stage'] = 'runner_identity'
    version, boot = runner()
    report.update(macos=version, architecture='arm64', github_hosted=True, virtual_guest=True)
    with tempfile.TemporaryDirectory(prefix='vp-update-', dir=out.parent) as temporary:
        scratch = Path(temporary)
        report['stage'] = 'aqua_and_existing_tcc'
        gui = GUI(scratch)
        report.update(aqua=True, ax_trusted=bool(gui.native.vp_can_observe()),
                      event_post_allowed=bool(gui.native.vp_can_click()))
        require(report['ax_trusted'] and report['event_post_allowed'], 'existing_gui_permissions_unavailable')
        home = Path(pwd.getpwuid(os.getuid()).pw_dir)
        require(Path(os.environ['HOME']) == home, 'real_runner_home')
        env = dict(HOME=str(home), PATH='/usr/bin:/bin:/usr/sbin:/sbin', LANG='en_US.UTF-8')
        applications = home / 'Applications'
        app = applications / 'VoicePort.app'
        socket = Path(f'/private/tmp/voiceport-control-{os.getuid()}/control.sock')
        paths = test_paths(home, applications, socket)
        report['stage'] = 'owner_path_and_credentials'
        safe_dir(home)
        require(not process_ids() and not any(exists(path) for path in paths)
                and not exists(applications / '.voiceport-install.lock')
                and not list(applications.glob('.voiceport-update-*')), 'test_account_already_has_voiceport_state')
        if exists(applications):
            safe_dir(applications)
        report['gh_unauthenticated'] = gh_unauthenticated(home, env)
        report['stage'] = 'original_archives'
        archives = signed_archives(scratch, env)
        report['zip_sha256'] = {version: pin[1] for version, pin in PINS.items()}
        gui.same()
        require(runner()[1] == boot, 'boot_changed')
        created = not exists(applications)
        if created:
            applications.mkdir(mode=0o700)
        owned_app = False
        try:
            safe_dir(applications)
            require(not exists(app), 'installation_target_not_empty')
            report['stage'] = 'prepare_test_install'
            write_report(out / 'receipt.json', report)
            app.mkdir(mode=0o700)
            owned_app = True
            command('/usr/bin/ditto', str(archives['0.3.19'][0]), str(app), env=env, timeout=15)
            safe_dir(app)
            require(bundle_version(app, '0.3.19', scratch) == archives['0.3.19'][1], 'installed_original_bytes')
            result = observe(gui, app, socket, env, report, out / 'receipt.json')
            if result == 'relaunched':
                report['stage'] = 'replacement_signature_and_bytes'
                require(bundle_version(app, '0.3.20', scratch) == archives['0.3.20'][1], 'replacement_bytes')
                report.update(new_signature=True, new_matches_pinned_zip=True)
            report['outcome'] = result
        finally:
            if owned_app:
                report['cleaned'] = False
                if report.get('pending_action') not in {'launchservices_original', 'install_and_restart'}:
                    try:
                        report['cleaned'] = cleanup(gui, app, applications, socket, env, paths)
                    except (Preflight, OSError, subprocess.SubprocessError):
                        pass
            if created and report.get('cleaned') and not any(applications.iterdir()):
                applications.rmdir()
    report['scratch_removed'] = not exists(scratch)
    require(report.get('cleaned') and report['scratch_removed'], 'cleanup_unconfirmed')
    require(check_source()[1] == report['tree'], 'source_changed')
    if report['outcome'] == 'query_failed_observed':
        return 78
    report['stage'] = 'complete'
    return 0


def main():
    # Reject any local or paired service before creating output or accessing GUI.
    if os.environ.get('RUNNER_ENVIRONMENT') != 'github-hosted' or sys.platform != 'darwin':
        return 78
    os.umask(0o077)
    directory = Path(os.environ['RUNNER_TEMP']).resolve(strict=True) / 'voiceport-signed-update'
    directory.mkdir(mode=0o700)
    report = dict(schema=1, run_id=int(os.environ['GITHUB_RUN_ID']), run_attempt=1,
                  gui_check_dispatched=0, outcome='not_completed', stage='locks')
    result = 1
    try:
        with full_suite_lock(ROOT), termination_signals():
            result = hosted_main(directory, report)
    except Preflight as failure:
        report['stop'] = str(failure)
        result = 78
    except (OSError, ValueError, KeyError, subprocess.SubprocessError, KeyboardInterrupt) as failure:
        report['stop'] = type(failure).__name__
    finally:
        report['exit_code'] = result
        write_report(directory / 'receipt.json', report)
        print(json.dumps(report, ensure_ascii=False, sort_keys=True))
    return result


if __name__ == '__main__':
    sys.exit(main())
