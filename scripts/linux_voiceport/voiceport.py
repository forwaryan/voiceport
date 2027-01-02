#!/usr/bin/env python3
"""Linux x86_64 local-only VoicePort preview: pinned SenseVoice / Whisper + browser recording."""
import argparse
import array
import hashlib
import hmac
import json
import math
import struct
import os
from pathlib import Path
import platform
import secrets
import select
import shutil
import signal
import socket
import stat
from collections import OrderedDict
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ENGINE = "sherpa-onnx-v2.0.1-linux-x64-shared"
ARCHIVE_URL = f"https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.1/{ENGINE}.tar.bz2"
ARCHIVE_SHA = "2e823376987c3b6960d50726b6560155e2ad92da0b8b3886325773225ec6bdec"
ENGINE_FILES = {
    "bin/sherpa-onnx-offline": "1dc6b2842f521538a2d73d0bb1002f7c6b1acd1bc0fbf10fbb6a823c8c1a1c60",
    "lib/libonnxruntime.so": "4b3607aebd1784b26b6f9b20e4bd974c7ab8287043e4d095cb7d2cb40b5e566e",
}
MODEL_ID = "orca:whisper-tiny"
MODEL_URL = "https://huggingface.co/csukuangfj/sherpa-onnx-whisper-tiny/resolve/65176e2deb88badc814a94058666cadccc29b61c/"
MODEL = {
    "tiny-encoder.int8.onnx": "d24fb083ae3b1041fc24e97971d60e280c9342201fbb67b0ab428a8b4a51a434",
    "tiny-decoder.int8.onnx": "d2fece8dd42771f1df975c6c0445770d0c292bf7547c2cae04a6c0cc57540925",
    "tiny-tokens.txt": "b34b360dbb493e781e479794586d661700670d65564001f23024971d1f2fa126",
}
SENSEVOICE_ID = "orca:sensevoice"
SENSEVOICE_URL = "https://huggingface.co/csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17/resolve/2365baeacb507f821a0c8120fcee3d484dba7a07/"
SENSEVOICE = {
    "model.int8.onnx": "c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51",
    "tokens.txt": "f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc",
}
TURBO_ID = "orca:whisper-large-v3-turbo"
TURBO_URL = "https://huggingface.co/csukuangfj/sherpa-onnx-whisper-turbo/resolve/2ca6ff69fc878651b770880507669577ac41c2ff/"
TURBO = {
    "turbo-encoder.int8.onnx": "b02dcdf54f348741e93fe732b67d933c8dcb6735655f710640143081db38878b",
    "turbo-decoder.int8.onnx": "20accd02388482eb3a46bd615631adfdc85e1eb2c7db9ea3f02a40ffe6b81547",
    "turbo-tokens.txt": "b34b360dbb493e781e479794586d661700670d65564001f23024971d1f2fa126",
}
MODELS = {
    "whisper": (MODEL_ID, "model", MODEL_URL, MODEL),
    "sensevoice": (SENSEVOICE_ID, "sensevoice", SENSEVOICE_URL, SENSEVOICE),
    "turbo": (TURBO_ID, "whisper-large-v3-turbo", TURBO_URL, TURBO),
}
MAX_BYTES = 16 * 1024 * 1024
RATE = 16000
MAX_SECONDS = 180
SEGMENT_SECONDS = 30
MAX_RECOGNITION_SECONDS = 120
# Bound simultaneous sherpa streams on CPU. Turbo's much larger model
# retains single-stream decoding until multi-stream memory is measured.
BATCH_LIMITS = {"whisper": 4, "sensevoice": 4, "turbo": 1}
LANGUAGES = {"auto", "zh", "en"}
HERE = Path(__file__).resolve().parent


class VoiceError(Exception):
    pass


class RecordingCancelled(VoiceError):
    pass


# Cache only successful in-process checks, never trust a persisted cache.
# Device/inode/size/mtime/ctime identity changes force a complete rehash.
_VERIFIED = OrderedDict()
_VERIFIED_LOCK = threading.Lock()


def file_identity(info):
    return (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns)


