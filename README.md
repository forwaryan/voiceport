# VoicePort

**把一个 App 的语音转文字能力，带到另一个 App 的输入框。** 通过适配插件在文档、终端和聊天框里听写，文字可写回原光标。也可以选用本机模型或兼容 API。

[快速开始](#快速开始) · [English](README.en.md)

<table>
  <thead>
    <tr><th scope="col">快捷面板</th><th scope="col">语音模型</th></tr>
  </thead>
  <tbody>
    <tr>
      <td align="center" valign="top"><a href="docs/images/voiceport-quick-panel-preview-macos.webp"><img src="docs/images/voiceport-quick-panel-preview-macos.webp" alt="VoicePort 快捷面板显示自动输入已开启、当前来源为 ChatGPT，以及开始或停止听写的快捷键。" width="340"></a></td>
      <td align="center" valign="top"><a href="docs/images/voiceport-speech-models-macos.png"><img src="docs/images/voiceport-speech-models-macos.png" alt="语音模型窗口显示本机模型、语言筛选，以及 Whisper 和 SenseVoice 等模型的导入或下载入口。" width="340"></a></td>
    </tr>
  </tbody>
</table>

## 快速开始

1. **安装。** 从同一个发行标签下载文件名以 `macos-arm64.zip` 结尾的安装包、`INSTALL.zh-CN.md` 和 `SHA256SUMS.txt`。按[下载版安装步骤](docs/MACOS_UPDATES.md#安装-github-下载版)校验并验签，安装后打开 `~/Applications/VoicePort.app`。
2. **选择来源。** 在[「首次使用与自检」](docs/USAGE.md#首次使用与自检)查看当前来源。

   <p><a href="docs/images/voiceport-dictation-source-choice.webp"><img src="docs/images/voiceport-dictation-source-choice.webp" alt="对着 Mac 说「下午三点开会」，输入框出现同一句话。上图是停录后上传音频到 ChatGPT 转写；下图是音频留在这台 Mac，由本机模型转写。" width="460"></a><br><sub>同一句话的两种听写路线（示意）</sub></p>

   - **ChatGPT（默认）：** 沿用 Codex 里已有的 ChatGPT 登录，或运行 `codex login`。停录后，VoicePort 会上传音频到 ChatGPT 转写。
   - **本机模型：** 在 Apple 芯片 Mac 上，从「语音模型…」下载模型和所需引擎，再到「转写来源」选用。下载需联网；转写在本机离线完成，无需账号。
3. **授予权限。** 听写需要麦克风权限，自动输入还需要辅助功能权限。只想查看或复制结果时，可选「改为仅转写」。
4. **试说一句。** 把光标放进目标 App 的输入框，按 **Control + Option + Space**，等看到「正在录音」再开口，说完再按一次。快捷面板显示当前来源，工作台的「听写结果」可核对和复制文字。

### 平台支持

- **Apple 芯片 Mac。** 开发预览包支持 macOS 13+，使用 VoicePort Local Signing 自签名，未经过 Apple 公证。
- **Intel Mac。** 构建与运行待验证。
- **Windows x64。** 源码已有托盘和全局快捷键听写入口，CI 覆盖编译、链接和离线测试。真实桌面、麦克风与跨 App 投递待验证，暂无下载包。

## 听写如何工作

开启自动输入后，VoicePort 会尝试把转写文字放到本轮开始时的输入位置。

<p><img src="docs/images/voiceport-voice-to-cursor.webp" alt="听写回填示意。上方显示录音提示和原光标，下方显示同一个输入框，听写出的 10:30 已插入原光标位置。" width="420"><br><sub>听写回填示意</sub></p>

- **输入位置变化。** 切换目标、移动光标或编辑文字可能停止后续写入。
- **确认结果时。** 看到「已提交」时，先检查原输入框是否收到文字，再决定是否手动粘贴。「听写结果」保留可复制的正文。写入终端或聊天框后，由你检查并执行或发送。

## 已有来源

每轮听写使用一个选定的来源。能否离线、音频发往哪里，取决于这个来源。工作台的「转写来源」可在切换前查看可用状态和音频去向。

- **本机模型。** 下载或导入 SenseVoice、Whisper 等模型后，转写在本机完成。可按语言和预览方式筛选，部分模型支持流式文字预览。
- **ChatGPT。** 默认来源沿用 Codex 的 ChatGPT 登录，停录后将音频发往 ChatGPT 转写端点。可选的设备端文字预览使用 macOS 语音识别权限。
- **兼容 HTTP API。** 在「添加转写方式… → 连接转写 API…」选择 GPT Transcribe 或填入兼容服务的转写地址、模型和所需密钥。VoicePort 将音频发往配置的端点，收到音频后的处理、保留或转发由该服务决定。
- **App 或服务插件。** 录音交给本机适配程序，程序可能把音频转发给它调用的 App 或服务。

### 通过插件接入 App

插件负责调用已有 App 或服务的转写能力。每份来源配置指定一个插件及它需要的参数。同一个来源可以用来在不同的 App 里听写。

<a href="docs/images/voiceport-app-bridge.svg"><img src="docs/images/voiceport-app-bridge.svg" alt="录音由 VoicePort 经适配插件交给所选来源 App 或服务，文字沿原路径返回。开启自动输入时，VoicePort 尝试将文字放回原输入框。" width="580"></a>

- **安装适配器。** 装好适配程序后，在「添加转写方式… → 导入本地插件…」导入 JSON 清单，核对程序和参数，再配置、启用并选用该来源。实际转写时，程序以当前用户的权限运行。
- **试用 QQ SmartPtt。** 实验性适配器曾用独立 QQ 副本和合成语音验证。使用前需安装桥接、登录 QQ 并联网。微信可作为文字输入目标，其语音识别尚未接入。[QQ 桥接安装步骤](scripts/qq_bridge/README.md)
- **编写适配器。** 外部 v1 插件通过本机程序的 stdin/stdout 交换 JSONL。停录后，VoicePort 将 WAV 音频、语言和来源配置交给程序，接收返回的文字。[插件协议](docs/TRANSCRIPTION_PLUGINS.md)

## 工作台与配置

- **文件转写。** 打开「转写音频文件」，导入 WAV、M4A 或 MP3，导出 TXT 或 Markdown。选用 VoicePort 本机模型时，一批最多可选 16 个文件，可单独重试失败项。
- **听写设置。** 可改成按住说话、松开结束，自定义快捷键和麦克风。词典可以替换专有词，应用输出规则可以按目标 App 匹配听写场景。
- **最近听写。** 符合条件的最终文字保存在本机，可按应用、正文和投递状态搜索，也可以手动清空。

## 命令行与集成

macOS 安装包内含同版本 CLI。`status` 查询运行中的 App，`skills get` 可离线读取随包指南。

```bash
voiceport="$HOME/Applications/VoicePort.app/Contents/MacOS/voiceport"
"$voiceport" --json status
"$voiceport" skills get plugins
```

在 Apple 芯片 Mac 上先安装 Whisper Tiny 和所需的识别引擎，再用以下命令离线转写已有文件。App 可以处于退出状态。

```bash
"$voiceport" transcribe-local ./sample.wav --model orca:whisper-tiny --language zh
```

`file` 命令组由运行中的 App 转写文件，`transcribe` 使用 ChatGPT。通过 CLI 启动的听写结果可在 CLI 读取，自动输入仅用于 GUI 听写。

[CLI 命令参考](docs/CLI.md)

## 从源码构建

在 Apple 芯片 Mac 上准备 Rust 1.95、macOS Command Line Tools 和 Python 3.11+。按[打包步骤](docs/PACKAGING.md#packaging-and-product-correspondence)构建 App 包，再用仓库的 `scripts/install_app.py` 安装。更新已有安装时，先完成当前任务并从菜单栏退出旧版，再核对安装位置和签名。

## 开发与贡献

欢迎提交 App 适配器、改进输入兼容性，或在 [Issues](https://github.com/forwaryan/voiceport/issues) 报告问题。适配器请附调用方式、运行依赖和实测范围。输入问题请注明系统版本、目标 App、所用来源和复现步骤。

VoicePort 采用 [MIT License](LICENSE)。
