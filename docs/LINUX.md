# VoicePort Linux x86_64 本地听写预览

这是 Linux 独立入口，采用浏览器作为本机听写面板，停止录音后使用 VoicePort 已有的 SenseVoiceSmall（中文推荐，INT8）、Whisper Tiny (INT8) 或可选 Whisper Large v3 Turbo (INT8) 模型识别。无须 ChatGPT 登录或 API Key，不调用 macOS 原生接口。暂不属于 macOS / Windows 正式发行包；主 Rust CLI 的 `transcribe-local` 不变。

## 安装和运行

需要 Python 3.11+、FFmpeg、curl、支持 MediaRecorder 的现代浏览器。推荐 GNU/Linux x86_64；验证环境为 Linux x86_64 云电脑。默认安装 SenseVoiceSmall（约 267 MB，包括引擎），资产固定版本并检查 SHA-256；以后离线转写，不自动下载。SenseVoiceSmall 使用 FunASR 模型开源协议 v1.1，见下方来源。也可单独安装 Whisper Tiny（约 132 MB）或可选安装 Whisper Large v3 Turbo（模型约 1.04 GB，CPU 及内存需求更高）。默认不下载 Turbo。

从仓库根目录执行：

```sh
python3 scripts/linux_voiceport/voiceport.py setup --model sensevoice
# 可选：setup --model whisper、setup --model turbo 或 setup --model all（全部模型）
python3 scripts/linux_voiceport/voiceport.py serve
```

在同一台 Linux 电脑的 Chromium 或 Chrome 中打开 `http://127.0.0.1:8765/`。点「开始录音」并授权麦克风，说完点「停止并转写」。也可选择 WAV、WebM、Ogg、M4A 或 MP3，点击「转写文件」。误录时点「取消录音」，丢弃当前录音并释放麦克风，不发送转写请求。麦克风意外中断时会提示重新录音，而不是将不完整的录音作为成功结果。完成后可编辑结果、复制全文。选择已安装的本地模型，再选择自动、中文或英语；SenseVoice 可用时默认选中，未安装模型不可选，不会自动切换。

页面隐藏时自动停录并转写。前台录音约 179 秒时自动停止，为编码器关闭预留时间。浏览器暂停页面时，停录可能延迟，解码超过 180 秒时明确拒绝，不截断。录音和导入文件按解码后的音频检查 180 秒上限，每次输入最多 16 MiB。超过 30 秒的录音或文件采用与 macOS 一致的低能量窗口切分策略（单段不超过 30 秒）；完整识别所有有声分段后才返回结果，任一有声分段失败时不返回部分文字。超过限制明确报错，不返回截断结果。没有可闻信号、模型未安装或校验失败时明确报错，不切换为云端来源。应用不保存历史、不自动写入其他应用。仅在本机回环地址提供服务，音频临时文件随转写结束清理。

命令行同样可直接转写文件（输出 JSON）：

```sh
python3 scripts/linux_voiceport/voiceport.py transcribe recording.wav --language zh --model sensevoice
```

可在不录音的情况下列出本机输入源（Pulse/PipeWire 需安装 pactl，ALSA 需安装 arecord）：

```sh
python3 scripts/linux_voiceport/voiceport.py devices --backend pulse
python3 scripts/linux_voiceport/voiceport.py devices --backend alsa
```

输出 JSON，包含设备标识、描述和默认源标记。Pulse 默认排除扬声器回环监视源；只有显式 `--include-monitors` 才列出。ALSA 列表不能可靠区分回环源，请在录音前确认设备。将 `device` 标识用作后续 `--device`。没有音频服务时明确报错，不伪造设备。

无需浏览器的固定时长或交互式麦克风录音入口（需要本机 PulseAudio / PipeWire 的 Pulse 兼容服务或 ALSA 设备；尚无系统级快捷键）：

```sh
python3 scripts/linux_voiceport/voiceport.py record --backend pulse --device default --seconds 10 --language zh
# 交互模式：按 Enter 转写；输入 c + Enter 或 Ctrl+C 取消
python3 scripts/linux_voiceport/voiceport.py record --interactive --backend pulse --device default --language zh
# ALSA：显式选择可访问的录音设备，例如 --backend alsa --device default
```

命令直接调用本机 FFmpeg 采集 16kHz 单声道 PCM，到达指定时长后转写，返回 JSON。当前支持 1–180 秒固定时长，或最长 180 秒的交互录音。交互模式的输入关闭、取消或 Ctrl+C 会终止采集并清理临时音频，不启动识别；明确按 Enter 停止才识别，达到最长时限也自动停止并识别。设备意外断开、固定时长未录够、超时均不返回成功的部分听写。云电脑上的合成设备验证不代表实体麦克风已测通。

## 本机桌面面板（开发预览）

在可访问图形桌面的 Linux 上安装 Python Tk（Debian/Ubuntu 包为 `python3-tk`），即可直接打开本机窗口，无需启动浏览器服务：

```sh
python3 scripts/linux_voiceport/voiceport.py desktop --backend pulse --device default --language zh
```