def checked(path, expected):
    try:
        if not path.is_file():
            return False
        with path.open("rb") as file:
            before = os.fstat(file.fileno())
            if not stat.S_ISREG(before.st_mode):
                return False
            key = (file_identity(before), expected)
            with _VERIFIED_LOCK:
                cached = key in _VERIFIED
            if not cached and not hmac.compare_digest(hashlib.file_digest(file, "sha256").hexdigest(), expected):
                return False
            # Do not accept a replaced or modified path during verification.
            if key[0] != file_identity(os.fstat(file.fileno())) or key[0] != file_identity(path.stat()):
                return False
            with _VERIFIED_LOCK:
                _VERIFIED[key] = None
                _VERIFIED.move_to_end(key)
                while len(_VERIFIED) > 32:
                    _VERIFIED.popitem(last=False)
            return True
    except OSError:
        return False


def download(url, target, sha):
    if checked(target, sha):
        return
    target.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    with tempfile.TemporaryDirectory(dir=target.parent) as temp:
        part = Path(temp) / "download"
        subprocess.run(["curl", "--fail", "--location", "--proto", "=https",
                        "--retry", "2", "--max-time", "300", "-o", str(part), url],
                       check=True)
        if not checked(part, sha):
            raise VoiceError(f"Checksum mismatch: {target.name}")
        part.replace(target)


def setup(root, selected="sensevoice"):
    if platform.system() != "Linux" or platform.machine() != "x86_64":
        raise VoiceError("This preview supports Linux x86_64 only.")
    root.mkdir(parents=True, exist_ok=True, mode=0o700)
    if not all(checked(root / ENGINE / f, sha) for f, sha in ENGINE_FILES.items()):
        with tempfile.TemporaryDirectory(dir=root) as temp:
            archive = Path(temp) / "engine.tar.bz2"
            download(ARCHIVE_URL, archive, ARCHIVE_SHA)
            with tarfile.open(archive, "r:bz2") as tar:
                for name, sha in ENGINE_FILES.items():
                    member = tar.getmember(f"{ENGINE}/{name}")
                    if not member.isfile():
                        raise VoiceError("Unexpected engine archive member")
                    stream = tar.extractfile(member)
                    partial = Path(temp) / Path(name).name
                    with stream, partial.open("wb") as out:
                        shutil.copyfileobj(stream, out)
                    if not checked(partial, sha):
                        raise VoiceError("Engine member checksum mismatch")
                    destination = root / ENGINE / name
                    destination.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
                    partial.chmod(0o700 if name.startswith("bin/") else 0o600)
                    partial.replace(destination)
    choices = MODELS if selected == "all" else [selected]
    for choice in choices:
        _, directory, url, assets = MODELS[choice]
        for name, sha in assets.items():
            download(url + name, root / directory / name, sha)
        validate(root, choice)


def validate_engine(root):
    if platform.system() != "Linux" or platform.machine() != "x86_64":
        raise VoiceError("This preview supports Linux x86_64 only.")
    for name, sha in ENGINE_FILES.items():
        if not checked(root / ENGINE / name, sha):
            raise VoiceError("Engine missing or invalid; run setup first.")
    if not shutil.which("ffmpeg"):
        raise VoiceError("Install FFmpeg before using the preview.")


def model_ready(root, selected):
    _, directory, _, assets = MODELS[selected]
    return all(checked(root / directory / name, sha) for name, sha in assets.items())


def validate(root, selected="sensevoice"):
    validate_engine(root)
    if not model_ready(root, selected):
        raise VoiceError(f"Model missing or invalid; run setup --model {selected} first.")


def detect(raw):
    if raw[:4] == b"RIFF" and raw[8:12] == b"WAVE":
        return "wav"
    if raw[:4] == b"\x1a\x45\xdf\xa3":
        return "matroska"
    if raw[:4] == b"OggS":
        return "ogg"
    if raw[4:8] == b"ftyp":
        return "mov"
    if raw[:3] == b"ID3" or (len(raw) >= 2 and raw[0] == 0xff and raw[1] & 0xe0 == 0xe0):
        return "mp3"
    raise VoiceError("Unsupported audio: choose WAV, WebM, Ogg, M4A or MP3.")


