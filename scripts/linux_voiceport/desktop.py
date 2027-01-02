"""A local Linux desktop dictation panel; no HTTP service or global hooks."""
import os
import queue
import threading
import time
import tkinter as tk
from tkinter import ttk

import voiceport


class DictationPanel:
    def __init__(self, window, assets, backend="pulse", device="default", language="auto", model="sensevoice"):
        self.window = window
        self.assets = assets
        self.events = queue.SimpleQueue()
        self.worker = self.writer = None
        self.state = "idle"
        self.closing = self.discard = False
        self.started = None
        window.title("VoicePort · Linux")
        window.minsize(470, 340)
        window.protocol("WM_DELETE_WINDOW", self.close)
        frame = ttk.Frame(window, padding=16)
        frame.pack(fill="both", expand=True)
        ttk.Label(frame, text="VoicePort 本地听写", font=("TkDefaultFont", 16, "bold")).pack(anchor="w")
        ttk.Label(frame, text="本机模型 · 无需浏览器 · 不自动粘贴").pack(anchor="w", pady=(2, 12))
        options = ttk.Frame(frame)
        options.pack(fill="x")
        self.backend = tk.StringVar(value=backend)
        self.device = tk.StringVar(value=device)
        self.language = tk.StringVar(value=language)
        self.model = tk.StringVar(value=model)
        self.selectors = []
        for title, variable, choices in (
            ("音频后端", self.backend, ("pulse", "alsa")),
            ("设备标识", self.device, None),
            ("模型", self.model, tuple(voiceport.MODELS)),
            ("语言", self.language, ("auto", "zh", "en")),
        ):
            row = ttk.Frame(options)
            row.pack(fill="x", pady=2)
            ttk.Label(row, text=title, width=9).pack(side="left")
            field = (ttk.Combobox(row, textvariable=variable, values=choices, state="readonly")
                     if choices is not None else ttk.Entry(row, textvariable=variable))
            field.pack(side="left", fill="x", expand=True)
            self.selectors.append((field, choices))
        actions = ttk.Frame(frame)
        actions.pack(fill="x", pady=10)
        self.start_button = ttk.Button(actions, text="开始录音", command=self.start)
        self.stop_button = ttk.Button(actions, text="停止并转写", command=self.stop)
        self.cancel_button = ttk.Button(actions, text="取消录音", command=self.cancel)
        for button in (self.start_button, self.stop_button, self.cancel_button):
            button.pack(side="left", padx=(0, 5))
        self.timer = tk.StringVar(value="00:00")
        ttk.Label(actions, textvariable=self.timer).pack(side="right")
        self.result = tk.Text(frame, height=6, wrap="word", undo=True)
        self.result.pack(fill="both", expand=True)
        bottom = ttk.Frame(frame)
        bottom.pack(fill="x", pady=(8, 0))
        self.copy_button = ttk.Button(bottom, text="复制全文", command=self.copy)
        self.copy_button.pack(side="left")
        self.clear_button = ttk.Button(bottom, text="清空", command=self.clear)
        self.clear_button.pack(side="left", padx=6)
        self.status = tk.StringVar(value="就绪 · 选择已安装模型和本机输入源")
        ttk.Label(frame, textvariable=self.status, wraplength=440).pack(anchor="w", pady=(10, 0))
        self.result.bind("<<Modified>>", self.modified)
        self.controls()
        window.after(80, self.poll)

    def text(self):
        return self.result.get("1.0", "end-1c")

    def modified(self, _event):
        if self.result.edit_modified():
            self.result.edit_modified(False)
            self.controls()

    def controls(self):
        idle = self.state == "idle" and not self.closing
        capturing = self.state == "capturing" and not self.closing
        self.start_button.configure(state="normal" if idle else "disabled")
        self.stop_button.configure(state="normal" if capturing else "disabled")
        self.cancel_button.configure(state="normal" if capturing else "disabled")
        for widget, choices in self.selectors:
            widget.configure(state=("readonly" if choices else "normal") if idle else "disabled")
        self.result.configure(state="normal" if idle else "disabled")
        copyable = idle and bool(self.text().strip())
        for button in (self.copy_button, self.clear_button):
            button.configure(state="normal" if copyable else "disabled")

    def start(self):
        if self.state != "idle" or self.closing:
            return
        device = self.device.get().strip()
        if not device:
            self.status.set("请选择有效的录音设备")
            return
        args = (self.assets, self.backend.get(), device, self.language.get(), self.model.get())
        reader_fd, writer_fd = os.pipe()
        reader = os.fdopen(reader_fd, "rb", buffering=0)
        self.writer = os.fdopen(writer_fd, "wb", buffering=0)
        self.state = "starting"
        self.discard = False
        self.started = None
        self.timer.set("00:00")
        self.status.set("正在校验本机模型和启动录音…")
        self.controls()

        def work():
            try:
                with reader:
                    data = voiceport.record_interactive(*args, commands=reader,
                        on_stage=lambda stage: self.events.put(("stage", stage)))
                outcome = ("success", data)
            except voiceport.RecordingCancelled:
                outcome = ("cancelled", None)
            except voiceport.VoiceError as error:
                outcome = ("error", str(error))
            except Exception:
                outcome = ("error", "录音或本机识别失败，请检查设备和模型。")
            self.events.put(("done", outcome))

        self.worker = threading.Thread(target=work, name="voiceport-native-capture")
        self.worker.start()

    def send_control(self, command):
        if self.writer is not None:
            try:
                self.writer.write(command)
            except (OSError, ValueError):
                pass  # Worker is already settling; its done event is authoritative.

    def stop(self):
        if self.state != "capturing":
            return
        self.state = "stopping"
        self.status.set("正在停止录音…")
        self.controls()
        self.send_control(b"\n")

    def cancel(self):
        if self.state != "capturing":
            return
        self.discard = True
        self.state = "stopping"
        self.status.set("正在取消录音…")
        self.controls()
        self.send_control(b"c\n")

    def close(self):
        if self.state == "idle":
            self.window.destroy()
            return
        self.closing = self.discard = True
        if self.state in ("starting", "capturing"):
            self.send_control(b"c\n")
        self.status.set("正在结束本轮并清理音频…")
        self.controls()

    def settle(self, outcome):
        kind, data = outcome
        self.worker.join()
        self.worker = None
        self.writer.close()
        self.writer = None
        self.state = "idle"
        if self.closing:
            self.window.destroy()
            return
        if self.discard or kind == "cancelled":
            self.status.set("已取消本轮，未保留新结果")
        elif kind == "error":
            self.status.set("未转写成功（保留上一条结果）： " + data)
        else:
            self.result.configure(state="normal")
            self.result.delete("1.0", "end")
            self.result.insert("1.0", data["text"])
            self.status.set(f'完成 · {data["duration_s"]} 秒录音 · {data["model"]}')
        self.started = None
        self.controls()

    def poll(self):
        while True:
            try:
                kind, payload = self.events.get_nowait()
            except queue.Empty:
                break
            if kind == "done":
                self.settle(payload)
                if self.closing:
                    return
            elif payload == "capturing" and self.state == "starting" and not self.closing:
                self.state = "capturing"
                self.started = time.monotonic()
                self.status.set("正在录音…")
                self.controls()
            elif payload == "recognizing":
                self.state = "recognizing"
                if not self.closing:
                    self.status.set("正在本地转写…")
                self.controls()
        if self.started is not None and self.state == "capturing":
            elapsed = min(voiceport.MAX_SECONDS, int(time.monotonic() - self.started))
            self.timer.set(f"{elapsed // 60:02d}:{elapsed % 60:02d}")
        self.window.after(80, self.poll)

    def copy(self):
        if self.state != "idle" or not self.text().strip():
            return
        try:
            self.window.clipboard_clear()
            self.window.clipboard_append(self.text())
            self.status.set("已复制全文")
        except tk.TclError:
            self.status.set("无法访问剪贴板，请手动复制")

    def clear(self):
        if self.state == "idle":
            self.result.delete("1.0", "end")
            self.controls()
            self.status.set("已清空")

    def shutdown(self):
        # Even an exceptional window exit must not strand a capture worker.
        if self.worker is not None:
            self.send_control(b"c\n")
            self.worker.join()
        if self.writer is not None:
            self.writer.close()
            self.writer = None


def launch(assets, backend, device, language, model):
    try:
        window = tk.Tk()
    except tk.TclError:
        raise voiceport.VoiceError("No accessible Linux desktop display. Use record --interactive or serve.") from None
    panel = DictationPanel(window, assets, backend, device, language, model)
    try:
        window.mainloop()
    finally:
        panel.shutdown()
