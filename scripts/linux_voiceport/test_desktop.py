"""Native Tk panel smoke with actual FFmpeg and ASR under a virtual display."""
import argparse
import os
import subprocess
import tempfile
import time
import tkinter as tk
from pathlib import Path
from unittest.mock import patch

import voiceport
from desktop import DictationPanel


def wait(window, test, timeout=30):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            window.update()
        except tk.TclError:
            if test():
                return
            raise
        if test():
            return
        time.sleep(0.025)
    raise AssertionError("Native desktop state did not settle")


def screenshot(window, directory, name):
    if directory is None:
        return
    directory.mkdir(parents=True, exist_ok=True)
    window.update()
    display = os.environ["DISPLAY"]
    size = f"{window.winfo_width()}x{window.winfo_height()}"
    origin = f"{display}+{window.winfo_rootx()},{window.winfo_rooty()}"
    subprocess.run(["ffmpeg", "-v", "error", "-f", "x11grab", "-draw_mouse", "0",
                    "-video_size", size, "-i", origin, "-frames:v", "1", "-threads", "1",
                    "-y", str(directory / (name + ".png"))], check=True, timeout=15)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--assets", type=Path, required=True)
    parser.add_argument("--screenshots", type=Path, help="Capture synthetic UI screenshots under Xvfb")
    args = parser.parse_args()
    spoken = "flite=text='Please save the testing record and check the version':voice=slt,apad"
    synthetic = ["-re", "-f", "lavfi", "-i", spoken]
    with tempfile.TemporaryDirectory() as directory, patch.object(tempfile, "tempdir", directory), \
            patch.object(voiceport, "input_device_args", return_value=synthetic), \
            patch.object(voiceport, "transcribe", wraps=voiceport.transcribe) as recognize:
        window = tk.Tk()
        panel = DictationPanel(window, args.assets.resolve(), language="en", model="whisper")
        try:
            window.update()
            panel.source_nav.invoke()
            with patch.object(voiceport, "list_inputs", return_value={"inputs": [
                {"device": "demo-mic", "description": "Synthetic microphone", "default": True, "monitor": False}]}):
                panel.refresh_button.invoke()
                wait(window, lambda: not panel.source_checking)
            assert "demo-mic" in panel.device_field.cget("values")
            assert "Whisper Tiny" in panel.source_status.get()
            screenshot(window, args.screenshots, "sources")
            panel.result_nav.invoke()
            panel.start_button.invoke()
            wait(window, lambda: panel.state == "capturing")
            assert panel.start_button.instate(["disabled"])
            assert panel.copy_button.instate(["disabled"])
            panel.cancel_button.invoke()
            wait(window, lambda: panel.state == "idle")
            assert not recognize.called and not panel.text()
            assert "已取消" in panel.status.get()
            panel.start_button.invoke()
            wait(window, lambda: panel.state == "capturing")
            wait(window, lambda: panel.level is not None and panel.level > 0.1, timeout=4)
            screenshot(window, args.screenshots, "recording")
            wait(window, lambda: panel.started is not None and time.monotonic() - panel.started >= 4)
            panel.stop_button.invoke()
            wait(window, lambda: panel.state == "idle")
            assert recognize.call_count == 1
            assert "please save the testing record and check the version" in panel.text().lower(), panel.text()
            edited = panel.text() + " [reviewed]"
            panel.result.insert("end-1c", " [reviewed]")
            window.update()
            panel.copy_button.invoke()
            assert window.clipboard_get() == edited
            panel.original_button.invoke()
            assert window.clipboard_get() == panel.original and panel.text() == edited
            panel.restore_button.invoke()
            assert panel.text() == panel.original
            panel.result.insert("end-1c", " [reviewed]")
            window.update()
            assert panel.text() == edited
            # A failed/rejected capture preserves prior text but does not report a new success.
            with patch.object(voiceport, "validate", side_effect=voiceport.VoiceError("Test missing model")):
                panel.start_button.invoke()
                wait(window, lambda: panel.state == "idle")
            assert recognize.call_count == 1 and panel.text() == edited
            assert "未转写成功" in panel.status.get()
            file = Path(directory) / "file.wav"
            subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i",
                            "flite=text='Open the final report and save the changes':voice=slt",
                            "-ar", "16000", "-ac", "1", str(file)], check=True)
            panel.transcribe_file(file)
            wait(window, lambda: panel.state == "idle")
            assert recognize.call_count == 2 and "final report" in panel.text().lower(), panel.text()
            assert panel.original == panel.text()
            assert "文件音频" in panel.status.get() and panel.timer.get() != "00:00"
            screenshot(window, args.screenshots, "result")
            panel.clear_button.invoke()
            assert not panel.text() and panel.copy_button.instate(["disabled"])
            panel.start_button.invoke()
            wait(window, lambda: panel.state == "capturing")
            panel.close()
            wait(window, lambda: panel.worker is None)
            assert recognize.call_count == 2
            assert not list(Path(directory).glob("voiceport-linux-*"))
            print("Native Tk UI: sources, start/cancel/restart, real ASR, edit/copy/original, file ASR, recovery and close cleanup passed", flush=True)
        finally:
            panel.shutdown()
            try:
                window.destroy()
            except tk.TclError:
                pass


if __name__ == "__main__":
    main()