def parse_result(raw):
    # sherpa-onnx may emit split UTF-8 byte fragments in diagnostic tokens.
    # Accept the final text only if it is intact.
    output = json.loads(raw.decode("utf-8", errors="replace"))
    text = output["text"]
    if not isinstance(text, str) or not text.strip() or "\ufffd" in text:
        raise ValueError("empty or malformed final text")
    text.encode("utf-8")  # Reject unpaired surrogates in JSON escape sequences.
    return output


def quiet_split(samples):
    """Match macOS local_audio::quiet_split's 100 ms energy window."""
    limit = SEGMENT_SECONDS * RATE
    if len(samples) <= limit:
        return len(samples)
    window = RATE // 10
    index = min(range(limit - 5 * RATE, limit - window + 1, window // 2),
                key=lambda start: sum(value * value for value in samples[start:start + window]))
    return index + window // 2


def audio_segments(samples):
    """Yield contiguous, non-overlapping boundaries including the final tail."""
    start = 0
    view = memoryview(samples)
    while start < len(samples):
        end = start + quiet_split(view[start:])
        yield start, end
        start = end


def transcribe(root, raw, language, selected="sensevoice"):
    if language not in LANGUAGES:
        raise VoiceError("Unsupported language.")
    if not raw or len(raw) > MAX_BYTES:
        raise VoiceError("Audio is empty or larger than 16 MiB.")
    kind = detect(raw)
    validate(root, selected)
    started = time.monotonic()
    with tempfile.TemporaryDirectory(prefix="voiceport-linux-") as temp:
        source = Path(temp) / "input"
        source.write_bytes(raw)
        # Decode only recognized audio containers, disallow network protocols,
        # cap decoded output and reject anything longer rather than truncating.
        try:
            proc = subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-xerror",
                "-protocol_whitelist", "file,pipe", "-f", kind, "-i", str(source),
                "-map", "0:a:0", "-vn", "-sn", "-dn", "-ac", "1", "-ar", str(RATE),
                "-t", str(MAX_SECONDS + 0.1), "-f", "s16le", "pipe:1"],
                capture_output=True, timeout=20, check=True)
        except (subprocess.SubprocessError, OSError):
            raise VoiceError("Could not decode audio.") from None
        pcm = proc.stdout
        frames = len(pcm) // 2
        if frames < RATE // 10:
            raise VoiceError("Audio is too short or empty.")
        if frames > MAX_SECONDS * RATE:
            raise VoiceError(f"Audio exceeds {MAX_SECONDS} seconds; no partial transcript returned.")
        samples = array.array("h")
        samples.frombytes(pcm)
        if sys.byteorder != "little":
            samples.byteswap()
        if max(map(abs, samples)) < 16:
            raise VoiceError("No audible signal detected.")
        import wave
        engine = root / ENGINE
        model_id, directory, _, _ = MODELS[selected]
        model = root / directory
        prefix = {"whisper": "tiny", "turbo": "turbo"}.get(selected)
        tokens = f"{prefix}-tokens.txt" if prefix else "tokens.txt"
        cmd = [str(engine / "bin/sherpa-onnx-offline"), f"--tokens={model / tokens}",
               "--num-threads=2", "--provider=cpu"]
        if prefix:
            cmd += [f"--whisper-encoder={model / (prefix + '-encoder.int8.onnx')}",
                    f"--whisper-decoder={model / (prefix + '-decoder.int8.onnx')}",
                    "--whisper-task=transcribe", f"--whisper-language={'' if language == 'auto' else language}"]
        else:
            cmd += [f"--sense-voice-model={model / 'model.int8.onnx'}",
                    f"--sense-voice-language={language}", "--sense-voice-use-itn=true"]
        env = os.environ.copy()
        env.pop("LD_PRELOAD", None)
        env["LD_LIBRARY_PATH"] = str(engine / "lib")
        texts, languages = [], set()
        deadline = time.monotonic() + MAX_RECOGNITION_SECONDS
        try:
            waves = []
            for start, end in audio_segments(samples):
                # A wholly silent chunk has no speech to recognize. Never skip an
                # audible chunk on error, or return only the already decoded prefix.
                if max(map(abs, samples[start:end])) < 16:
                    continue
                wav = Path(temp) / f"segment-{len(waves):03d}.wav"
                with wave.open(str(wav), "wb") as output:
                    output.setparams((1, 2, RATE, 0, "NONE", ""))
                    output.writeframes(pcm[start * 2:end * 2])
                waves.append(str(wav))
            batch_limit = BATCH_LIMITS[selected]
            for at in range(0, len(waves), batch_limit):
                group = waves[at:at + batch_limit]
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise subprocess.TimeoutExpired(cmd, MAX_RECOGNITION_SECONDS)
                # Pinned sherpa-onnx-offline accepts multiple WAV inputs and
                # emits ordered JSON lines. Limit concurrent streams to avoid
                # unbounded activation memory on long recordings.
                result = subprocess.run(cmd + group, env=env, capture_output=True, timeout=remaining, check=True)
                lines = [line for line in result.stdout.splitlines() if line.strip()]
                if len(lines) != len(group):
                    raise ValueError("incomplete or ambiguous segment output")
                for line in lines:
                    output = parse_result(line)
                    texts.append(output["text"].strip())
                    lang = str(output.get("lang", "")).removeprefix("<|").removesuffix("|>")
                    if lang:
                        languages.add(lang)
            if waves:
                # Detect changes to pinned assets during recognition; cache hits
                # still verify current file identity without a second full read.
                validate(root, selected)
        except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError):
            raise VoiceError("Local recognition failed or returned no text; no partial transcript returned.") from None
        if not texts:
            raise VoiceError("No audible signal detected.")
        detected = next(iter(languages)) if len(languages) == 1 else "mixed" if languages else ""
        return {"text": " ".join(texts), "model": model_id, "lang": detected,
                "duration_s": round(frames / RATE, 3), "elapsed_s": round(time.monotonic() - started, 3),
                "destination": "on_device", "delivery": "none"}



