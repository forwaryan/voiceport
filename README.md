# VoicePort

**把一个 App 的语音转文字能力，带到另一个 App 的输入框。**

给已有的语音转文字 App 接好适配器，就能在别的 App 里用它听写。写文档、在终端口述一段指令，或起草聊天回复时，把光标放在要输入的位置，按快捷键说话。VoicePort 负责录音和接收转写结果，你可以查看文字，也可以开启自动输入。转写来源还可选本机模型或兼容的 API。

[下载最新版 macOS 开发预览](https://github.com/forwaryan/voiceport/releases/latest) · [快速开始](#快速开始) · [插件接入](#通过插件接入-app) · [命令行与集成](#命令行与集成)

<table>
  <tr>
    <td align="center" valign="top"><strong>快捷面板</strong><br><a href="docs/images/voiceport-quick-panel-macos.png"><img src="docs/images/voiceport-quick-panel-macos.png" alt="macOS 快捷面板的待设置状态，显示添加转写方式、打开完整界面和转写音频文件三个入口。" width="390"></a><br>打开工作台</td>
    <td align="center" valign="top"><strong>首次自检</strong><br><a href="docs/images/voiceport-first-run-macos.png"><img src="docs/images/voiceport-first-run-preview-macos.png" alt="首次使用与自检的局部预览，显示当前 ChatGPT 来源、麦克风与辅助功能权限状态，以及改为仅转写按钮。" width="390"></a><br>核对来源与权限</td>
  </tr>
  <tr>
    <td align="center" valign="top"><strong>转写来源</strong><br><a href="docs/images/voiceport-transcription-sources-macos.png"><img src="docs/images/voiceport-transcription-sources-preview-macos.png" alt="转写来源页的局部预览，显示当前来源为 ChatGPT，Whisper Tiny 可选用，音频留在本机，并有用于下一轮听写按钮。" width="390"></a><br>查看音频去向</td>
    <td align="center" valign="top"><strong>偏好设置</strong><br><a href="docs/images/voiceport-preferences-macos.png"><img src="docs/images/voiceport-preferences-macos.png" alt="macOS 工作台选中偏好设置，显示最近听写、录音就绪提示音、快捷键模式、识别语言、自动输入和辅助功能设置。" width="390"></a><br>快捷键与输入</td>
  </tr>
  <tr>
    <td align="center" valign="middle"><strong>录音浮层</strong><br><a href="docs/images/voiceport-recording-overlay-macos.png"><img src="docs/images/voiceport-recording-overlay-macos.png" alt="听写状态浮层显示正在录音，合成输入使右侧亮起三格音量。" width="210"></a><br>查看状态与音量</td>
    <td align="center" valign="top"><strong>听写结果</strong><br><a href="docs/images/voiceport-dictation-result-macos.png"><img src="docs/images/voiceport-dictation-result-preview-macos.png" alt="听写结果页的局部预览，显示本轮转写完成、合成原输入框已确认接收，以及编辑副本和复制原文按钮。" width="390"></a><br>核对正文与投递</td>
  </tr>
</table>

<sub>点击图片可查看原图。截图使用 macOS v0.3.28（build 34）发布源码的原生控件和离屏演示数据。<a href="docs/images/README.md">截图来源</a> · <a href="docs/images/voiceport-quick-panel-20261116.webp">早期快捷面板</a> · <a href="docs/images/voiceport-preferences-20261116.webp">早期偏好设置</a></sub>

## 快速开始

1. **下载并安装。** 在运行 **macOS 13 或更新版本的 Apple 芯片 Mac** 上，从 [GitHub 最新发行页](https://github.com/forwaryan/voiceport/releases/latest) 的 Assets 把 **macOS arm64 ZIP**、`INSTALL.zh-CN.md` 和 `SHA256SUMS.txt` 下载到同一目录。按[下载版安装步骤](docs/MACOS_UPDATES.md#安装-github-下载版)校验文件、验签，用同一发行标签的安装器安装并打开 `~/Applications/VoicePort.app`。开发预览使用 VoicePort Local Signing 自签名，未经 Apple 公证。
2. **在自检窗口准备听写。** 「首次使用与自检」会列出当前来源和所需权限。默认的 ChatGPT 来源沿用 Codex 登录，缺少登录时可在终端运行 `codex login`。按提示授权麦克风。全新安装默认开启自动输入，需要辅助功能权限。只想在 VoicePort 里看结果时，点「改为仅转写」，录音只需麦克风权限。
3. **按需更换转写来源。** 在工作台打开「转写来源」，可先查看来源是否可用及音频去向。选中要用的来源后，点「用于下一轮听写」。想离线听写，可以在「语音模型…」安装支持当前语言的本机模型。[本机模型](docs/LOCAL_MODELS.md)
4. **到目标 App 里说一句。** 在要输入的位置点好光标，按默认快捷键 **Control + Option + Space** 开始，再按一次结束。看到「正在录音」后就可以说话，音量格随输入强弱变化。开启 macOS「减少动态效果」时，浮层只显示图标和状态文字。

日常从 Mac 右上角的菜单栏图标打开快捷面板，也可以从那里进入工作台。[菜单栏、权限与快捷键](docs/USAGE.md) · [从源码构建](#从源码构建)

## 听写如何工作

同一个转写来源可以在不同 App 里使用。开启自动输入后，VoicePort 根据原输入框选择更新文字、键入或粘贴。切窗、移动光标或更改文字时，它会停止后续写入。如果投递状态只显示「已提交」，先检查原输入框有没有收到文字，再决定要不要手动粘贴。VoicePort 只写入文字，回车和发送由你操作。[投递路径与兼容性](docs/INPUT_DELIVERY.md)

停录后，在工作台的「听写结果」核对正文和投递状态，或点「复制原文」带走文字。

## 通过插件接入 App

插件负责调用已有 App 或服务的转写能力，来源保存使用该插件的一份配置。同一个插件可以配置多个来源，每轮听写使用选定的一个。

<a href="docs/images/voiceport-app-bridge.svg"><img src="docs/images/voiceport-app-bridge.svg" alt="VoicePort 把音频交给独立的适配插件，由插件调用一个来源 App 或服务，文字经插件返回。开启自动输入后，VoicePort 尝试把文字写回原输入框，例如编辑器、聊天输入框、终端或网页表单。" width="680"></a>

在目标输入框按快捷键录音。停录后，已选插件调用来源转写。开启自动输入并授予辅助功能权限后，VoicePort 尝试将返回的文字写回原光标位置，是否送达取决于目标控件的兼容情况。[投递路径与兼容性](docs/INPUT_DELIVERY.md) · [示意图来源](docs/images/README.md#当前素材) · [早期插件图](docs/images/voiceport-app-bridge-20261116.webp)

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

最新下载版的功能变更、构建号和对应源码提交见 [发布说明](https://github.com/forwaryan/voiceport/releases/latest)。设置路径以所用版本的界面为准。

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
