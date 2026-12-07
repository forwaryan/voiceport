from pathlib import Path
import hashlib
import json
import os
import plistlib
import shutil
import subprocess
import sys

root = Path.cwd().resolve()
evidence = Path(__file__).resolve().parent
name, revision = sys.argv[1:]
assert name.isidentifier()
stage = evidence / name
stage.mkdir(mode=0o700)
source = stage / 'source'
source.mkdir(mode=0o700)
archive = stage / 'source.tar'
subprocess.run(['git', 'archive', '--format=tar', '-o', str(archive), revision], check=True)
subprocess.run(['/usr/bin/tar', '-xf', str(archive), '-C', str(source)], check=True)
archive.unlink()

crate = source / 'crates/voiceport-macos'
app = crate / 'src/app.rs'
launch = '''pub fn run() {
    #[cfg(debug_assertions)]
    match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [flag] if flag == "--glass-color-probe" => {
            objc2::rc::autoreleasepool(|_| glass_probe::colors());
            return;
        }
        [flag, path] if flag == "--glass-window-probe" || flag == "--glass-backdrop-probe" => {
            objc2::rc::autoreleasepool(|_| glass_probe::run(std::path::Path::new(path), flag == "--glass-backdrop-probe"));
            return;
        }
        _ => {}
    }
'''
original = app.read_text()
assert original.count('pub fn run() {\n') == 1
app.write_text(original.replace('pub fn run() {\n', launch)
               + '\n#[cfg(debug_assertions)]\n#[path = "app/glass_probe.rs"]\nmod glass_probe;\n')
for rust_file, probe_file in [('app', 'app'), ('quick_panel', 'quick'), ('status_overlay', 'overlay')]:
    if rust_file == 'app':
        probe_path = crate / 'src/app/glass_probe.rs'
    else:
        module = crate / f'src/app/{rust_file}.rs'
        with module.open('a') as stream:
            stream.write(f'\n#[cfg(debug_assertions)]\n#[path = "{rust_file}/glass_probe.rs"]\npub(super) mod glass_probe;\n')
        probe_path = crate / f'src/app/{rust_file}/glass_probe.rs'
    probe_path.parent.mkdir(exist_ok=True)
    shutil.copyfile(evidence / f'{probe_file}-probe.rs', probe_path)

# Include a copy under the trusted staged source tree for an exact replay.
shutil.copyfile(evidence / 'glass_capture.m', crate / 'glass_capture.m')
build = crate / 'build.rs'
old = build.read_text()
assert old.endswith('}\n')
build.write_text(old[:-2] + '''
    let capture = out.join("glass_capture.o");
    assert!(Command::new("/usr/bin/clang")
        .args(["-fobjc-arc", "-mmacosx-version-min=14.4", "-c", "glass_capture.m", "-o"])
        .arg(&capture).status().unwrap().success());
    assert!(Command::new("/usr/bin/ar").arg("rcs").arg(out.join("libglass_capture.a"))
        .arg(capture).status().unwrap().success());
    println!("cargo:rustc-link-lib=static=glass_capture");
    println!("cargo:rustc-link-lib=framework=ScreenCaptureKit");
    println!("cargo:rustc-link-lib=framework=CoreGraphics");
}
''')
target = root / '.voiceport/target-glass-recheck'
env = dict(os.environ, CARGO_TARGET_DIR=str(target))
command = ['cargo', 'build', '--offline', '--locked', '--manifest-path', str(source / 'Cargo.toml'),
           '-p', 'voiceport-macos', '--bin', 'voiceport-macos']
with (stage / 'build.log').open('w') as log:
    subprocess.run(command, env=env, check=True, stdout=log, stderr=subprocess.STDOUT, timeout=240)
bundle = stage / 'VoicePort Glass Fixture.app'
executable = bundle / 'Contents/MacOS/voiceport-test-app'
executable.parent.mkdir(parents=True)
shutil.copy2(target / 'debug/voiceport-macos', executable)
identifier = 'org.voiceport.glass-fixture.' + name
with (bundle / 'Contents/Info.plist').open('wb') as stream:
    plistlib.dump({'CFBundleName': 'VoicePort Test', 'CFBundleExecutable': executable.name,
                   'CFBundleIdentifier': identifier, 'CFBundlePackageType': 'APPL',
                   'LSUIElement': True, 'LSMinimumSystemVersion': '14.4'}, stream)
subprocess.run(['/usr/bin/codesign', '--sign', '-', str(bundle)], check=True)
subprocess.run(['/usr/bin/codesign', '--verify', '--strict', str(bundle)], check=True)
manifest = {'source_revision': revision, 'sha256': hashlib.file_digest(executable.open('rb'), 'sha256').hexdigest(),
            'build_command': command, 'executable': str(executable), 'bundle_id': identifier,
            'fixture_only': True, 'product_files_changed_by_fixture': ['crates/voiceport-macos/build.rs',
                'crates/voiceport-macos/src/app.rs', 'crates/voiceport-macos/src/app/quick_panel.rs',
                'crates/voiceport-macos/src/app/status_overlay.rs']}
(stage / 'manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')
print(stage / 'manifest.json')