def input_device_args(backend, device):
    if backend not in {"pulse", "alsa"} or not device or device.startswith("-"):
        raise VoiceError("Unsupported microphone backend or device.")
    return ["-f", backend, "-i", device]


def device_command(cmd):
    try:
        return subprocess.run(cmd, capture_output=True, text=True, timeout=5, check=True).stdout
    except (OSError, subprocess.SubprocessError):
        raise VoiceError(f"Could not enumerate inputs using {cmd[0]}; check your audio service and permissions.") from None


def list_inputs(backend, include_monitors=False):
    """List local source identifiers without recording or opening a device."""
    if backend == "pulse":
        if not shutil.which("pactl"):
            raise VoiceError("Install pactl (PulseAudio utilities) to enumerate Pulse/PipeWire inputs.")
        try:
            sources = json.loads(device_command(["pactl", "--format=json", "list", "sources"]))
        except (ValueError, TypeError):
            raise VoiceError("Could not parse PulseAudio input list.") from None
        if not isinstance(sources, list):
            raise VoiceError("Could not parse PulseAudio input list.")
        try:
            default = device_command(["pactl", "get-default-source"]).strip()
        except VoiceError:
            default = ""
        result = []
        for source in sources:
            if not isinstance(source, dict):
                raise VoiceError("Invalid PulseAudio input record.")
            name = source.get("name")
            if not isinstance(name, str) or not name or name.startswith("-"):
                continue
            monitor_of_sink = source.get("monitor_of_sink")
            monitor = (monitor_of_sink not in (None, "", 4294967295, "4294967295", "n/a", -1)
                       or source.get("monitor_of_sink_name") not in (None, "", "n/a") or name.endswith(".monitor"))
            if monitor and not include_monitors:
                continue
            description = source.get("description")
            result.append({"device": name, "description": description if isinstance(description, str) and description else name,
                           "default": name == default, "monitor": monitor})
        return {"backend": backend, "inputs": result}
    if backend == "alsa":
        if not shutil.which("arecord"):
            raise VoiceError("Install arecord (ALSA utilities) to enumerate ALSA inputs.")
        result = []
        current = None
        for line in device_command(["arecord", "-L"]).splitlines():
            if not line.strip():
                continue
            if line[0].isspace():
                if current is not None:
                    current["description"] += " " + line.strip()
                continue
            name = line.strip()
            if name.startswith("-") or name == "null":
                current = None
                continue
            current = {"device": name, "description": name, "default": name == "default", "monitor": None}
            result.append(current)
        return {"backend": backend, "inputs": result}
    raise VoiceError("Unsupported microphone backend.")



