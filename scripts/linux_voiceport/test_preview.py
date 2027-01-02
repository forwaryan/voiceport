"""Real local-engine smoke. Requires setup, FFmpeg with flite, Chromium and Playwright."""
import argparse
import array
import os
import json
import re
import signal
import socket
import time
from pathlib import Path
import subprocess
import sys
import tempfile
import urllib.request
import urllib.error
import wave

from types import SimpleNamespace
from unittest.mock import patch

import voiceport
from voiceport import parse_result

HERE = Path(__file__).resolve().parent
REFERENCE = "please save the testing record and check the version"

def interrupt_check(fail, boundary):
    # Exercise the CLI's real signal and server lifecycle with a gated engine.
    child = r'''
import signal, sys, tempfile, time, voiceport
from pathlib import Path
from types import SimpleNamespace
root = Path(sys.argv[1])
tempfile.tempdir = str(root)
voiceport.validate_engine = lambda root: None
voiceport.model_ready = lambda root, name: name == 'whisper' and not (root / 'invalid').exists()
def run(cmd, **kwargs):
    if cmd[0] == 'ffmpeg':
        return SimpleNamespace(stdout=b'\x20\x00' * 16000)
    (root / 'ready').touch()
    deadline = time.monotonic() + 3
    while not (root / 'release').exists() and time.monotonic() < deadline:
        time.sleep(0.01)
    assert (root / 'release').exists()
    (root / 'finished').touch()
    if (root / 'fail').exists():
        raise voiceport.subprocess.TimeoutExpired(cmd, 120)
    return SimpleNamespace(stdout=b'{"text":"test"}')
voiceport.subprocess.run = run
# Inject a real SIGINT at the selected drain boundary, while the engine is
# still gated. Only instrument the service events, never Python's thread internals.
boundary = sys.argv[2]
threading = voiceport.threading
def repeat_at(point):
    if point == boundary and (root / 'ready').exists():
        (root / 'repeated').touch()
        signal.raise_signal(signal.SIGINT)
        (root / 'handled').touch()
class DrainEvent(threading.Event):
    def set(self):
        if threading.current_thread() is threading.main_thread():
            repeat_at('before_wait')
        super().set()
    def wait(self, timeout=None):
        repeat_at('wait')
        return super().wait(timeout)
voiceport.threading = SimpleNamespace(Lock=threading.Lock, Event=DrainEvent)
sys.argv = ['voiceport', '--assets', str(root), 'serve', '--port', '0']
raise SystemExit(voiceport.main())
'''
    with tempfile.TemporaryDirectory() as temp, subprocess.Popen(
            [sys.executable, '-B', '-c', child, temp, boundary], cwd=HERE, stdout=subprocess.PIPE, text=True) as server:
        root = Path(temp)
        try:
            url = server.stdout.readline().strip().split()[-1]
            with urllib.request.urlopen(url, timeout=3) as response:
                html = response.read().decode()
            assert 'value="sensevoice" disabled' in html and 'value="whisper" selected' in html
            token = re.search(r'name="voiceport-token" content="([0-9a-f]+)"', html)[1]
            origin = url.rstrip('/')
            headers = {'Origin': origin, 'X-VoicePort-Token': token}
            (root / 'invalid').touch()
            for model, sent, code in [('whisper', {'Origin': origin}, 403), ('sensevoice', headers, 422),
                                      ('whisper', headers, 422)]:
                request = urllib.request.Request(url + f'transcribe/{model}/en', data=b'OggS', headers=sent)
                try:
                    urllib.request.urlopen(request, timeout=3)
                except urllib.error.HTTPError as error:
                    assert error.code == code
                else:
                    raise AssertionError('Unexpected upload accepted')
            assert not (root / 'ready').exists()
            (root / 'invalid').unlink()
            address = ('127.0.0.1', int(origin.split(':')[-1]))
            with socket.create_connection(address, timeout=3) as idle, socket.create_connection(address, timeout=3) as upload:
                upload.sendall((f'POST /transcribe/whisper/en HTTP/1.1\r\nHost: 127.0.0.1:{address[1]}\r\n'
                                f'Origin: {origin}\r\nX-VoicePort-Token: {token}\r\nContent-Length: 4\r\n\r\n').encode())
                if boundary == 'idle':
                    server.send_signal(signal.SIGINT)
                    assert server.wait(timeout=3) == 130
                    assert not (root / 'ready').exists()
                    return
                upload.sendall(b'OggS')
                deadline = time.monotonic() + 3
                while not (root / 'ready').exists() and time.monotonic() < deadline:
                    time.sleep(0.01)
                assert list(root.glob('voiceport-linux-*/segment-*.wav'))
                if fail:
                    (root / 'fail').touch()
                server.send_signal(signal.SIGINT)
                while not (root / 'handled').exists() and server.poll() is None and time.monotonic() < deadline:
                    time.sleep(0.01)
                assert (root / 'repeated').exists(), f'Missed drain boundary: {boundary}'
                assert server.poll() is None and (root / 'handled').exists(), f'Exited at {boundary}'
                (root / 'release').touch()
                assert server.wait(timeout=4) == 130
                assert (root / 'finished').exists(), 'Exited before recognition finished'
                assert not list(root.glob('voiceport-linux-*')), 'Audio left after Ctrl+C'
        finally:
            if server.poll() is None:
                server.kill()


