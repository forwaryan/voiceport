# VoicePort

**把一个 App 的语音转文字能力，带到另一个 App 的输入框。**

VoicePort 是一个插件化的语音能力转接器。为已有 App 接好适配器后，你可以选用它的转写能力，在编辑器、终端或聊天窗口中听写。VoicePort 负责录音、快捷键、结果查看和文字输入。也可以直接选用本机模型或兼容的转写 API。

[下载 macOS 开发预览版 v0.3.20](https://github.com/forwaryan/voiceport/releases/tag/v0.3.20) · [快速开始](#快速开始) · [插件接入](#通过插件接入-app) · [命令行与集成](#命令行与集成)

| 菜单栏快捷面板 | 偏好设置 |
| :---: | :---: |
| <a href="docs/images/voiceport-quick-panel-6980291.png"><img src="docs/images/voiceport-quick-panel-6980291.png" alt="VoicePort 菜单栏快捷面板显示未配置来源。面板提供添加转写方式、打开完整界面和转写音频文件入口。" width="340"></a> | <a href="docs/images/voiceport-preferences-05fe8cb.png"><img src="docs/images/voiceport-preferences-05fe8cb.png" alt="VoicePort 工作台的偏好设置。左侧按工作、配置和系统分组，右侧显示历史保留、快捷键、识别语言和输入权限。" width="468"></a> |
| 选择或添加转写方式、打开完整界面，或转写音频文件。 | 设置快捷键、识别语言、输入权限和历史保留。 |

<sub>点击图片可查看原图。快捷面板是基于 <code>6980291</code> 的原生 AppKit 离屏合成场景，尚未配置转写来源。偏好设置来自与 <code>05fe8cb</code> 同源码树的 VoicePort Test 隔离实窗（PR #102），使用独立测试配置。<a href="docs/images/voiceport-quick-panel-20261116.webp">早期快捷面板</a> · <a href="docs/images/voiceport-preferences-20261116.webp">早期偏好设置</a></sub>

## 快速开始

1. **下载并打开。** 在 **macOS 13+ / Apple Silicon** 上，从 v0.3.20 发布页下载 arm64 ZIP、`SHA256SUMS.txt` 和 [安装说明](https://github.com/forwaryan/voiceport/releases/download/v0.3.20/INSTALL.zh-CN.md)。按说明校验并验签，用 Python 3.11+ 安装，再打开 `~/Applications/VoicePort.app`。此开发预览使用 VoicePort Local Signing 自签名，未经 Apple 公证。
2. **选择转写来源。** 右键点击 VoicePort 的菜单栏图标，打开「语音模型…」。下载一个支持你所用语言的本机模型，再点「使用」。首次下载会安装共用识别引擎，之后可离线识别。也可改用 [已有 App 的插件](#通过插件接入-app)、默认的 ChatGPT 来源或兼容 HTTP 服务。
3. **试一次听写。** 在「首次使用与自检」中准备麦克风权限。开启自动输入时还需辅助功能权限。回到目标输入框点好光标，按 **Control + Option + Space** 开始，再按一次结束。检查结果后自行发送。想先试本机识别，可以在自检里点「试一次仅转写」，在窗口内查看文字。

首次打开会显示就绪检查。Mac 右上角菜单栏是日常入口。若已运行，可从快捷面板打开工作台。详见 [菜单栏、权限与快捷键](docs/USAGE.md)。也可按 [从源码构建](#从源码构建) 的步骤安装。

## 听写如何工作

同一个来源可以在不同 App 中使用。同一个输入位置也可以改用其他来源。VoicePort 根据原控件选择文字更新、键入或粘贴。切窗、移动光标或更改文字时，它会停止后续自动输入。部分控件只返回提交状态。请先检查原输入框，再决定是否从结果页手动复制。VoicePort 不会自动按回车或发送消息。详见 [投递路径与兼容性](docs/INPUT_DELIVERY.md)。

工作台的「听写结果」可查看本轮正文和投递状态、复制原文或编辑副本。[听写结果页截图（离屏合成场景）](docs/images/voiceport-dictation-result-05fe8cb.png)

## 通过插件接入 App

插件定义怎样调用来源 App 或服务，来源保存一份实际使用的配置。同一个插件可配置多个来源，每次听写使用一个来源。

<a href="docs/images/voiceport-app-bridge-20261116.webp"><img src="docs/images/voiceport-app-bridge-20261116.webp" alt="插件转接机制示意。不同来源 App 分别通过适配插件进入 VoicePort，再向选定的编辑器、终端或聊天输入框提供文字。" width="880"></a>

*插件转接机制示意。每个来源 App 都需要可调用的转写能力和对应适配器。一次听写使用一个来源，并针对一个输入位置。[图像来源与制作记录](docs/images/README.md#生成图)*

- **已有适配器。** 安装适配程序后，从「添加转写方式… → 导入本地插件…」导入 JSON 清单，核对程序和参数，再配置、启用并选用该来源。导入不会执行程序。执行转写时，外部程序以当前用户权限运行，并可能联网。
- **编写适配器。** 外部 v1 插件通过本机程序的 stdin/stdout 交换 JSONL 请求和结果。停录后，VoicePort 将 WAV 音频、语言与来源配置交给适配器，由它调用 App 或服务并返回文字。可从「添加转写方式… → AI / Skill 帮助…」取得接入说明，或查阅 [插件协议](docs/TRANSCRIPTION_PLUGINS.md) 和 [接入 Skill](skills/voiceport-plugins/SKILL.md)。
- **兼容转写 API。** 在「管理来源… → 添加转写方式… → 连接兼容 API…」中，填写完整转写地址，例如 `https://api.example.com/v1/audio/transcriptions`，并配置模型及服务需要的 API 密钥。VoicePort 会原样请求此地址。详见 [HTTP 来源配置](docs/CUSTOM_SOURCES.md#添加兼容服务)。

## 已有来源

- **QQ SmartPtt。** 实验性 App 适配器，曾在独立 QQ 副本上转写合成语音。需单独准备桥接、登录 QQ 并联网，适配器未随 App 打包。[QQ 桥接与验证范围](scripts/qq_bridge/README.md)
- **ChatGPT。** 内置默认来源。通过 `codex login` 准备自己的 ChatGPT 文件登录，停录后发送至 ChatGPT 转写端点。可选的设备端文字预览使用 macOS 语音识别权限。[登录与网络](docs/USAGE.md#chatgpt-登录与网络)
- **本机模型。** 可下载或导入 SenseVoice、Whisper、Paraformer、Parakeet、Nemotron 等模型。识别在本机进行，部分模型支持流式预览，可在模型库按语言及预览方式筛选。[本地模型目录](docs/LOCAL_MODELS.md)
- **GPT Transcribe、兼容 HTTP 或 JSONL 插件。** HTTP 将音频发到配置的地址，JSONL 交给对应外部程序，两者都可能继续转发。可在「管理来源…」查看音频去向。[自定义来源](docs/CUSTOM_SOURCES.md)

每轮固定使用选定的来源，调用失败时可查看原因。HTTP 与 JSONL 来源使用各自的配置和凭据。本机模型、HTTP 与 JSONL 来源均无需 Codex 登录。微信可作为文字输入目标，微信语音识别来源尚未接入。

## 工作台与配置

- **听写与快捷键。** 可切换按一下开始和结束，或按住说话、松开结束。可自定义组合键，单次听写最长 3 分钟。输入与权限中可选择麦克风，使用仅转写模式，或为自动输入准备权限。[日常操作](docs/USAGE.md#快捷键与一次听写)
- **词典、场景与应用输出规则。** 可替换专有词，保存常用听写场景，并按目标应用绑定文字处理规则。指定应用还可在匹配时使用场景里的本机模型和语言。[配置与匹配规则](docs/DICTATION_WORKFLOWS.md#应用输出规则)
- **最近听写。** 默认关闭。开启后，可按应用、正文和投递状态查找本次运行的记录，查看实际使用的来源。记录只保留在内存中，退出即清空。[留存规则](docs/DICTATION_WORKFLOWS.md#最近听写)
- **音频文件转写。** 从菜单栏或工作台打开文件页，可转写 WAV、M4A 和 MP3，导出 TXT 或 Markdown。选用 VoicePort 本机模型时，一批最多选 16 个文件，可逐项查看结果并只重试失败项。[文件转写操作与限制](docs/USAGE.md#转写音频文件)

## 平台支持

| 平台 | 当前状态 |
| --- | --- |
| **macOS 13+ / Apple Silicon** | 可下载开发预览 ZIP，也可从源码构建原生菜单栏 App。实际来源、设备及目标控件的验证范围见 [验证记录](docs/VALIDATION.md)。 |
| **Intel Mac** | 尚未完成构建与运行验证。 |
| **Windows x64** | 源码已接通托盘与全局快捷键的听写入口，CI 覆盖编译、链接和离线测试。真实桌面、麦克风和跨 App 投递仍待验证，暂无下载包。见 [Windows 的实现与 CI 范围](docs/WINDOWS.md#native-windows-ci)。 |

**下载版与源码的差异。** v0.3.20（build 26）由 `4885181` 构建，已包含本机批量文件转写、逐行配置应用规则、首次本机听写试用和按应用筛选最近听写。此页核对的 `main`（`6980291`）还调整了工作台侧栏和可滚动的偏好设置，新增「词典、场景与输出」等分组入口，并用小标提示软件更新。设置路径以各版本界面为准。[v0.3.20 发布说明](https://github.com/forwaryan/voiceport/releases/tag/v0.3.20) · [布局变更](https://github.com/forwaryan/voiceport/pull/102)

## 命令行与集成

安装包内含同版本 CLI。用 `--version` 检查 CLI 版本。`status` 和 `app open files` 连接已运行的 App，`skills get` 可离线读取随 CLI 分发的指南。

```bash
voiceport="$HOME/Applications/VoicePort.app/Contents/MacOS/voiceport"
"$voiceport" --version
"$voiceport" --json status
"$voiceport" app open files
"$voiceport" skills get plugins
```

装好模型和识别引擎后，可以关闭 App，直接在 Apple Silicon Mac 上转写已有文件。以下命令使用已安装的 Whisper Tiny，不会录音、下载或上传。

```bash
"$voiceport" transcribe-local ./sample.wav --model orca:whisper-tiny --language zh
```

`file` 命令组通过运行中的 App 处理音频文件，`transcribe` 使用 ChatGPT，`transcribe-local` 使用本机模型。CLI 听写需要显式启动，结果由 CLI 读取，不会自动输入到其他 App。详见 [CLI 文档](docs/CLI.md) 和 [宿主协议](docs/HOST_PROTOCOL.md)。

## 从源码构建

在 Apple Silicon Mac 上准备 Rust 1.95、macOS Command Line Tools 和 Python 3.11+。以下命令构建到一个新目录。更新已有安装时，先处理当前任务并从菜单栏退出旧版，再使用原安装位置。

```bash
git clone https://github.com/forwaryan/voiceport.git
cd voiceport
cargo fetch --locked
mkdir -p dist
package_dir="$(mktemp -d "$PWD/dist/package.XXXXXX")"
CARGO_NET_OFFLINE=true VOICEPORT_APP_DIRECTORY="$package_dir/VoicePort.app" \
  bash scripts/package_app.sh
python3 -I scripts/install_app.py "$package_dir/VoicePort.app" \
  --destination "$HOME/Applications/VoicePort.app"
open "$HOME/Applications/VoicePort.app"
```

安装器会核对已有安装的签名。开发包和下载版的签名可不同，更新位置、签名连续性与权限恢复见 [打包说明](docs/PACKAGING.md) 和 [安装、签名与更新](docs/MACOS_UPDATES.md)。

## 开发与贡献

欢迎提交 App 适配器、改进输入兼容性，或在 [Issues](https://github.com/forwaryan/voiceport/issues) 报告问题。适配器请附上调用方式、运行依赖和实测范围。输入问题请注明系统版本、目标 App、来源和复现步骤。

- [开发验证](docs/PACKAGING.md#local-arm64-macos-rust-development-package) 记录锁定依赖、隔离构建和离线检查命令。[系统层验证范围](docs/VALIDATION.md#待完成的系统层验证) 记录实际录音、服务和输入接收还需要的证据。
- [技术方案](docs/SOLUTION.md) 和 [跨平台路线](docs/CROSS_PLATFORM.md) 记录实现背景及进展。

VoicePort 采用 [MIT License](LICENSE)。依赖和随包素材的许可见 [第三方声明](THIRD_PARTY_NOTICES.md)。