def record(root, backend, device, seconds, language, selected):
    """Record a bounded take directly from the desktop's audio backend."""
    if not 1 <= seconds <= MAX_SECONDS:
        raise VoiceError(f"Recording duration must be between 1 and {MAX_SECONDS} seconds.")
    validate(root, selected)
    import wave
    with tempfile.TemporaryDirectory(prefix="voiceport-linux-") as temp:
        path = Path(temp) / "recording.wav"
        cmd = ["ffmpeg", "-nostdin", "-v", "error", "-xerror"] + input_device_args(backend, device) + [
            "-t", str(seconds), "-ac", "1", "-ar", str(RATE), "-c:a", "pcm_s16le", "-f", "wav", str(path)]
        try:
            subprocess.run(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL, timeout=seconds + 10, check=True)
            with wave.open(str(path), "rb") as capture:
                if capture.getnframes() < (seconds * RATE - RATE // 10):
                    raise VoiceError("Microphone stopped before the requested duration; no partial transcript returned.")
            with path.open("rb") as audio:
                raw = audio.read(MAX_BYTES + 1)
        except (OSError, EOFError, wave.Error, subprocess.SubprocessError):
            raise VoiceError("Could not complete microphone capture; no partial transcript returned.") from None
        return transcribe(root, raw, language, selected)


def capture_level(path, previous_size):
    """Read a bounded recent window of the actual FFmpeg PCM WAV.

    The live RIFF size may be unknown until FFmpeg closes it. Only inspect
    the format/data chunks and use the number of bytes actually written.
    This is a read-only meter; it never modifies the audio or recognition.
    """
    try:
        with path.open("rb") as capture:
            size = os.fstat(capture.fileno()).st_size
            if size <= previous_size:
                return previous_size, None
            header = capture.read(4096)
            if header[:4] != b"RIFF" or header[8:12] != b"WAVE":
                return previous_size, None
            offset, valid_format, data_offset = 12, False, None
            while offset + 8 <= len(header):
                kind, length = struct.unpack_from("<4sI", header, offset)
                body = offset + 8
                if kind == b"fmt " and length >= 16 and body + 16 <= len(header):
                    tag, channels, rate, _, _, bits = struct.unpack_from("<HHIIHH", header, body)
                    valid_format = tag == 1 and channels == 1 and rate == RATE and bits == 16
                elif kind == b"data":
                    data_offset = body
                    break
                offset = body + length + length % 2
            if not valid_format or data_offset is None:
                return previous_size, None
            end = size - (size - data_offset) % 2
            length = min(end - data_offset, RATE // 10 * 2)
            if length < 2:
                return previous_size, None
            capture.seek(end - length)
            raw = capture.read(length)
            if len(raw) != length:
                return previous_size, None
            samples = array.array("h")
            samples.frombytes(raw)
            if sys.byteorder != "little":
                samples.byteswap()
            rms = math.sqrt(sum(value * value for value in samples) / len(samples)) / 32768
            # Visual scale in dBFS, silence -> 0; no pretend progress.
            level = 0.0 if rms == 0 else max(0.0, min(1.0, (20 * math.log10(rms) + 60) / 54))
            return size, level
    except (OSError, ValueError, struct.error):
        return previous_size, None


def record_interactive(root, backend, device, language, selected, *, commands=None, limit=MAX_SECONDS, on_stage=None, on_level=None):
    """Capture until explicit Enter/stop, cancel, or the bounded audio limit.

    FFmpeg owns the capture and WAV header. The parent owns its lifecycle:
    cancel/EOF/interrupt never invoke recognition, and unexpected early EOF
    is not success. Only the parent accepts commands from the terminal.
    """
    if not 1 <= limit <= MAX_SECONDS:
        raise VoiceError("Invalid capture limit.")
    validate(root, selected)
    import wave
    commands = sys.stdin if commands is None else commands
    with tempfile.TemporaryDirectory(prefix="voiceport-linux-") as temp:
        path = Path(temp) / "recording.wav"
        cmd = ["ffmpeg", "-stdin", "-v", "error", "-xerror"] + input_device_args(backend, device) + [
            "-t", str(limit), "-ac", "1", "-ar", str(RATE), "-c:a", "pcm_s16le", "-f", "wav", str(path)]
        if on_level is not None:
            cmd[-1:-1] = ["-flush_packets", "1"]
        proc = None
        requested_stop = False
        try:
            proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL,
                                    stderr=subprocess.DEVNULL, start_new_session=True)
            if on_stage is not None:
                on_stage("capturing")
            print("Recording: Enter/stop to transcribe; c + Enter to cancel (max %ds)." % limit,
                  file=sys.stderr, flush=True)
            deadline = time.monotonic() + limit + 10
            pending = bytearray()
            last_size, last_level_at, meter_active = 0, time.monotonic(), False
            while proc.poll() is None:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise VoiceError("Microphone capture timed out; no partial transcript returned.")
                readable, _, _ = select.select([commands], [], [], min(0.1, remaining))
                if on_level is not None:
                    last_size, level = capture_level(path, last_size)
                    now = time.monotonic()
                    if level is not None:
                        last_level_at, meter_active = now, True
                        on_level(level)
                    elif meter_active and now - last_level_at > 0.5:
                        meter_active = False
                        on_level(None)
                if not readable:
                    continue
                chunk = os.read(commands.fileno(), 1024)
                if not chunk:
                    raise RecordingCancelled("Recording cancelled (input closed).")
                pending.extend(chunk)
                if len(pending) > 4096:
                    raise RecordingCancelled("Recording cancelled (invalid control input).")
                while b"\n" in pending:
                    line, _, rest = pending.partition(b"\n")
                    pending = bytearray(rest)
                    action = line.strip().lower()
                    if action in (b"c", b"cancel"):
                        raise RecordingCancelled("Recording cancelled; no transcription.")
                    if action in (b"", b"s", b"stop"):
                        # Do not convert an already-exited device into a manual stop.
                        if proc.poll() is None:
                            proc.stdin.write(b"q")
                            proc.stdin.flush()
                            requested_stop = True
                        break
                    print("Enter/stop to transcribe; c + Enter to cancel.", file=sys.stderr, flush=True)
                if requested_stop:
                    break
            # q asks FFmpeg to finalize the WAV, unlike killing it. Do not
            # accept audio from a failed process or a stop that never settles.
            if proc.wait(timeout=5) != 0:
                raise VoiceError("Microphone capture failed; no partial transcript returned.")
            with wave.open(str(path), "rb") as capture:
                frames = capture.getnframes()
                if not requested_stop and frames < limit * RATE - RATE // 10:
                    raise VoiceError("Microphone stopped unexpectedly; no partial transcript returned.")
                if capture.getnchannels() != 1 or capture.getsampwidth() != 2 or capture.getframerate() != RATE:
                    raise VoiceError("Invalid captured audio format.")
                if frames < RATE // 10 or frames > limit * RATE:
                    raise VoiceError("Captured audio is empty or outside the recording limit.")
            with path.open("rb") as audio:
                raw = audio.read(MAX_BYTES + 1)
        except (OSError, EOFError, wave.Error, subprocess.SubprocessError):
            raise VoiceError("Could not complete microphone capture; no partial transcript returned.") from None
        finally:
            if proc is not None:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()
                if proc.stdin is not None:
                    try:
                        proc.stdin.close()
                    except OSError:
                        pass
        if on_level is not None:
            on_level(None)
        if on_stage is not None:
            on_stage("recognizing")
        return transcribe(root, raw, language, selected)

def serve(root, port):
    validate_engine(root)
    available = {name for name in MODELS if model_ready(root, name)}
    if not available:
        raise VoiceError("No verified model; run setup first.")
    default = next(name for name in ("sensevoice", "whisper", "turbo") if name in available)
    token = secrets.token_hex(32)
    lock = threading.Lock()
    stopping = threading.Event()
    idle = threading.Event()
    idle.set()

    class Handler(BaseHTTPRequestHandler):
        def setup(self):
            self.request.settimeout(20)
            super().setup()

        def log_message(self, *_):
            pass  # Never record audio, filenames or transcripts.

        def send_payload(self, status, data, content_type):
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Cache-Control", "no-store")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.send_header("Referrer-Policy", "no-referrer")
            self.send_header("X-Frame-Options", "DENY")
            self.send_header("Content-Security-Policy",
                "default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; "
                "connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'")
            self.end_headers()
            self.wfile.write(data)

        def reply(self, status, data):
            self.send_payload(status, json.dumps(data, ensure_ascii=False).encode(), "application/json; charset=utf-8")

        def allowed_host(self):
            return self.headers.get("Host") == f"127.0.0.1:{self.server.server_port}"

        def do_GET(self):
            if not self.allowed_host():
                self.reply(403, {"error": "Invalid host"}); return
            if self.path == "/":
                page = (HERE / "index.html").read_text(encoding="utf-8").replace("SESSION_TOKEN", token)
                page = page.replace("WHISPER_STATE", ("selected" if default == "whisper" else "") if "whisper" in available else "disabled")
                page = page.replace("SENSE_STATE", ("selected" if default == "sensevoice" else "") if "sensevoice" in available else "disabled")
                page = page.replace("TURBO_STATE", ("selected" if default == "turbo" else "") if "turbo" in available else "disabled")
                self.send_payload(200, page.encode(), "text/html; charset=utf-8")
            elif self.path == "/app.js":
                self.send_payload(200, (HERE / "app.js").read_bytes(), "application/javascript; charset=utf-8")
            else:
                self.reply(404, {"error": "Not found"})

        def do_POST(self):
            origin = f"http://127.0.0.1:{self.server.server_port}"
            supplied = self.headers.get("X-VoicePort-Token", "")
            if (not self.allowed_host() or self.headers.get("Origin") != origin
                    or not hmac.compare_digest(supplied, token)):
                self.reply(403, {"error": "Invalid origin or token"}); return
            parts = self.path.split("/")
            if len(parts) != 4 or parts[1] != "transcribe" or parts[2] not in MODELS or parts[3] not in LANGUAGES:
                self.reply(404, {"error": "Not found"}); return
            selected, language = parts[2:]
            if selected not in available:
                self.reply(422, {"error": "Selected model unavailable; no fallback performed."}); return
            try:
                size = int(self.headers.get("Content-Length", "0"))
            except ValueError:
                size = 0
            if not 0 < size <= MAX_BYTES or self.headers.get("Transfer-Encoding"):
                self.reply(413, {"error": "Invalid audio size"}); return
            if not lock.acquire(blocking=False):
                self.reply(409, {"error": "A transcription is already running"}); return
            try:
                raw = self.rfile.read(size)
                if len(raw) != size:
                    raise VoiceError("Incomplete upload.")
                # Only wait for work that may own audio files, never a stalled upload.
                idle.clear()
                try:
                    if stopping.is_set():
                        return
                    result = transcribe(root, raw, language, selected)
                finally:
                    idle.set()
                self.reply(200, result)
            except VoiceError as error:
                self.reply(422, {"error": str(error)})
            except (OSError, socket.timeout):
                self.close_connection = True
            finally:
                lock.release()

    # Raise only once, before unwinding serve_forever. Repeated Ctrl+C must
    # not interrupt any part of shutdown, including the transition to waiting.
    draining = False

    def interrupt(signum, frame):
        nonlocal draining
        if not draining:
            draining = True
            raise KeyboardInterrupt

    class LocalServer(ThreadingHTTPServer):
        def handle_error(self, request, client_address):
            # A client can disconnect during daemon-thread shutdown (including
            # a stalled upload). Never write its traceback from a daemon
            # thread while the interpreter is finalizing, or log request data.
            pass

    with LocalServer(("127.0.0.1", port), Handler) as server:
        previous = signal.signal(signal.SIGINT, interrupt)
        try:
            print(f"VoicePort Linux: http://127.0.0.1:{server.server_port}/", flush=True)
            server.serve_forever()
        finally:
            draining = True
            stopping.set()
            # Wait until the active request has left TemporaryDirectory.
            idle.wait()
            signal.signal(signal.SIGINT, previous)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--assets", type=Path, default=Path.home() / ".cache" / "voiceport-linux")
    commands = parser.add_subparsers(dest="command", required=True)
    install = commands.add_parser("setup", help="Download and verify pinned public engine and model")
    install.add_argument("--model", choices=[*MODELS, "all"], default="sensevoice",
                         help="sensevoice: Alibaba/FunASR model license; see README")
    web = commands.add_parser("serve", help="Launch local browser panel")
    web.add_argument("--port", type=int, default=8765)
    cli = commands.add_parser("transcribe", help="Recognize one local audio file")
    cli.add_argument("audio", type=Path)
    cli.add_argument("--language", choices=sorted(LANGUAGES), default="auto")
    cli.add_argument("--model", choices=MODELS, default="sensevoice")
    sources = commands.add_parser("devices", help="List local audio input device identifiers without recording")
    sources.add_argument("--backend", choices=["pulse", "alsa"], default="pulse")
    sources.add_argument("--include-monitors", action="store_true", help="Include Pulse output monitor sources")
    mic = commands.add_parser("record", help="Record a fixed or interactive take from a Linux audio device and transcribe locally")
    mic.add_argument("--backend", choices=["pulse", "alsa"], default="pulse")
    mic.add_argument("--device", default="default", help="PulseAudio/PipeWire Pulse or ALSA input device")
    duration = mic.add_mutually_exclusive_group(required=True)
    duration.add_argument("--seconds", type=int)
    duration.add_argument("--interactive", action="store_true", help="Enter to stop, c + Enter to cancel")
    mic.add_argument("--language", choices=sorted(LANGUAGES), default="auto")
    mic.add_argument("--model", choices=MODELS, default="sensevoice")
    desktop = commands.add_parser("desktop", help="Launch a native Linux dictation panel (requires Tk)")
    desktop.add_argument("--backend", choices=["pulse", "alsa"], default="pulse")
    desktop.add_argument("--device", default="default")
    desktop.add_argument("--language", choices=sorted(LANGUAGES), default="auto")
    desktop.add_argument("--model", choices=MODELS, default="sensevoice")
    args = parser.parse_args()
    root = args.assets.expanduser().resolve()
    try:
        if args.command == "setup":
            setup(root, args.model)
            print("Verified:", args.model)
        elif args.command == "serve":
            serve(root, args.port)
        elif args.command == "desktop":
            try:
                from desktop import launch
            except ImportError:
                raise VoiceError("Install Python Tk (python3-tk) for the native desktop panel.") from None
            launch(root, args.backend, args.device, args.language, args.model)
        elif args.command == "devices":
            print(json.dumps(list_inputs(args.backend, args.include_monitors), ensure_ascii=False))
        elif args.command == "record":
            if args.interactive:
                result = record_interactive(root, args.backend, args.device, args.language, args.model)
            else:
                result = record(root, args.backend, args.device, args.seconds, args.language, args.model)
            print(json.dumps(result, ensure_ascii=False))
        else:
            with args.audio.open("rb") as source:
                raw = source.read(MAX_BYTES + 1)
            print(json.dumps(transcribe(root, raw, args.language, args.model), ensure_ascii=False))
    except RecordingCancelled as error:
        print(f"VoicePort: {error}", file=sys.stderr)
        return 130
    except (VoiceError, OSError, subprocess.SubprocessError, tarfile.TarError) as error:
        print(f"VoicePort: {error}", file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        return 130
    return 0


if __name__ == "__main__":
    sys.modules["voiceport"] = sys.modules[__name__]
    raise SystemExit(main())