def segment_checks():
    rate = voiceport.RATE
    # Unique quiet interval near the preferred boundary.
    samples = array.array("h", [1000]) * (61 * rate)
    samples[27 * rate:27 * rate + rate // 10] = array.array("h", [0]) * (rate // 10)
    segments = list(voiceport.audio_segments(samples))
    assert segments[0][1] == 27 * rate + rate // 20, segments
    assert segments[0][0] == 0 and segments[-1][1] == len(samples)
    assert all(0 < end - start <= 30 * rate for start, end in segments)
    assert all(a[1] == b[0] for a, b in zip(segments, segments[1:]))
    pcm = samples.tobytes()
    for failure in (None, "timeout", "process", "partial", "malformed", "extra"):
        seen = []
        calls = []
        def run(cmd, **kwargs):
            if cmd[0] == "ffmpeg":
                return SimpleNamespace(stdout=pcm)
            calls.append(cmd)
            for name in cmd:
                if name.endswith(".wav"):
                    with wave.open(name, "rb") as audio:
                        seen.append(audio.readframes(audio.getnframes()))
            lines = [json.dumps({"text": f"segment {n+1}", "lang": "en"}).encode()
                     for n in range(len(seen))]
            if failure == "timeout":
                raise subprocess.TimeoutExpired(cmd, 1, output=lines[0])
            if failure == "process":
                raise subprocess.CalledProcessError(1, cmd, output=lines[0])
            if failure == "partial":
                lines.pop()
            if failure == "malformed":
                lines[-1] = b'{"text":""}'
            if failure == "extra":
                lines.append(lines[-1])
            return SimpleNamespace(stdout=b"\n".join(lines))
        with tempfile.TemporaryDirectory() as temp, patch.object(voiceport, "validate"), patch.object(subprocess, "run", side_effect=run):
            try:
                result = voiceport.transcribe(Path(temp), b"OggS", "en", "whisper")
            except voiceport.VoiceError as error:
                assert failure and "no partial transcript" in str(error), error
            else:
                assert failure is None, "Late segment failure returned a partial transcript"
                assert result["text"] == " ".join(f"segment {n+1}" for n in range(len(segments)))
                assert result["duration_s"] == 61 and result["lang"] == "en"
            assert len(calls) == 1, "Reloaded model for each segment"
            assert len(seen) == len(segments) and b"".join(seen) == pcm
    print("Offline quiet split, one model load, full PCM coverage, and late failure rejection passed", flush=True)


def bounded_batch_checks():
    samples = array.array("h", [500]) * (131 * voiceport.RATE)
    pcm = samples.tobytes()
    count = len(list(voiceport.audio_segments(samples)))
    assert count > 4
    for model, fail in (("whisper", False), ("whisper", True), ("turbo", False)):
        seen = []
        groups = []
        def run(cmd, **kwargs):
            if cmd[0] == "ffmpeg":
                return SimpleNamespace(stdout=pcm)
            lines = []
            for name in cmd:
                if name.endswith(".wav"):
                    with wave.open(name, "rb") as audio:
                        seen.append(audio.readframes(audio.getnframes()))
                    lines.append(json.dumps({"text": f"segment {len(seen)}"}).encode())
            groups.append(len(lines))
            if fail and len(groups) == 2:
                raise subprocess.CalledProcessError(1, cmd, output=lines[0])
            return SimpleNamespace(stdout=b"\n".join(lines))
        with tempfile.TemporaryDirectory() as temp, patch.object(voiceport, "validate"), patch.object(subprocess, "run", side_effect=run):
            try:
                result = voiceport.transcribe(Path(temp), b"OggS", "en", model)
            except voiceport.VoiceError as error:
                assert fail and "no partial transcript" in str(error)
            else:
                assert not fail and result["text"] == " ".join(f"segment {n+1}" for n in range(count))
            assert b"".join(seen) == pcm
            assert groups == ([1] * count if model == "turbo" else [4, count - 4])
    print("CPU batch caps and rejection after an earlier completed batch passed", flush=True)


def verification_cache_checks():
    import hashlib
    with tempfile.TemporaryDirectory() as temp:
        path = Path(temp) / "asset"
        path.write_bytes(b"model-original")
        expected = hashlib.sha256(b"model-original").hexdigest()
        with patch.object(voiceport.hashlib, "file_digest", wraps=voiceport.hashlib.file_digest) as digest:
            assert voiceport.checked(path, expected)
            assert voiceport.checked(path, expected)
            assert digest.call_count == 1, digest.call_count
            before = path.stat()
            path.write_bytes(b"model-modified")
            os.utime(path, ns=(before.st_atime_ns, before.st_mtime_ns))
            assert not voiceport.checked(path, expected)
            assert digest.call_count == 2
            replacement = Path(temp) / "replacement"
            replacement.write_bytes(b"model-original")
            replacement.replace(path)
            assert voiceport.checked(path, expected)
            assert digest.call_count == 3
            path.unlink()
            assert not voiceport.checked(path, expected)
    print("Verification cache invalidates same-size mutation, restored mtime, replacement and removal", flush=True)


def device_checks():
    pulse = [
        {"name": "alsa_input.usb-mic", "description": "USB microphone", "monitor_of_sink": 4294967295},
        {"name": "alsa_output.speaker.monitor", "description": "Speakers", "monitor_of_sink": 4},
        {"name": "builtin-sink-copy", "description": "Loopback", "monitor_of_sink_name": "speaker"},
        {"name": "alsa_input.builtin", "description": "Built-in microphone"},
    ]
    with patch.object(voiceport.shutil, "which", return_value="/bin/pactl"), \
            patch.object(voiceport, "device_command", side_effect=[json.dumps(pulse), "alsa_input.usb-mic"]):
        inputs = voiceport.list_inputs("pulse")["inputs"]
        assert [x["device"] for x in inputs] == ["alsa_input.usb-mic", "alsa_input.builtin"], inputs
        assert inputs[0]["default"] and not inputs[1]["default"], inputs
    with patch.object(voiceport.shutil, "which", return_value="/bin/pactl"), \
            patch.object(voiceport, "device_command", side_effect=[json.dumps(pulse), "alsa_output.speaker.monitor"]):
        inputs = voiceport.list_inputs("pulse", True)["inputs"]
        assert len(inputs) == 4 and inputs[1]["monitor"] and inputs[1]["default"] and inputs[2]["monitor"]
    for invalid in ("not valid", "{}", "[1]"):
        with patch.object(voiceport.shutil, "which", return_value="/bin/pactl"), \
                patch.object(voiceport, "device_command", side_effect=[invalid, ""]):
            try:
                voiceport.list_inputs("pulse")
            except voiceport.VoiceError:
                pass
            else:
                raise AssertionError("Invalid source list accepted")
    with patch.object(voiceport.shutil, "which", return_value="/bin/arecord"), \
            patch.object(voiceport, "device_command", return_value="null\n    Discard\ndefault\n    Default input\nhw:CARD=USB,DEV=0\n    USB mic\n"):
        inputs = voiceport.list_inputs("alsa")["inputs"]
        assert [x["device"] for x in inputs] == ["default", "hw:CARD=USB,DEV=0"], inputs
        assert inputs[0]["default"] and "USB mic" in inputs[1]["description"]
    with patch.object(voiceport.shutil, "which", return_value=None):
        try:
            voiceport.list_inputs("pulse")
        except voiceport.VoiceError as error:
            assert "Install pactl" in str(error)
        else:
            raise AssertionError("Missing enumeration tool accepted")
    print("Local device enumeration: default mic, output-monitor exclusion, ALSA names, malformed data and missing tools passed", flush=True)


def capture_meter_checks():
    with tempfile.TemporaryDirectory() as temp:
        path = Path(temp) / "meter.wav"
        def write(value):
            with wave.open(str(path), "wb") as out:
                out.setparams((1, 2, voiceport.RATE, 0, "NONE", ""))
                values = array.array("h", [value]) * (voiceport.RATE // 5)
                if sys.byteorder != "little":
                    values.byteswap()
                out.writeframes(values.tobytes())
        write(0)
        size, level = voiceport.capture_level(path, 0)
        assert size > 44 and level == 0, (size, level)
        assert voiceport.capture_level(path, size) == (size, None)
        write(8000)
        _, level = voiceport.capture_level(path, 0)
        assert 0.5 < level < 1.0, level
        path.write_bytes(b"RIFF" + b"\x00" * 16)
        assert voiceport.capture_level(path, 0) == (0, None)
    print("Native meter uses actual bounded PCM; silence, stale and malformed audio checked", flush=True)


def offline_checks():
    verification_cache_checks()
    device_checks()
    segment_checks()
    bounded_batch_checks()
    capture_meter_checks()
    assert parse_result(b'{"text":"valid","tokens":["\xe5\x96"]}')["text"] == "valid"
    for raw in (b'{"text":"invalid\xe5\x96"}', br'{"text":"\ud800"}', b'{"text":"  "}'):
        try:
            parse_result(raw)
        except ValueError:
            continue
        raise AssertionError("Malformed final text accepted")
    with tempfile.TemporaryDirectory() as temp, patch.object(voiceport, "validate_engine"), \
            patch.object(subprocess, "run") as run:
        try:
            voiceport.transcribe(Path(temp), b"OggS", "zh")
        except voiceport.VoiceError as error:
            assert "setup --model sensevoice" in str(error)
        else:
            raise AssertionError("Missing model accepted")
        run.assert_not_called()
    interrupt_check(False, 'idle')
    for boundary in ('before_wait', 'wait'):
        for fail in (False, True):
            interrupt_check(fail, boundary)
    print("Offline checks passed", flush=True)


def interactive_capture_checks(assets, root):
    # Child runs the actual CLI with just the physical source replaced by
    # FFmpeg's paced synthetic speech. stdout must remain a single JSON result.
    child = r"""
import sys, voiceport
from pathlib import Path
root, scenario = sys.argv[1:]
source = "flite=text='Please save the testing record and check the version':voice=slt"
if scenario != "early":
    source += ",apad"
voiceport.input_device_args = lambda *_: ["-re", "-f", "lavfi", "-i", source]
if scenario == "cap":
    import json
    stages, levels = [], []
    result = voiceport.record_interactive(Path(root), "pulse", "default", "en", "whisper", limit=4, on_stage=stages.append, on_level=levels.append)
    assert stages == ["capturing", "recognizing"], stages
    assert any(level is not None and level > 0.1 for level in levels), levels
    assert any(level == 0 for level in levels) and levels[-1] is None, levels
    print(json.dumps(result))
else:
    if scenario in ("cancel", "eof", "early", "interrupt"):
        def forbidden(*args):
            raise AssertionError("Recognition called after invalid capture")
        voiceport.transcribe = forbidden
    sys.argv = ["voiceport", "--assets", root, "record", "--interactive", "--language", "en", "--model", "whisper"]
    raise SystemExit(voiceport.main())
"""
    for scenario in ("stop", "cancel", "eof", "early", "interrupt", "cap"):
        with subprocess.Popen([sys.executable, "-B", "-c", child, str(assets), scenario],
                              cwd=HERE, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, text=True, env={**os.environ, "TMPDIR": str(root)}) as proc:
            try:
                assert "Recording:" in proc.stderr.readline(), scenario
                if scenario == "stop":
                    time.sleep(4)
                    proc.stdin.write("\n")
                    proc.stdin.flush()
                elif scenario == "cancel":
                    time.sleep(0.5)
                    proc.stdin.write("c\n")
                    proc.stdin.flush()
                elif scenario == "eof":
                    proc.stdin.close()
                    proc.stdin = None
                elif scenario == "interrupt":
                    time.sleep(0.5)
                    proc.send_signal(signal.SIGINT)
                # Keep stdin open for early EOF / cap, and for the intentional
                # stop until completion. communicate() would close stdin early.
                proc.wait(timeout=30)
                stdout, stderr = proc.stdout.read(), proc.stderr.read()
                if scenario in ("stop", "cap"):
                    data = json.loads(stdout)
                    assert proc.returncode == 0 and REFERENCE in data["text"].lower(), (scenario, stdout, stderr)
                    assert 2.5 <= data["duration_s"] <= 5, data
                    if scenario == "cap":
                        assert data["duration_s"] == 4, data
                else:
                    assert not stdout and proc.returncode == (1 if scenario == "early" else 130), (scenario, stdout, stderr)
                    if scenario == "early":
                        assert "stopped unexpectedly" in stderr, stderr
                assert not list(root.glob("voiceport-linux-*")), (scenario, "audio was retained")
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()
    print("Interactive native capture: manual stop, cancel, EOF, early source end, Ctrl+C, cap and cleanup passed", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--offline", action="store_true", help="Run only standard-library checks")
    parser.add_argument("--assets", type=Path)
    parser.add_argument("--chromium", default="/usr/bin/chromium")
    parser.add_argument("--chinese-wav", type=Path, help="Optional Chinese fixture for real-language smoke")
    parser.add_argument("--turbo", action="store_true", help="Test the optional installed Whisper Large v3 Turbo model")
    args = parser.parse_args()
    offline_checks()
    if args.offline:
        return
    if not args.assets:
        parser.error("--assets is required for the real-engine smoke test")
    from playwright.sync_api import sync_playwright, expect
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        spoken = root / "spoken.wav"
        silence = root / "silence.wav"
        long = root / "overlimit.wav"
        long_spoken = root / "long-spoken.wav"
        final_spoken = root / "final.wav"
        long_mic = root / "long-mic.wav"
        subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i",
            "flite=text='Please save the testing record and check the version':voice=slt",
            "-ar", "16000", "-ac", "1", str(spoken)], check=True)
        subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i",
            "flite=text='Open the final report and save the changes':voice=slt",
            "-ar", "16000", "-ac", "1", str(final_spoken)], check=True)
        with wave.open(str(spoken), "rb") as first, wave.open(str(final_spoken), "rb") as last, wave.open(str(long_spoken), "wb") as output:
            output.setparams((1, 2, 16000, 0, "NONE", ""))
            output.writeframes(first.readframes(first.getnframes()))
            output.writeframes(b"\0\0" * 16000 * 28)
            output.writeframes(last.readframes(last.getnframes()))
        # Include lead-in and a quiet tail, so browser startup and stop do
        # not consume either spoken marker. The fake device is paced in
        # real time; file upload alone would not test MediaRecorder.
        with wave.open(str(long_spoken), "rb") as source, wave.open(str(long_mic), "wb") as output:
            output.setparams((1, 2, 16000, 0, "NONE", ""))
            output.writeframes(b"\0\0" * 16000)
            output.writeframes(source.readframes(source.getnframes()))
            output.writeframes(b"\0\0" * 16000 * 3)
            long_mic_frames = output.getnframes()
        for path, seconds in [(silence, 2), (long, 181)]:
            with wave.open(str(path), "wb") as wav:
                wav.setparams((1, 2, 16000, 0, "NONE", ""))
                wav.writeframes(b"\0\0" * 16000 * seconds)
        base = [sys.executable, str(HERE / "voiceport.py"), "--assets", str(args.assets.resolve())]
        cli = subprocess.run(base + ["transcribe", str(spoken), "--language", "en", "--model", "whisper"],
                             capture_output=True, text=True, check=True)
        assert REFERENCE in json.loads(cli.stdout)["text"].lower(), cli.stdout
        long_cli = subprocess.run(base + ["transcribe", str(long_spoken), "--language", "en", "--model", "whisper"],
                                  capture_output=True, text=True, check=True)
        full = json.loads(long_cli.stdout)
        assert full["duration_s"] > 30 and REFERENCE in full["text"].lower() and "final report" in full["text"].lower(), full
        print("Real long-file ASR preserves both markers:", full["text"], flush=True)
        for path, message in [(silence, "No audible"), (long, "exceeds 180 seconds")]:
            cli = subprocess.run(base + ["transcribe", str(path), "--model", "whisper"], capture_output=True, text=True)
            assert cli.returncode != 0 and not cli.stdout and message in cli.stderr, cli
        print("CLI real ASR + silence and overlength rejected", flush=True)
        assert voiceport.input_device_args("pulse", "default") == ["-f", "pulse", "-i", "default"]
        assert voiceport.input_device_args("alsa", "hw:0,0") == ["-f", "alsa", "-i", "hw:0,0"]
        # Only tests replace the capture input with FFmpeg's local synthetic
        # speech source. The production CLI accepts Pulse/ALSA devices only.
        synthetic = ["-f", "lavfi", "-i",
                     "flite=text='Please save the testing record and check the version':voice=slt"]
        with patch.object(voiceport, "input_device_args", return_value=synthetic):
            try:
                voiceport.record(args.assets.resolve(), "pulse", "default", 10, "en", "whisper")
            except voiceport.VoiceError as error:
                assert "stopped before" in str(error), error
            else:
                raise AssertionError("Short native capture accepted")
        with patch.object(voiceport, "input_device_args", return_value=synthetic[:-1] + [synthetic[-1] + ",apad"]):
            captured = voiceport.record(args.assets.resolve(), "pulse", "default", 4, "en", "whisper")
            assert captured["duration_s"] == 4 and REFERENCE in captured["text"].lower(), captured
        print("Native capture path: bounded synthetic input, speech ASR and premature-source rejection passed", flush=True)
        interactive_capture_checks(args.assets.resolve(), root)
        if args.turbo:
            turbo = subprocess.run(base + ["transcribe", str(spoken), "--language", "en", "--model", "turbo"],
                                   capture_output=True, text=True, check=True)
            data = json.loads(turbo.stdout)
            assert REFERENCE in data["text"].lower() and data["model"] == voiceport.TURBO_ID, data
            print("Turbo CLI real ASR:", data["text"], flush=True)
        if args.chinese_wav:
            zh = subprocess.run(base + ["transcribe", str(args.chinese_wav.resolve()), "--language", "zh", "--model", "sensevoice"],
                                capture_output=True, text=True, check=True)
            data = json.loads(zh.stdout)
            assert "测试记录" in data["text"] and data["lang"] == "zh" and data["model"] == "orca:sensevoice", zh.stdout
            print("Chinese real ASR (wiring, not accuracy):", data["text"], flush=True)
        server = subprocess.Popen(base + ["serve", "--port", "0"], stdout=subprocess.PIPE,
                                  text=True, env={**os.environ, "TMPDIR": temp})
        try:
            url = server.stdout.readline().strip().split()[-1]
            assert url.startswith("http://127.0.0.1:"), url
            def denied(origin, token):
                req = urllib.request.Request(url + "transcribe/whisper/en", data=spoken.read_bytes(),
                    headers={"Origin": origin, "X-VoicePort-Token": token})
                try:
                    urllib.request.urlopen(req, timeout=5)
                except urllib.error.HTTPError as e:
                    assert e.code == 403, e.code
                else:
                    raise AssertionError("Unauthorized upload accepted")
            denied(url.rstrip("/"), "bad")
            mic_input = spoken
            if args.chinese_wav:
                mic_input = root / "chinese16.wav"
                subprocess.run(["ffmpeg", "-v", "error", "-i", str(args.chinese_wav.resolve()),
                                "-ar", "16000", "-ac", "1", str(mic_input)], check=True)
            with sync_playwright() as pw:
                browser = pw.chromium.launch(executable_path=args.chromium, headless=True, args=[
                    "--use-fake-ui-for-media-stream", "--use-fake-device-for-media-stream",
                    f"--use-file-for-fake-audio-capture={mic_input}"])
                context = browser.new_context(permissions=["microphone", "clipboard-read", "clipboard-write"], viewport={"width":1000,"height":820})
                page = context.new_page()
                page.goto(url)
                token = page.locator('meta[name="voiceport-token"]').get_attribute("content")
                denied("https://unrelated.example", token)
                expected = "sensevoice" if voiceport.model_ready(args.assets, "sensevoice") else "whisper"
                assert page.locator("#model").input_value() == expected
                assert page.locator('#model option[value="turbo"]').is_disabled() == (not voiceport.model_ready(args.assets, "turbo"))
                if args.turbo:
                    page.locator("#model").select_option("turbo")
                    page.locator("#language").select_option("en")
                    page.locator("#file").set_input_files(str(spoken))
                    page.locator("#transcribe").click()
                    expect(page.locator("#status")).to_have_text(re.compile(r"^完成.*orca:whisper-large-v3-turbo"), timeout=120000)
                    assert REFERENCE in page.locator("#result").input_value().lower()
                    print("Turbo browser real ASR and model identity passed", flush=True)
                    page.locator("#model").select_option(expected)
                if expected == "sensevoice":
                    page.locator("#language").select_option("en")
                    page.locator("#file").set_input_files(str(spoken))
                    page.locator("#transcribe").click()
                    expect(page.locator("#status")).to_have_text(re.compile(r"^完成.*orca:sensevoice"), timeout=45000)
                    assert page.locator("#result").input_value().strip()
                    print("Browser default SenseVoice file ASR passed", flush=True)
                page.locator("#model").select_option("whisper")
                page.locator("#language").select_option("en")
                page.locator("#file").set_input_files(str(long_spoken))
                page.locator("#transcribe").click()
                expect(page.locator("#status")).to_have_text(re.compile(r"^完成"), timeout=120000)
                browser_long = page.locator("#result").input_value().lower()
                assert REFERENCE in browser_long and "final report" in browser_long, browser_long
                page.locator("#copy").click()
                expect(page.locator("#status")).to_have_text("已复制全文")
                assert page.evaluate("navigator.clipboard.readText()").lower() == browser_long
                print("Browser long-file ASR and full clipboard passed", flush=True)
                page.locator("#file").set_input_files(str(spoken))
                page.locator("#transcribe").click()
                expect(page.locator("#status")).to_have_text(re.compile(r"^完成"), timeout=45000)
                file_text = page.locator("#result").input_value()
                assert REFERENCE in file_text.lower(), file_text
                edited = file_text + " [reviewed]"
                page.locator("#result").fill(edited)
                page.locator("#copy").click()
                expect(page.locator("#status")).to_have_text("已复制全文")
                assert page.evaluate("navigator.clipboard.readText()") == edited
                print("Browser real file ASR, edit and clipboard passed", flush=True)
                if args.chinese_wav:
                    page.locator("#model").select_option("sensevoice")
                    page.locator("#language").select_option("zh")
                    page.locator("#file").set_input_files(str(args.chinese_wav.resolve()))
                    page.locator("#transcribe").click()
                    expect(page.locator("#status")).to_have_text(re.compile(r"^完成.*orca:sensevoice"), timeout=45000)
                    assert "测试记录" in page.locator("#result").input_value()
                    print("Browser SenseVoice file ASR and model identity passed", flush=True)
                previous_text = page.locator("#result").input_value()
                # Reject just the next permission request, then use Chromium's fake device.
                page.evaluate('''() => {
                    const devices = navigator.mediaDevices;
                    const original = devices.getUserMedia;
                    devices.getUserMedia = async () => {
                        devices.getUserMedia = original;
                        throw new DOMException("Permission denied", "NotAllowedError");
                    };
                }''')
                page.locator("#record").click()
                expect(page.locator("#status")).to_have_text("无法开始录音：Permission denied")
                expect(page.locator("#result")).to_have_value(previous_text)
                expect(page.locator("#copy")).to_be_enabled()
                page.evaluate("navigator.clipboard.writeText('')")
                page.locator("#copy").click()
                expect(page.locator("#status")).to_have_text("已复制全文")
                assert page.evaluate("navigator.clipboard.readText()") == previous_text
                print("Denied microphone permission preserves the previous result and clipboard action", flush=True)
                page.locator("#record").click()
                expect(page.locator("#status")).to_have_text("正在录音…", timeout=10000)
                expect(page.locator("#result")).to_have_value("")
                page.wait_for_timeout(6500 if args.chinese_wav else 4000)
                with page.expect_response(re.compile(r"/transcribe/"), timeout=45000) as retry:
                    page.locator("#stop").click()
                assert retry.value.ok
                expect(page.locator("#status")).to_have_text(re.compile(r"^完成"), timeout=45000)
                mic_text = page.locator("#result").input_value()
                assert mic_text == retry.value.json()["text"]
                if args.chinese_wav:
                    assert "测试记录" in mic_text and "orca:sensevoice" in page.locator("#status").text_content(), mic_text
                else:
                    assert REFERENCE in mic_text.lower(), mic_text
                page.locator("#copy").click()
                expect(page.locator("#status")).to_have_text("已复制全文")
                assert page.evaluate("navigator.clipboard.readText()") == mic_text
                print("Browser fake microphone → stop → real ASR:", mic_text, flush=True)
                page.locator("#file").set_input_files(str(silence))
                page.locator("#transcribe").click()
                expect(page.locator("#status")).to_have_text(re.compile(r"^未转写成功"), timeout=30000)
                assert not page.locator("#result").input_value()
                assert page.locator("#copy").is_disabled()
                print("Browser failed transcription clears stale result; missing token and foreign origin blocked", flush=True)
                page.locator("#record").click()
                expect(page.locator("#status")).to_have_text("正在录音…", timeout=10000)
                assert not page.locator("#result").input_value()
                page.wait_for_timeout(6500 if args.chinese_wav else 4000)
                hidden_requests = []
                page.on("request", lambda req: hidden_requests.append(req.url) if "/transcribe/" in req.url else None)
                model = page.locator("#model").input_value()
                language = page.locator("#language").input_value()
                endpoint = url + f"transcribe/{model}/{language}"
                with page.expect_response(endpoint, timeout=45000) as pending:
                    page.evaluate('''() => {
                        Object.defineProperty(document, "hidden", {value: true, configurable: true});
                        document.dispatchEvent(new Event("visibilitychange"));
                    }''')
                    expect(page.locator("#stop")).to_be_disabled(timeout=2000)
                    page.wait_for_function("stream === null", timeout=2000)
                response = pending.value
                assert response.request.method == "POST" and response.ok
                data = response.json()
                assert data["model"] == voiceport.MODELS[model][0] and data["text"].strip()
                expect(page.locator("#status")).to_have_text(re.compile(r"^完成"))
                expect(page.locator("#result")).to_have_value(data["text"])
                assert hidden_requests == [endpoint], hidden_requests
                print("Page hidden during capture stops microphone and returns exactly one fresh ASR result", flush=True)
                page.locator("#clear").click()
                assert page.locator("#result").input_value() == ""
                page.evaluate("delete document.hidden")
                requests = []
                page.on("request", lambda req: requests.append(req.url) if "/transcribe/" in req.url else None)
                page.locator("#record").click()
                expect(page.locator("#status")).to_have_text("正在录音…", timeout=10000)
                page.wait_for_timeout(1200)
                page.evaluate("stream.getTracks().forEach(t => t.stop())")
                expect(page.locator("#status")).to_have_text("录音意外中断，请重新录音", timeout=10000)
                expect(page.locator("#copy")).to_be_disabled()
                expect(page.locator("#record")).to_be_enabled()
                expect(page.locator("#result")).to_be_empty()
                page.wait_for_timeout(500)
                assert not requests, requests
                print("Browser source ending unexpectedly does not produce normal success", flush=True)
                page.locator("#record").click()
                expect(page.locator("#status")).to_have_text("正在录音…", timeout=10000)
                expect(page.locator("#result")).to_have_attribute("readonly", "")
                page.evaluate("window.cancelledTracks = stream.getTracks()")
                page.locator("#cancel").click()
                expect(page.locator("#status")).to_have_text("已取消录音，未转写")
                expect(page.locator("#record")).to_be_enabled()
                expect(page.locator("#cancel")).to_be_disabled()
                expect(page.locator("#result")).to_be_empty()
                page.wait_for_timeout(500)
                assert not requests, requests
                assert page.evaluate("stream === null && cancelledTracks.every(t => t.readyState === 'ended')"), "Microphone stream not released"
                page.locator("#record").click()
                expect(page.locator("#status")).to_have_text("正在录音…", timeout=10000)
                page.wait_for_timeout(6500 if args.chinese_wav else 4000)
                page.locator("#stop").click()
                expect(page.locator("#status")).to_have_text(re.compile(r"^完成"), timeout=45000)
                assert len(requests) == 1, requests
                restarted_text = page.locator("#result").input_value()
                if args.chinese_wav:
                    assert "测试记录" in restarted_text, restarted_text
                else:
                    assert REFERENCE in restarted_text.lower(), restarted_text
                edited_restart = restarted_text + " [reviewed after restart]"
                page.locator("#result").fill(edited_restart)
                page.locator("#copy").click()
                expect(page.locator("#status")).to_have_text("已复制全文")
                assert page.evaluate("navigator.clipboard.readText()") == edited_restart
                print("Browser cancel ends tracks, suppresses ASR, restarts with exactly one request and copies edited result", flush=True)
                # Exercise minute formatting and timer's deliberate stop branch with a controlled clock offset.
                page.locator("#record").click()
                expect(page.locator("#status")).to_have_text("正在录音…", timeout=10000)
                page.wait_for_timeout(6500 if args.chinese_wav else 4000)
                page.evaluate("started = performance.now() - 65000")
                expect(page.locator("#timer")).to_have_text("01:05", timeout=2000)
                expect(page.locator("#stop")).to_be_enabled()
                page.evaluate("started = performance.now() - 179000")
                expect(page.locator("#status")).to_have_text(re.compile(r"^完成"), timeout=45000)
                assert len(requests) == 2, requests
                assert page.evaluate("stream === null")
                print("Timer-driven stop sends exactly one fresh request", flush=True)
                browser.close()
                # Real elapsed capture, not a simulated timer or imported file.
                browser = pw.chromium.launch(executable_path=args.chromium, headless=True, args=[
                    "--use-fake-ui-for-media-stream", "--use-fake-device-for-media-stream",
                    f"--use-file-for-fake-audio-capture={long_mic}"])
                context = browser.new_context(permissions=["microphone", "clipboard-read", "clipboard-write"])
                page = context.new_page()
                page.goto(url)
                page.locator("#model").select_option("whisper")
                page.locator("#language").select_option("en")
                long_requests = []
                page.on("request", lambda req: long_requests.append(req.url) if "/transcribe/" in req.url else None)
                page.locator("#record").click()
                expect(page.locator("#status")).to_have_text("正在录音…", timeout=10000)
                page.wait_for_timeout(int((long_mic_frames / voiceport.RATE - 1) * 1000))
                expect(page.locator("#stop")).to_be_enabled()
                assert not long_requests, long_requests
                with page.expect_response(re.compile(r"/transcribe/"), timeout=120000) as pending:
                    page.locator("#stop").click()
                response = pending.value
                assert response.ok, response.text()
                result = response.json()
                assert 30 < result["duration_s"] < 180, result
                assert REFERENCE in result["text"].lower() and "final report" in result["text"].lower(), result
                expect(page.locator("#result")).to_have_value(result["text"])
                assert len(long_requests) == 1, long_requests
                page.locator("#copy").click()
                assert page.evaluate("navigator.clipboard.readText()") == result["text"]
                print("Real elapsed browser microphone capture >30s preserves both markers and clipboard:", result["text"], flush=True)
                browser.close()
        finally:
            if server.poll() is None:
                server.send_signal(signal.SIGINT)
            try:
                assert server.wait(timeout=150) == 130
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()
                raise
            assert not list(root.glob("voiceport-linux-*")), "Audio left after shutdown"

if __name__ == "__main__":
    main()