窗口采用与 Mac 工作台相近的「听写结果 / 转写来源」布局；显示本轮录音或识别状态、计时、实际输入音量和正文，提供模型/语言/后端/设备设置、后台音源刷新、开始/停止/取消、文件转写、可编辑正文、复制识别原文和恢复原文。电平条仅根据 FFmpeg 实际采集的最新 PCM 计算约 100ms RMS，静音为零，未收到新音频时显示等待，不使用模拟动画。Ctrl+Shift+Space 切换录音（窗口内有效），Esc 取消录音。原文和编辑结果只留在本轮窗口内，清空同时移除原文和编辑撤销记录。取消/关闭窗口会等待采集清理；失败保留上一条文字并明确显示未转写成功。识别在后台线程运行，关闭等待临时音频清理。当前尚不是系统托盘，窗口内快捷键不是全局快捷键，也没有跨应用自动输入；Wayland 原生桌面能力、实际麦克风和剪贴板持久化随桌面环境而异。无可访问的图形显示时命令明确失败，可使用交互 CLI 或浏览器面板。

用 `--assets /absolute/path`（放在子命令前）可指定独立资产目录；默认 `~/.cache/voiceport-linux`。服务启动时列出可用模型；每次转写复核引擎和模型的文件身份。进程内只缓存成功的 SHA-256 验证，文件身份（设备、inode、大小、mtime、ctime）变化时重新哈希，识别返回前再次核验；不持久保存验证缓存。安装新模型后请重启服务。按 Ctrl+C 后，服务会等待正在处理的音频清理完成再退出。解码和整轮分段识别分别有 20 秒和 120 秒超时；同一轮的非静音分段按顺序批处理，Whisper Tiny / SenseVoice 每批最多四段、每批只加载一次模型；Turbo 暂保持单段批次，待验证多段内存占用后再提高并发。严格检查每段最终 JSON 结果数量和内容，任何缺段或错误均不返回部分正文。长音频耗时仍与音频长度和模型有关。请勿把本机服务通过公网代理或隧道暴露出去。

## 验证

```sh
# 仅用 Python 标准库测试请求校验、模型失效和中断清理
python3 scripts/linux_voiceport/test_preview.py --offline
# 完整测试需要 Playwright、Chromium、带 flite 的 FFmpeg 和 Whisper Tiny 模型；可加 --turbo 验证已安装的 Turbo
# 可加 --chinese-wav /path/to/schedule.wav 测 SenseVoice（需安装该模型）
python3 scripts/linux_voiceport/test_preview.py --assets ~/.cache/voiceport-linux --chromium /usr/bin/chromium
# 原生窗口验证（需要 Tk、Xvfb、xauth；不代表 Wayland 或实体麦克风）
xvfb-run -a -s "-screen 0 1280x900x24" python3 scripts/linux_voiceport/test_desktop.py --assets ~/.cache/voiceport-linux
# 可选 --screenshots /tmp/voiceport-ui，用 FFmpeg/X11 抓取合成测试界面，CI 使用 Noto CJK 字体
```

测试包括真实本地 ASR、静音与超长输入拒绝、浏览器文件转写、编辑并复制、清空、取消录音、模拟麦克风中断及重录和未授权请求拒绝。模拟麦克风是 Chromium 回放合成语音，并非物理麦克风。Linux 桌面全局快捷键、跨应用自动写入、真实麦克风权限、超过 180 秒的音频和实时预览不在本次范围。

## 来源与许可证

- [sherpa-onnx v2.0.1](https://github.com/k2-fsa/sherpa-onnx/releases/tag/v2.0.1) Linux x64 shared archive，Apache-2.0；[ONNX Runtime](https://github.com/microsoft/onnxruntime) MIT。安装器从上游下载，不打包分发模型与引擎。
- SenseVoiceSmall — Alibaba Group / FunAudioLLM，[原始模型](https://huggingface.co/FunAudioLLM/SenseVoiceSmall)，[固定 ONNX 转换](https://huggingface.co/csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17/tree/2365baeacb507f821a0c8120fcee3d484dba7a07)，FunASR Model Open Source License Agreement v1.1，[仓库保留的协议](../crates/voiceport-macos/src/model_library/SENSEVOICE_MODEL_LICENSE.txt)。
- [Whisper Tiny / Large v3 Turbo](https://github.com/openai/whisper) MIT，使用 [固定 Tiny ONNX 转换版本](https://huggingface.co/csukuangfj/sherpa-onnx-whisper-tiny/tree/65176e2deb88badc814a94058666cadccc29b61c) 和 [固定 Large v3 Turbo ONNX 版本](https://huggingface.co/csukuangfj/sherpa-onnx-whisper-turbo/tree/2ca6ff69fc878651b770880507669577ac41c2ff)，与现有 VoicePort 模型目录 `orca:whisper-tiny` 和 `orca:whisper-large-v3-turbo` 一致；[项目本地模型文档](LOCAL_MODELS.md) 包含许可证和来源。
- 文件输入转换使用系统 FFmpeg；浏览器录音使用标准 MediaRecorder API。
