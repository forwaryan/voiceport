from pathlib import Path
import hashlib
import json
import os
import re
import struct
import subprocess
import sys
import tempfile

root = Path.cwd().resolve()
assert (root / 'scripts/verification_run.py').is_file()
sys.path.insert(0, str(root / 'scripts'))
from verification_run import full_suite_lock, run_check, termination_signals, write_report

active = sys.argv[1] == '--active'
stages = sys.argv[2:] if active else sys.argv[1:]
assert stages and all(name.isidentifier() for name in stages)
evidence = Path(__file__).resolve().parent
run = Path(tempfile.mkdtemp(prefix='visible.', dir=evidence))
print(run, flush=True)

def sha256(path):
    with path.open('rb') as file:
        return hashlib.file_digest(file, 'sha256').hexdigest()

def metadata(path):
    with path.open('rb') as file:
        header = file.read(24)
    assert header.startswith(b'\x89PNG\r\n\x1a\n') and header[12:16] == b'IHDR'
    return {'name': path.name, 'size': struct.unpack('>II', header[16:24]), 'sha256': sha256(path)}

if active:
    scenes = [f'{window}-{color}-{method}' for window in ('control', 'preferences')
              for color in ('cool', 'warm') for method in ('pair', 'single')]
else:
    scenes = ['preferences', 'preferences-warm', 'quick', 'overlay-recording', 'overlay-recording-static',
              'overlay-recovering', 'overlay-disconnected', 'overlay-transcribing']
expected = {f'{theme}-{name}.png' for theme in ('light', 'dark') for name in scenes}
report = {'results': [], 'status': 'running', 'macos': subprocess.check_output(['sw_vers', '-productVersion'], text=True).strip(),
          'console_uid_matches': os.stat('/dev/console').st_uid == os.geteuid(),
          'launch_manager': subprocess.run(['launchctl', 'managername'], capture_output=True, text=True).stdout.strip(),
          'window_only': True, 'fixture': True, 'active': active}
write_report(run / 'report.json', report)
assert report['console_uid_matches'] and report['launch_manager'] == 'Aqua'
flag = '--glass-backdrop-probe' if active else '--glass-window-probe'
with termination_signals(), full_suite_lock(root):
    for name in stages:
        stage = evidence / name
        manifest = json.loads((stage / 'manifest.json').read_text())
        executable = Path(manifest['executable'])
        bundle = executable.parents[2]
        assert sha256(executable) == manifest['sha256']
        subprocess.run(['/usr/bin/codesign', '--verify', '--strict', str(bundle)], check=True)
        images = run / name
        images.mkdir(mode=0o700)
        logs = images / 'launch.stdout'
        result, _ = run_check([executable, flag, images], logs, images / 'launch.stderr',
                              cwd=root, timeout=120, marker='all visible fixture scenes complete')
        result.update(stage=name, manifest=manifest, images=[metadata(p) for p in sorted(images.glob('*.png'))])
        log_text = logs.read_text()
        result['reduce_transparency_observed'] = bool(re.search(r'\breduce_transparency=true\b', log_text))
        result['windows'] = dict(re.findall(r'^([\w-]+) window_id=\d+ frame=(.*) capture_exit=0$', log_text, re.M))
        result['expected_images_present'] = {i['name'] for i in result['images']} == expected
        result['expected_frames_present'] = {name + '.png' for name in result['windows']} == expected
        report['results'].append(result)
        write_report(run / 'report.json', report)
    if len(report['results']) == 2:
        def dimensions(result):
            return {i['name']: i['size'] for i in result['images']}
        report['matched_png_dimensions'] = dimensions(report['results'][0]) == dimensions(report['results'][1])
        report['matched_frame_dimensions'] = report['results'][0]['windows'] == report['results'][1]['windows']
    report['status'] = 'completed'
    report['passed'] = (all(r['passed'] and r['expected_images_present'] and r['expected_frames_present'] for r in report['results'])
                        and report.get('matched_frame_dimensions', True))
    write_report(run / 'report.json', report)
raise SystemExit(0 if report['passed'] else 1)
