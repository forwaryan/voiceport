"""A local Linux desktop dictation panel; no HTTP service or global hooks."""
import os
import queue
import threading
import time
import tkinter as tk
from tkinter import ttk, filedialog, font
from pathlib import Path

import voiceport

MODEL_LABELS = {"sensevoice": "SenseVoice · 中文推荐", "whisper": "Whisper Tiny · 轻量", "turbo": "Whisper Turbo · 大模型"}
LANGUAGE_LABELS = {"auto": "自动检测", "zh": "中文", "en": "英语"}
BACKEND_LABELS = {"pulse": "PulseAudio / PipeWire", "alsa": "ALSA"}

class DictationPanel:
    def __init__(self, window, assets, backend="pulse", device="default", language="auto", model="sensevoice"):
        self.window = window
        self.assets = assets
        self.events = queue.SimpleQueue()
        self.worker = self.writer = None
        self.state = "idle"
        self.closing = self.discard = False
        self.started = None
        self.level = None
        self.original = ""
        self.last_outcome = "idle"
        self.take_kind = "recording"
        self.source_checking = False
        window.title("VoicePort · Linux")
        window.geometry("940x650")
        window.minsize(760, 540)
        window.protocol("WM_DELETE_WINDOW", self.close)
        window.configure(background="#eff3f8")
        family = font.nametofont("TkDefaultFont").actual("family")
        fixed = font.nametofont("TkFixedFont").actual("family")
        style = ttk.Style(window)
        style.theme_use("clam")
        style.configure("TFrame", background="#eff3f8")
        style.configure("TLabel", background="#eff3f8", foreground="#182334", font=(family, 10))
        style.configure("Title.TLabel", font=(family, 22, "bold"), foreground="#172337")
        style.configure("Section.TLabel", font=(family, 12, "bold"), foreground="#172337")
        style.configure("Muted.TLabel", foreground="#65778b", font=(family, 10))
        style.configure("Card.TFrame", background="#ffffff", relief="flat")
        style.configure("Card.TLabel", background="#ffffff", foreground="#182334")
        style.configure("CardMuted.TLabel", background="#ffffff", foreground="#65778b")
        style.configure("Status.TLabel", background="#ffffff", foreground="#182334", font=(family, 13, "bold"))
        style.configure("Timer.TLabel", background="#ffffff", foreground="#182334", font=(fixed, 22, "bold"))
        style.configure("TButton", padding=(10, 8), background="#e4eaf2", foreground="#182334", borderwidth=0)
        style.map("TButton", background=[("disabled", "#eef1f5"), ("active", "#d6e1ef")],
                  foreground=[("disabled", "#9ba8b7")])
        style.configure("Primary.TButton", background="#0878ee", foreground="#ffffff", font=(family, 10, "bold"))
        style.map("Primary.TButton", background=[("disabled", "#cddbef"), ("active", "#0868d0")],
                  foreground=[("disabled", "#ffffff")])
        style.configure("Danger.TButton", background="#ffe7e8", foreground="#ac2332")
        style.map("Danger.TButton", background=[("disabled", "#eef1f5"), ("active", "#ffd9dc")])
        style.configure("Nav.TButton", anchor="w", padding=(12, 9))
        style.configure("NavActive.TButton", anchor="w", padding=(12, 9), background="#dceaff", foreground="#0759b5",
                        font=(family, 10, "bold"))
        style.configure("TCombobox", padding=5, fieldbackground="#ffffff", background="#e8eff7",
                        bordercolor="#ccd8e6", lightcolor="#ccd8e6", darkcolor="#ccd8e6",
                        arrowcolor="#52667b", foreground="#182334")
        style.map("TCombobox", fieldbackground=[("disabled", "#f1f4f8"), ("readonly", "#ffffff")],
                  foreground=[("disabled", "#9ba8b7"), ("readonly", "#182334")],
                  selectbackground=[("readonly", "#e4eefb")], selectforeground=[("readonly", "#182334")])
        style.configure("TEntry", padding=5)
        style.configure("Vertical.TScrollbar", troughcolor="#f1f5f9", background="#cbd8e6",
                        bordercolor="#f1f5f9", arrowcolor="#637991", lightcolor="#cbd8e6", darkcolor="#cbd8e6",
                        width=12)

        shell = ttk.Frame(window, padding=14)
        shell.pack(fill="both", expand=True)
        rail = ttk.Frame(shell, width=190)
        rail.pack(side="left", fill="y", padx=(0, 14))
        rail.pack_propagate(False)
        brand = ttk.Frame(rail)
        brand.pack(fill="x", pady=(4, 22))
        icon = tk.Canvas(brand, width=40, height=40, bg="#eff3f8", highlightthickness=0)
        icon.pack(side="left", padx=(0, 8))
        icon.create_oval(2, 2, 38, 38, fill="#0878ee", outline="")
        for index, height in enumerate((10, 19, 26, 15, 8)):
            x = 10 + index * 5
            icon.create_line(x, 20-height/2, x, 20+height/2, fill="#ffffff", width=2, capstyle=tk.ROUND)
        ttk.Label(brand, text="VoicePort", font=(family, 15, "bold")).pack(side="left")
        ttk.Label(rail, text="工作", style="Muted.TLabel").pack(anchor="w", padx=9, pady=(0, 5))
        self.result_nav = ttk.Button(rail, text="听写结果", style="NavActive.TButton",
                                     command=lambda: self.show_page("result"))
        self.result_nav.pack(fill="x")
        ttk.Label(rail, text="配置", style="Muted.TLabel").pack(anchor="w", padx=9, pady=(22, 5))
        self.source_nav = ttk.Button(rail, text="转写来源", style="Nav.TButton",
                                     command=lambda: self.show_page("source"))
        self.source_nav.pack(fill="x")
        ttk.Label(rail, text="本地离线 · Linux", style="Muted.TLabel").pack(side="bottom", anchor="w", padx=9, pady=9)
        ttk.Label(rail, text="不上传录音\n不自动粘贴", style="Muted.TLabel", justify="left").pack(side="bottom", anchor="w", padx=9)

        surface = ttk.Frame(shell)
        surface.pack(side="left", fill="both", expand=True)
        surface.columnconfigure(0, weight=1)
        surface.rowconfigure(0, weight=1)
        self.pages = {
            "result": ttk.Frame(surface, padding=(12, 8)),
            "source": ttk.Frame(surface, padding=(12, 8)),
        }
        for page in self.pages.values():
            page.grid(row=0, column=0, sticky="nsew")
        frame = self.pages["result"]
        header = ttk.Frame(frame)
        header.pack(fill="x")
        ttk.Label(header, text="听写结果", style="Title.TLabel").pack(side="left")
        self.file_button = ttk.Button(header, text="转写音频文件…", command=self.choose_file)
        self.file_button.pack(side="right")
        self.backend = tk.StringVar(value=backend)
        self.device = tk.StringVar(value=device)
        self.language = tk.StringVar(value=language)
        self.model = tk.StringVar(value=model)
        self.summary = tk.StringVar()
        ttk.Label(frame, textvariable=self.summary, style="Muted.TLabel").pack(anchor="w", pady=(4, 12))
        card = ttk.Frame(frame, padding=(16, 14), style="Card.TFrame")
        card.pack(fill="x")
        status_line = ttk.Frame(card, style="Card.TFrame")
        status_line.pack(fill="x")
        self.indicator = tk.Canvas(status_line, width=22, height=22, bg="#ffffff", highlightthickness=0)
        self.indicator.pack(side="left", padx=(0, 8))
        self.dot = self.indicator.create_oval(5, 5, 17, 17, fill="#8796a8", outline="")
        self.state_text = tk.StringVar(value="准备就绪")
        ttk.Label(status_line, textvariable=self.state_text, style="Status.TLabel").pack(side="left")
        self.timer = tk.StringVar(value="00:00")
        ttk.Label(status_line, textvariable=self.timer, style="Timer.TLabel").pack(side="right")
        self.meter = tk.Canvas(status_line, width=65, height=25, bg="#ffffff", highlightthickness=0)
        self.meter.pack(side="right", padx=(8, 12))
        self.bars = []
        for index in range(8):
            x, height = 3 + index * 8, 7 + index * 2
            self.bars.append(self.meter.create_rectangle(x, 22-height, x+5, 22, fill="#d9e3ec", outline=""))
        self.meter_note = tk.StringVar(value="音量")
        ttk.Label(status_line, textvariable=self.meter_note, style="CardMuted.TLabel").pack(side="right")
        self.status = tk.StringVar(value="就绪 · 选择已安装模型和本机输入源")
        ttk.Label(card, textvariable=self.status, style="CardMuted.TLabel", wraplength=480).pack(anchor="w", pady=(7, 3))
        self.progress = ttk.Progressbar(card, mode="indeterminate", length=200)
        actions = ttk.Frame(card, style="Card.TFrame")
        actions.pack(fill="x", pady=(10, 0))
        self.start_button = ttk.Button(actions, text="开始听写", command=self.start, style="Primary.TButton")
        self.stop_button = ttk.Button(actions, text="停止并转写", command=self.stop, style="Primary.TButton")
        self.cancel_button = ttk.Button(actions, text="取消听写", command=self.cancel, style="Danger.TButton")
        for button in (self.start_button, self.stop_button, self.cancel_button):
            button.pack(side="left", padx=(0, 6))
        ttk.Label(actions, text="Ctrl+Shift+Space", style="CardMuted.TLabel").pack(side="right")
        result_header = ttk.Frame(frame)
        result_header.pack(fill="x", pady=(18, 6))
        ttk.Label(result_header, text="本轮转写正文", style="Section.TLabel").pack(side="left")
        self.copy_button = ttk.Button(result_header, text="复制正文", command=self.copy)
        self.copy_button.pack(side="right")
        self.original_button = ttk.Button(result_header, text="复制原文", command=self.copy_original)
        self.original_button.pack(side="right", padx=6)
        editor = ttk.Frame(frame, style="Card.TFrame", padding=1)
        editor.pack(fill="both", expand=True)
        self.result = tk.Text(editor, height=7, wrap="word", undo=True, font=(family, 12),
                              background="#ffffff", foreground="#172337",
                              padx=14, pady=12, relief="flat", borderwidth=0, highlightthickness=0,
                              insertbackground="#0878ee", selectbackground="#c5dfff")
        scrollbar = ttk.Scrollbar(editor, orient="vertical", command=self.result.yview)
        self.result.configure(yscrollcommand=scrollbar.set)
        scrollbar.pack(side="right", fill="y")
        self.result.pack(side="left", fill="both", expand=True)
        footer = ttk.Frame(frame)
        footer.pack(fill="x", pady=(8, 0))
        self.count = tk.StringVar(value="0 字符")
        ttk.Label(footer, textvariable=self.count, style="Muted.TLabel").pack(side="left")
        self.clear_button = ttk.Button(footer, text="清空", command=self.clear)
        self.clear_button.pack(side="right")
        self.restore_button = ttk.Button(footer, text="恢复识别原文", command=self.restore_original)
        self.restore_button.pack(side="right", padx=6)
        ttk.Label(footer, text="可直接编辑 · 不写入其他应用", style="Muted.TLabel").pack(side="left", padx=10)

        source = self.pages["source"]
        ttk.Label(source, text="转写来源", style="Title.TLabel").pack(anchor="w")
        ttk.Label(source, text="使用本机模型识别录音，配置只影响下一轮。", style="Muted.TLabel").pack(anchor="w", pady=(4, 15))
        options = ttk.Frame(source, padding=15, style="Card.TFrame")
        options.pack(fill="x")
        ttk.Label(options, text="音源与模型", style="Status.TLabel").pack(anchor="w", pady=(0, 12))
        self.selectors = []
        for title, variable, choices in (
            ("音频后端", self.backend, BACKEND_LABELS),
            ("设备标识", self.device, None),
            ("本机模型", self.model, MODEL_LABELS),
            ("听写语言", self.language, LANGUAGE_LABELS),
        ):
            row = ttk.Frame(options, style="Card.TFrame")
            row.pack(fill="x", pady=4)
            ttk.Label(row, text=title, width=12, style="Card.TLabel").pack(side="left")
            if choices:
                visible = tk.StringVar(value=choices.get(variable.get(), variable.get()))
                reverse = {label: value for value, label in choices.items()}
                field = ttk.Combobox(row, textvariable=visible, values=tuple(choices.values()), state="readonly")
                field.bind("<<ComboboxSelected>>", lambda _event, actual=variable, label=visible, mapping=reverse:
                           actual.set(mapping[label.get()]))
                variable.trace_add("write", lambda *_, actual=variable, label=visible, mapping=choices:
                                   label.set(mapping.get(actual.get(), actual.get())))
            else:
                field = ttk.Combobox(row, textvariable=variable, state="normal")
            field.pack(side="left", fill="x", expand=True)
            if variable is self.device:
                self.device_field = field
            self.selectors.append((field, choices))
            variable.trace_add("write", lambda *_: self.update_summary())
        source_actions = ttk.Frame(options, style="Card.TFrame")
        source_actions.pack(fill="x", pady=(12, 5))
        self.refresh_button = ttk.Button(source_actions, text="刷新可用音源与模型", command=self.refresh_sources)
        self.refresh_button.pack(side="left")
        ttk.Button(source_actions, text="返回听写结果", command=lambda: self.show_page("result")).pack(side="right")
        self.source_status = tk.StringVar(value="点击刷新可检查本机模型与可访问输入；也可直接填写设备标识。")
        ttk.Label(options, textvariable=self.source_status, style="CardMuted.TLabel", wraplength=480).pack(anchor="w", pady=6)
        ttk.Label(source, text="SenseVoice · 中文优先   |   Whisper Tiny · 轻量   |   Turbo · 更大模型",
                  style="Muted.TLabel", wraplength=480).pack(anchor="w", pady=14)
        self.result.bind("<<Modified>>", self.modified)
        window.bind("<Control-Shift-space>", self.local_toggle)
        window.bind("<Escape>", lambda _: self.cancel())
        self.update_summary()
        self.show_page("result")
        self.controls()
        window.after(80, self.poll)

    def show_page(self, name):
        self.pages[name].tkraise()
        self.result_nav.configure(style="NavActive.TButton" if name == "result" else "Nav.TButton")
        self.source_nav.configure(style="NavActive.TButton" if name == "source" else "Nav.TButton")

    def update_summary(self):
        self.summary.set(f'下轮来源：{MODEL_LABELS.get(self.model.get(), self.model.get())} · '
                         f'{LANGUAGE_LABELS.get(self.language.get(), self.language.get())} · {self.device.get()} · 本地离线')

    def local_toggle(self, _event):
        if self.state == "idle":
            self.show_page("result")
            self.start()
        elif self.state == "capturing":
            self.stop()
        return "break"

    def refresh_sources(self):
        if self.source_checking or self.state != "idle":
            return
        self.source_checking = True
        self.source_status.set("正在后台检查音源与模型…")
        backend = self.backend.get()
        self.controls()
        def check():
            try:
                inputs = voiceport.list_inputs(backend)["inputs"]
                input_note = f"{len(inputs)} 个输入源"
            except voiceport.VoiceError as error:
                inputs, input_note = [], str(error)
            try:
                voiceport.validate_engine(self.assets)
                available = [name for name in voiceport.MODELS if voiceport.model_ready(self.assets, name)]
                model_note = "已校验模型：" + ("、".join(MODEL_LABELS[name] for name in available) or "暂无可用模型")
            except voiceport.VoiceError as error:
                model_note = str(error)
            self.events.put(("sources", (backend, inputs, input_note + " · " + model_note)))
        threading.Thread(target=check, daemon=True, name="voiceport-source-check").start()

    def text(self):
        return self.result.get("1.0", "end-1c")

    def modified(self, _event):
        if self.result.edit_modified():
            self.result.edit_modified(False)
            self.controls()

    def draw_level(self, level):
        self.level = level
        active = 0 if level is None else min(8, int(level * 8 + 0.5))
        for index, bar in enumerate(self.bars):
            color = "#d9e3ec" if index >= active else "#1e9c67" if index < 6 else "#e09a2c"
            self.meter.itemconfigure(bar, fill=color)
        self.meter_note.set("等待音频" if level is None and self.state == "capturing" else "输入音量")

    def controls(self):
        idle = self.state == "idle" and not self.closing
        capturing = self.state == "capturing" and not self.closing
        self.start_button.configure(state="normal" if idle and not self.source_checking else "disabled")
        self.file_button.configure(state="normal" if idle and not self.source_checking else "disabled")
        self.stop_button.configure(state="normal" if capturing else "disabled")
        self.cancel_button.configure(state="normal" if capturing else "disabled")
        self.refresh_button.configure(state="normal" if idle and not self.source_checking else "disabled")
        for widget, choices in self.selectors:
            widget.configure(state=("readonly" if choices else "normal") if idle else "disabled")
        self.result.configure(state="normal" if idle else "disabled")
        copyable = idle and bool(self.text().strip())
        for button in (self.copy_button, self.clear_button):
            button.configure(state="normal" if copyable else "disabled")
        for button in (self.original_button, self.restore_button):
            button.configure(state="normal" if idle and self.original else "disabled")
        self.count.set(f"{len(self.text())} 字符")
        title, color = {
            "idle": ("准备就绪", "#8796a8"),
            "starting": ("正在准备录音", "#0878ee"),
            "capturing": ("正在录音", "#e63d48"),
            "stopping": ("正在结束录音", "#f59e0b"),
            "recognizing": ("正在本地转写", "#0878ee"),
        }[self.state]
        if idle:
            if self.last_outcome == "success":
                title, color = "本轮转写完成", "#1e9c67"
            elif self.last_outcome == "failed":
                title, color = "未转写成功", "#be3b47"
            elif self.last_outcome == "cancelled":
                title, color = "本轮已取消", "#8796a8"
        self.state_text.set(title)
        self.indicator.itemconfigure(self.dot, fill=color)
        if not capturing:
            self.draw_level(None)
        if self.state in ("starting", "stopping", "recognizing"):
            if not self.progress.winfo_manager():
                self.progress.pack(fill="x", pady=(6, 0))
                self.progress.start(12)
        elif self.progress.winfo_manager():
            self.progress.stop()
            self.progress.pack_forget()

    def choose_file(self):
        if self.state != "idle" or self.closing or self.source_checking:
            return
        name = filedialog.askopenfilename(parent=self.window, title="转写音频文件",
                  filetypes=[("音频文件", "*.wav *.mp3 *.m4a *.webm *.ogg"), ("所有文件", "*")])
        if name:
            self.transcribe_file(Path(name))

    def transcribe_file(self, path):
        if self.state != "idle" or self.closing or self.source_checking:
            return
        language, model = self.language.get(), self.model.get()
        self.state, self.discard = "recognizing", False
        self.take_kind = "file"
        self.started = None
        self.timer.set("00:00")
        self.status.set("正在本地转写音频文件…")
        self.controls()
        def work():
            try:
                with path.open("rb") as source:
                    raw = source.read(voiceport.MAX_BYTES + 1)
                outcome = ("success", voiceport.transcribe(self.assets, raw, language, model))
            except voiceport.VoiceError as error:
                outcome = ("error", str(error))
            except (OSError, ValueError):
                outcome = ("error", "无法读取音频文件，请检查格式与权限。")
            except Exception:
                outcome = ("error", "本机识别失败，请检查模型。")
            self.events.put(("done", outcome))
        self.worker = threading.Thread(target=work, name="voiceport-native-file")
        self.worker.start()

    def start(self):
        if self.state != "idle" or self.closing or self.source_checking:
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
        self.take_kind = "recording"
        self.discard = False
        self.started = None
        self.timer.set("00:00")
        self.status.set("正在校验本机模型和启动录音…")
        self.controls()

        def work():
            try:
                with reader:
                    data = voiceport.record_interactive(*args, commands=reader,
                        on_stage=lambda stage: self.events.put(("stage", stage)),
                        on_level=lambda level: self.events.put(("meter", level)))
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
        if self.writer is not None:
            self.writer.close()
            self.writer = None
        self.state = "idle"
        if self.closing:
            self.window.destroy()
            return
        if self.discard or kind == "cancelled":
            self.last_outcome = "cancelled"
            self.status.set("已取消本轮，未保留新结果")
        elif kind == "error":
            self.last_outcome = "failed"
            self.status.set("未转写成功（保留上一条结果）： " + data)
        else:
            self.last_outcome = "success"
            self.original = data["text"]
            self.result.configure(state="normal")
            self.result.delete("1.0", "end")
            self.result.insert("1.0", self.original)
            self.result.edit_reset()
            seconds = round(data["duration_s"])
            self.timer.set(f"{seconds // 60:02d}:{seconds % 60:02d}")
            kind = "文件音频" if self.take_kind == "file" else "录音"
            label = next((MODEL_LABELS[key] for key, values in voiceport.MODELS.items() if values[0] == data["model"]), data["model"])
            self.status.set(f'完成 · {data["duration_s"]:.1f} 秒{kind} · 识别 {data["elapsed_s"]:.1f}s · {label}')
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
            elif kind == "meter" and self.state == "capturing":
                self.draw_level(payload)
            elif kind == "sources":
                backend, inputs, note = payload
                self.source_checking = False
                if backend == self.backend.get():
                    self.device_field.configure(values=tuple(x["device"] for x in inputs))
                    self.source_status.set(note)
                else:
                    self.source_status.set("音频后端已变化，请重新刷新。")
                self.controls()
            elif kind == "stage" and payload == "capturing" and self.state == "starting" and not self.closing:
                self.state = "capturing"
                self.started = time.monotonic()
                self.status.set("正在录音…")
                self.draw_level(None)
                self.controls()
            elif kind == "stage" and payload == "recognizing":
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

    def copy_original(self):
        if self.state == "idle" and self.original:
            try:
                self.window.clipboard_clear()
                self.window.clipboard_append(self.original)
                self.status.set("已复制识别原文")
            except tk.TclError:
                self.status.set("无法访问剪贴板，请手动复制")

    def restore_original(self):
        if self.state == "idle" and self.original:
            self.result.delete("1.0", "end")
            self.result.insert("1.0", self.original)
            self.status.set("已恢复识别原文")
            self.controls()

    def clear(self):
        if self.state == "idle":
            self.original = ""
            self.last_outcome = "idle"
            self.timer.set("00:00")
            self.result.delete("1.0", "end")
            self.result.edit_reset()
            self.status.set("已清空")
            self.controls()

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
