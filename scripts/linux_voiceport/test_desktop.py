"""Native Tk panel smoke with actual FFmpeg and ASR under a virtual display."""
import argparse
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--assets", type=Path, required=True)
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
            time.sleep(4)
            panel.stop_button.invoke()
            wait(window, lambda: panel.state == "idle")
            assert recognize.call_count == 1
            assert "please save the testing record and check the version" in panel.text().lower(), panel.text()
            edited = panel.text() + " [reviewed]"
            panel.result.insert("end-1c", " [reviewed]")
            window.update()
            panel.copy_button.invoke()
            assert window.clipboard_get() == edited
            # A failed/rejected capture preserves prior text but does not report a new success.
            with patch.object(voiceport, "validate", side_effect=voiceport.VoiceError("Test missing model")):
                panel.start_button.invoke()
                wait(window, lambda: panel.state == "idle")
            assert recognize.call_count == 1 and panel.text() == edited
            assert "未转写成功" in panel.status.get()
            panel.clear_button.invoke()
            assert not panel.text() and panel.copy_button.instate(["disabled"])
            panel.start_button.invoke()
            wait(window, lambda: panel.state == "capturing")
            panel.close()
            wait(window, lambda: panel.worker is None)
            assert recognize.call_count == 1
            assert not list(Path(directory).glob("voiceport-linux-*"))
            print("Native Tk UI: start/cancel/restart/real ASR/edit/copy/failure recovery/close cleanup passed", flush=True)
        finally:
            panel.shutdown()
            try:
                window.destroy()
            except tk.TclError:
                pass


if __name__ == "__main__":
    main()
