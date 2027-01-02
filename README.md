# VoicePort

**把一个 App 的语音转文字能力，带到另一个 App 的输入框。** 用快捷键在文档、终端和聊天框里听写，VoicePort 尝试把文字写回原光标。

[快速开始](#快速开始) · [English](README.en.md)

<table>
  <thead>
    <tr><th scope="col">快捷面板</th><th scope="col">语音模型</th></tr>
  </thead>
  <tbody>
    <tr>
      <td align="center" valign="top"><a href="docs/images/voiceport-v0.3.50-quick-panel-macos.webp"><img src="docs/images/voiceport-v0.3.50-quick-panel-macos.webp" alt="macOS 快捷面板：开始听写、切换来源和打开完整界面。" width="340"></a></td>
      <td align="center" valign="top"><a href="docs/images/voiceport-v0.3.50-speech-models-macos.webp"><img src="docs/images/voiceport-v0.3.50-speech-models-macos.webp" alt="macOS 语音模型窗口：按语言或预览方式筛选模型，查看 Whisper Tiny 本地推荐并导入或下载模型。" width="340"></a></td>
    </tr>
  </tbody>
</table>

## 快速开始

**Apple 芯片 Mac · macOS 13+**（自签名开发预览，未经 Apple 公证）。

1. **安装。** 从[发行页](https://github.com/forwaryan/voiceport/releases/latest)下载同版的 macOS arm64 ZIP 和校验文件。按[安装指南](docs/MACOS_UPDATES.md#安装-github-下载版)校验、验签并安装，打开 `~/Applications/VoicePort.app`。
2. **选来源。** ChatGPT 停录后上传音频；[本机转写](#已有来源)让音频留在 Mac。[查看当前来源](docs/USAGE.md#首次使用与自检)。

   <table>
     <thead><tr><th scope="col">ChatGPT 云端</th><th scope="col">Mac 本机</th></tr></thead>
     <tbody><tr>
       <td align="center"><a href="docs/images/voiceport-dictation-source-chatgpt.webp"><img src="docs/images/voiceport-dictation-source-chatgpt.webp" alt="云端转写示意：说出「下午三点开会」，音频停录后上传，文字返回输入框。" width="220"></a></td>
       <td align="center"><a href="docs/images/voiceport-dictation-source-on-device.webp"><img src="docs/images/voiceport-dictation-source-on-device.webp" alt="本机转写示意：在同一台 Mac 上把「下午三点开会」转成文字并放进输入框。" width="220"></a></td>
     </tr></tbody>
   </table>

3. **授权。** 允许麦克风访问；自动输入还需辅助功能权限。选「改为仅转写」可跳过后者。
4. **试说一句。** 光标放到目标输入框，按 **Control + Option + Space**，等「正在录音」出现再说；再按一次结束。文字可在「听写结果」查看或复制。

**其他平台：** Intel Mac 的构建与运行待验证。[Windows x64](docs/WINDOWS.md) 已有托盘与全局快捷键入口，CI 覆盖编译、链接和离线测试；真实桌面、麦克风与跨 App 输入待验证，暂无下载包。
<!-- linux-preview --> [Linux x86_64 本地听写预览](docs/LINUX.md) 从源码独立运行，支持浏览器录音、文件离线转写及复制结果，不需要 API Key。

## 已有来源

- **ChatGPT（默认）：** 沿用 Codex 的 ChatGPT 登录，或运行 `codex login`。
- **本机模型：** Apple 芯片 Mac 在「语音模型…」联网下载模型和所需引擎，再到「转写来源」选用；转写离线完成，无需账号。

也可在[转写来源](docs/USAGE.md#来源管理与测试)连接兼容 HTTP API；音频发往你配置的端点。

## 通过插件接入 App

复用已有 App 或服务的语音转文字能力。录音交给本机适配程序，它可能把音频转发给所调用的 App 或服务。

<a href="docs/images/voiceport-app-bridge.svg"><img src="docs/images/voiceport-app-bridge.svg" alt="VoicePort 通过适配插件交给来源 App 或服务转写，文字返回后可写入原输入框。" width="580"></a>

装好适配程序后，[导入插件清单并选为来源](docs/TRANSCRIPTION_PLUGINS.md#使用)。试用 [QQ SmartPtt 实验性桥接](scripts/qq_bridge/README.md)需安装桥接、登录 QQ 并联网；微信仅可作输入目标。

## 听写如何工作

开启自动输入后，VoicePort 尝试把文字写回这轮听写开始时的光标位置（下图为示意）。

<a href="docs/images/voiceport-voice-to-middle-cursor.webp"><img src="docs/images/voiceport-voice-to-middle-cursor.webp" alt="句中回填示意：把光标放在「会议改到」和「，地点不变」之间，说「下午三点」。新增文字出现在原光标处，原文保留。" width="520"></a>

切换 App、移动光标或编辑文字可能停止写入。如果提示「已提交」，先检查原输入框，再决定是否手动粘贴。[自动输入与恢复](docs/USAGE.md#自动输入与恢复)

## 找回并复制听写

在「最近听写」按应用、正文或投递状态查找保存在本机的结果，选中一条即可复制。[最近听写指南](docs/USAGE.md#最近听写)

<a href="docs/images/voiceport-v0.3.50-recent-dictation-zh-macos.webp"><img src="docs/images/voiceport-v0.3.50-recent-dictation-zh-macos.webp" alt="最近听写实机画面：按应用筛选文本编辑，选中的示例结果显示正文与复制按钮。" width="560"></a>

## 更多用法

- **转写文件：** 导入 WAV、M4A 或 MP3，导出 TXT 或 Markdown。[文件转写](docs/USAGE.md#转写音频文件)
- **定制听写：** 改快捷键、启用个人词典，或按 App 应用输出规则。[快捷键](docs/USAGE.md#自定义快捷键) · [词典与输出](docs/DICTATION_WORKFLOWS.md)
- **命令行转写：** 用 macOS 安装包内的 CLI 查询状态，或转写已有录音。[CLI 指南](docs/CLI.md)

[从源码构建](docs/PACKAGING.md#packaging-and-product-correspondence) · [提交问题](https://github.com/forwaryan/voiceport/issues) · [MIT License](LICENSE)
