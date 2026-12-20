# VoicePort

**把一个 App 的语音转文字能力，带到另一个 App 的输入框。**

通过适配插件复用已有 App 或服务的转写能力，在文档、终端和聊天输入框里听写。VoicePort 负责录音、接收转写结果，并可把文字写回原光标位置。转写也可以交给本机模型或兼容的 API。

[下载 macOS 开发预览](https://github.com/forwaryan/voiceport/releases/latest) · [快速开始](#快速开始) · [插件接入](#通过插件接入-app) · [命令行与集成](#命令行与集成) · [English](README.en.md)

<table>
  <tr>
    <td align="center" valign="top"><strong>快捷面板</strong><br><a href="docs/images/voiceport-quick-panel-preview-macos.webp"><img src="docs/images/voiceport-quick-panel-preview-macos.webp" alt="VoicePort 快捷面板显示自动输入已开启、当前来源为 ChatGPT，以及开始或停止听写的快捷键。" width="390"></a></td>
    <td align="center" valign="top"><strong>语音模型</strong><br><a href="docs/images/voiceport-speech-models-macos.png"><img src="docs/images/voiceport-speech-models-macos.png" alt="语音模型窗口显示本机模型、语言筛选，以及 Whisper 和 SenseVoice 等模型的导入或下载入口。" width="390"></a></td>
  </tr>
</table>

<sub>macOS 实机截图，点击查看大图。<a href="docs/images/README.md">截图来源与历史素材</a> · <a href="docs/images/voiceport-quick-panel-20261116.webp">早期快捷面板</a> · <a href="docs/images/voiceport-preferences-20261116.webp">早期偏好设置</a></sub>

## 平台支持

- **macOS 13+ / Apple 芯片。** 可从 [GitHub 发行页](https://github.com/forwaryan/voiceport/releases/latest) 下载 `macos-arm64.zip`（文件名带版本号）。开发预览包使用 VoicePort Local Signing 自签名，未经过 Apple 公证。[安装、验签与更新](docs/MACOS_UPDATES.md#安装-github-下载版)
- **Intel Mac。** 构建与运行待验证。
- **Windows x64。** 源码已有托盘和全局快捷键听写入口，CI 覆盖编译、链接与离线测试。真实桌面、麦克风和跨 App 投递待验证，暂无下载包。[Windows 实现与 CI 范围](docs/WINDOWS.md#native-windows-ci)

## 快速开始

1. **安装。** 从同一个发行标签下载 ZIP、`INSTALL.zh-CN.md` 和 `SHA256SUMS.txt`，按[下载版安装步骤](docs/MACOS_UPDATES.md#安装-github-下载版)校验、验签并安装，再打开 `~/Applications/VoicePort.app`。
2. **准备来源与权限。** 从「首次使用与自检」查看转写来源。默认的 ChatGPT 来源沿用 `codex login` 的登录。要在本机识别，可在「语音模型…」安装模型，再到「转写来源」选为下一轮使用。正常听写需要麦克风权限。自动输入需要辅助功能权限，只想查看或复制结果时可选「改为仅转写」。
3. **试说一句。** 把光标放进目标 App 的输入框，按 **Control + Option + Space**。看到「正在录音」后说话，再按一次结束。回到菜单栏快捷面板可查看当前来源，从工作台的「听写结果」可核对和复制文字。[菜单栏、权限与快捷键](docs/USAGE.md)

## 听写如何工作

<img src="docs/images/voiceport-voice-to-cursor.webp" alt="语音气泡通过箭头指向一段文字和它末尾的插入光标。" width="680">

自动输入开启时，VoicePort 会尝试把文字写回本轮开始时的输入位置。切换目标、移动光标或编辑文字可能停止后续写入。看到「已提交」时，先查看原输入框是否收到文字，再决定要不要手动粘贴。「听写结果」保留可复制的正文。输入到终端或聊天框后，由你检查并执行或发送。[投递状态与兼容性](docs/INPUT_DELIVERY.md)

## 已有来源

每轮听写使用一个选定的来源。能否离线、音频发往哪里，取决于这个来源。工作台的「转写来源」可在切换前查看可用状态和音频去向。

- **本机模型。** 下载或导入 SenseVoice、Whisper 等模型后，转写在本机完成。可按语言和预览方式筛选，部分模型支持流式文字预览。[本机模型目录](docs/LOCAL_MODELS.md)
- **ChatGPT。** 默认来源沿用 Codex 的 ChatGPT 登录，停录后将音频发往 ChatGPT 转写端点。可选的设备端文字预览使用 macOS 语音识别权限。[登录与网络](docs/USAGE.md#chatgpt-登录与网络)
- **兼容 HTTP API。** 可使用 GPT Transcribe 或其他兼容服务。音频发往所配置服务的转写端点，凭据按服务要求填写。[HTTP 来源配置](docs/CUSTOM_SOURCES.md#添加兼容服务)
- **App 或服务插件。** 录音交给本机适配程序，程序可能把音频转发给它调用的 App 或服务。[如何接入插件](#通过插件接入-app)

## 通过插件接入 App

插件负责调用已有 App 或服务的转写能力。每份来源配置指定一个插件及它需要的参数。同一个来源可以用来在不同的 App 里听写。

<a href="docs/images/voiceport-app-bridge.svg"><img src="docs/images/voiceport-app-bridge.svg" alt="录音由 VoicePort 经适配插件交给所选来源 App 或服务，文字沿原路径返回。开启自动输入时，VoicePort 尝试将文字放回原输入框。" width="680"></a>

- **安装适配器。** 装好适配程序后，在「添加转写方式… → 导入本地插件…」导入 JSON 清单，核对程序和参数，再配置、启用并选用该来源。实际转写时，程序以当前用户的权限运行。[插件配置](docs/CUSTOM_SOURCES.md)
- **查看现有示例。** QQ SmartPtt 是实验性适配器，曾用独立 QQ 副本和合成语音验证。需单独准备桥接、登录 QQ 并联网。微信可作为文字输入目标，其语音识别尚未接入。[QQ 桥接与验证范围](scripts/qq_bridge/README.md)
- **编写适配器。** 外部 v1 插件通过本机程序的 stdin/stdout 交换 JSONL。停录后，VoicePort 将 WAV 音频、语言和来源配置交给程序，接收返回的文字。[插件协议](docs/TRANSCRIPTION_PLUGINS.md) · [接入 Skill](skills/voiceport-plugins/SKILL.md)

[示意图来源](docs/images/README.md#当前素材) · [早期插件图](docs/images/voiceport-app-bridge-20261116.webp)

## 工作台与配置

- **文件转写。** 打开「转写音频文件」，导入 WAV、M4A 或 MP3，导出 TXT 或 Markdown。选用 VoicePort 本机模型时，一批最多可选 16 个文件，可单独重试失败项。[文件转写](docs/USAGE.md#转写音频文件)
- **听写设置。** 可改成按住说话、松开结束，自定义快捷键和麦克风。词典可以替换专有词，应用输出规则可以按目标 App 匹配听写场景。[快捷键](docs/USAGE.md#快捷键与一次听写) · [词典、场景和应用规则](docs/DICTATION_WORKFLOWS.md)
- **最近听写。** 符合条件的最终文字保存在本机，可按应用、正文和投递状态搜索，也可以手动清空。[留存规则](docs/DICTATION_WORKFLOWS.md#最近听写)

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

`file` 命令组由运行中的 App 转写文件，`transcribe` 使用 ChatGPT。通过 CLI 启动的听写结果可在 CLI 读取，自动输入仅用于 GUI 听写。[CLI 文档](docs/CLI.md) · [宿主协议](docs/HOST_PROTOCOL.md)

## 从源码构建

在 Apple 芯片 Mac 上准备 Rust 1.95、macOS Command Line Tools 和 Python 3.11+。按[打包说明](docs/PACKAGING.md#local-arm64-macos-rust-development-package)构建独立的 App 包，并通过[安装器](docs/MACOS_UPDATES.md)安装。更新已有安装时，先完成当前任务并从菜单栏退出旧版，再核对安装位置和签名。

## 开发与贡献

欢迎提交 App 适配器、改进输入兼容性，或在 [Issues](https://github.com/forwaryan/voiceport/issues) 报告问题。适配器请附调用方式、运行依赖和实测范围。输入问题请注明系统版本、目标 App、所用来源和复现步骤。

[开发验证](docs/PACKAGING.md#local-arm64-macos-rust-development-package) · [系统验证范围](docs/VALIDATION.md#待完成的系统层验证) · [技术方案](docs/SOLUTION.md) · [跨平台路线](docs/CROSS_PLATFORM.md)

VoicePort 采用 [MIT License](LICENSE)。依赖和随包素材的许可见 [第三方声明](THIRD_PARTY_NOTICES.md)。
