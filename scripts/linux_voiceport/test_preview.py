"""Real local-engine smoke. Requires setup, FFmpeg with flite, Chromium and Playwright."""
import argparse
import contextlib
import json
import re
from pathlib import Path
import subprocess
import sys
import tempfile
import urllib.request
import urllib.error
import wave

from playwright.sync_api import sync_playwright, expect
from voiceport import parse_result

HERE = Path(__file__).resolve().parent
REFERENCE = "please save the testing record and check the version"

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--assets", type=Path, required=True)
    parser.add_argument("--chromium", default="/usr/bin/chromium")
    parser.add_argument("--chinese-wav", type=Path, help="Optional Chinese fixture for real-language smoke")
    args = parser.parse_args()
    assert parse_result(b'{"text":"valid","tokens":["\xe5\x96"]}')["text"] == "valid"
    try:
        parse_result(b'{"text":"invalid\xe5\x96","tokens":[]}')
    except ValueError:
        pass
    else:
        raise AssertionError("Malformed final UTF-8 accepted")
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        spoken = root / "spoken.wav"
        silence = root / "silence.wav"
        long = root / "long.wav"
        subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i",
            "flite=text='Please save the testing record and check the version':voice=slt",
            "-ar", "16000", "-ac", "1", str(spoken)], check=True)
        for path, seconds in [(silence, 2), (long, 31)]:
            with wave.open(str(path), "wb") as wav:
                wav.setparams((1, 2, 16000, 0, "NONE", ""))
                wav.writeframes(b"\0\0" * 16000 * seconds)
        base = [sys.executable, str(HERE / "voiceport.py"), "--assets", str(args.assets.resolve())]
        cli = subprocess.run(base + ["transcribe", str(spoken), "--language", "en", "--model", "whisper"],
                             capture_output=True, text=True, check=True)
        assert REFERENCE in json.loads(cli.stdout)["text"].lower(), cli.stdout
        for path, message in [(silence, "No audible"), (long, "exceeds 30 seconds")]:
            cli = subprocess.run(base + ["transcribe", str(path), "--model", "whisper"], capture_output=True, text=True)
            assert cli.returncode != 0 and not cli.stdout and message in cli.stderr, cli
        print("CLI real ASR + silence and overlength rejected", flush=True)
        if args.chinese_wav:
            zh = subprocess.run(base + ["transcribe", str(args.chinese_wav.resolve()), "--language", "zh", "--model", "sensevoice"],
                                capture_output=True, text=True, check=True)
            data = json.loads(zh.stdout)
            assert "测试记录" in data["text"] and data["lang"] == "zh" and data["model"] == "orca:sensevoice", zh.stdout
            print("Chinese real ASR (wiring, not accuracy):", data["text"], flush=True)
        server = subprocess.Popen(base + ["serve", "--port", "0"], stdout=subprocess.PIPE,
                                  text=True)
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
                    f"--use-file-for-fake-audio-capture={mic_input}%noloop"])
                context = browser.new_context(permissions=["microphone", "clipboard-read", "clipboard-write"], viewport={"width":1000,"height":820})
                page = context.new_page()
                page.goto(url)
                token = page.locator('meta[name="voiceport-token"]').get_attribute("content")
                denied("https://unrelated.example", token)
                if args.chinese_wav:
                    assert page.locator("#model").input_value() == "sensevoice"
                page.locator("#model").select_option("whisper")
                page.locator("#language").select_option("en")
                page.locator("#file").set_input_files(str(spoken))
                page.locator("#transcribe").click()
                expect(page.locator("#status")).to_have_text(re.compile(r"^完成"), timeout=45000)
                file_text = page.locator("#result").input_value()
                assert REFERENCE in file_text.lower(), file_text
                page.locator("#copy").click()
                expect(page.locator("#status")).to_have_text("已复制全文")
                assert page.evaluate("navigator.clipboard.readText()") == file_text
                page.locator("#clear").click()
                assert page.locator("#result").input_value() == ""
                print("Browser real file ASR, clipboard and clear passed", flush=True)
                if args.chinese_wav:
                    page.locator("#model").select_option("sensevoice")
                    page.locator("#language").select_option("zh")
                    page.locator("#file").set_input_files(str(args.chinese_wav.resolve()))
                    page.locator("#transcribe").click()
                    expect(page.locator("#status")).to_have_text(re.compile(r"^完成.*orca:sensevoice"), timeout=45000)
                    assert "测试记录" in page.locator("#result").input_value()
                    print("Browser SenseVoice file ASR and model identity passed", flush=True)
                page.locator("#record").click()
                expect(page.locator("#status")).to_have_text("正在录音…", timeout=10000)
                page.wait_for_timeout(6500 if args.chinese_wav else 4000)
                page.locator("#stop").click()
                expect(page.locator("#status")).to_have_text(re.compile(r"^完成"), timeout=45000)
                mic_text = page.locator("#result").input_value()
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
                browser.close()
        finally:
            server.terminate()
            with contextlib.suppress(subprocess.TimeoutExpired):
                server.wait(timeout=5)
            if server.poll() is None:
                server.kill()

if __name__ == "__main__":
    main()
