# VoicePort

**Use one app’s speech-to-text in another app’s text field.** Press a shortcut to dictate into a document, terminal, or chat. VoicePort tries to insert the text at the original cursor.

[Quick start](#quick-start) · [简体中文](README.md)

<table>
  <thead>
    <tr><th scope="col">Quick panel</th><th scope="col">Speech models</th></tr>
  </thead>
  <tbody>
    <tr>
      <td align="center" valign="top"><a href="docs/images/voiceport-v0.3.50-quick-panel-macos.webp"><img src="docs/images/voiceport-v0.3.50-quick-panel-macos.webp" alt="macOS Quick Panel in Chinese: start dictation, switch sources, or open the full app." width="340"></a></td>
      <td align="center" valign="top"><a href="docs/images/voiceport-v0.3.50-speech-models-macos.webp"><img src="docs/images/voiceport-v0.3.50-speech-models-macos.webp" alt="macOS Speech Models window in Chinese: filter by language or preview mode, see the Whisper Tiny recommendation, and import or download a model." width="340"></a></td>
    </tr>
  </tbody>
</table>

## Quick start

**Apple silicon Macs · macOS 13+** (self-signed development preview; not notarized by Apple).

1. **Install.** Get the macOS arm64 ZIP and matching files from [Releases](https://github.com/forwaryan/voiceport/releases/latest). [Verify and install the bundle](docs/MACOS_UPDATES.md#安装-github-下载版), then open `~/Applications/VoicePort.app`.
2. **Choose a source.** ChatGPT uploads audio after recording. [On-device transcription](#transcription-sources) keeps audio on your Mac. [Check your source](docs/USAGE.md#首次使用与自检).

   <table>
     <thead><tr><th scope="col">ChatGPT cloud</th><th scope="col">On-device Mac</th></tr></thead>
     <tbody><tr>
       <td align="center"><a href="docs/images/voiceport-dictation-source-chatgpt-en.webp"><img src="docs/images/voiceport-dictation-source-chatgpt-en.webp" alt="Cloud transcription illustration: say ‘Meeting at 3 pm,’ upload the audio after recording, and get the words back in the text field." width="220"></a></td>
       <td align="center"><a href="docs/images/voiceport-dictation-source-on-device-en.webp"><img src="docs/images/voiceport-dictation-source-on-device-en.webp" alt="On-device transcription illustration: the Mac turns ‘Meeting at 3 pm’ into text without sending the audio away." width="220"></a></td>
     </tr></tbody>
   </table>

3. **Grant permissions.** Allow microphone access. Automatic insertion also needs Accessibility access; transcription-only mode skips it.
4. **Try a sentence.** Focus a text field and press **Control + Option + Space**. Wait for “正在录音” (recording) before speaking. Press again to stop. Review or copy the text in Dictation Results.

**Other platforms:** Intel Mac builds and runtime are unverified. [Windows x64](docs/WINDOWS.md) has a tray and global shortcut in source, with CI for compilation, linking, and offline tests. Desktop use, microphone capture, and cross-app insertion are unverified; no download is available. The [Linux x86_64 local dictation preview](docs/LINUX.md) supports browser recording, offline file recognition and copying results without API keys.

## Transcription sources

- **ChatGPT (default):** Reuse your ChatGPT sign-in from Codex or run `codex login`.
- **On-device model:** On Apple silicon, go online to download a model and its engine in Speech Models (“语音模型…”), then select it in Transcription Sources (“转写来源”). Transcription runs offline, with no account needed.

You can also [connect a compatible HTTP API](docs/USAGE.md#来源管理与测试). Audio goes to the endpoint you configure.

## Connect an app with a plugin

Reuse the speech-to-text capability of an app or service you already use. A local adapter receives the recording and may forward it to that app or service.

<a href="docs/images/voiceport-app-bridge.svg"><img src="docs/images/voiceport-app-bridge.svg" alt="VoicePort sends audio through an adapter plugin to the source app or service. The transcript returns and can be inserted into the original field." width="580"></a>

After installing an adapter, [import its manifest and select it as a source](docs/TRANSCRIPTION_PLUGINS.md#使用). The [experimental QQ SmartPtt bridge](scripts/qq_bridge/README.md) needs bridge setup, QQ sign-in, and internet access. WeChat is a text target, not a speech source.

## How dictation works

With automatic insertion on, VoicePort tries to put the text where your cursor was when dictation started, as illustrated below.

<a href="docs/images/voiceport-voice-to-middle-cursor-en.webp"><img src="docs/images/voiceport-voice-to-middle-cursor-en.webp" alt="Mid-sentence insertion illustration: place the cursor after ‘Meet at’, then say ‘3 pm’. The result is ‘Meet at 3 pm in Room 4.’ with the original words still in place." width="520"></a>

Switching apps, moving the cursor, or editing can stop insertion. If VoicePort says the text was submitted, check the original field before pasting manually. [Automatic insertion and recovery](docs/USAGE.md#自动输入与恢复)

## Find and copy a transcript

Search local dictation history by app, text, or delivery status, then select a result to copy it. [Dictation history guide](docs/USAGE.md#最近听写)

<a href="docs/images/voiceport-v0.3.50-recent-dictation-en-macos.webp"><img src="docs/images/voiceport-v0.3.50-recent-dictation-en-macos.webp" alt="Recent Dictation window in Chinese, filtered to TextEdit, with an English sample transcript and a Copy button." width="560"></a>

## More ways to use it

- **Transcribe a file:** Import WAV, M4A, or MP3 and export TXT or Markdown. [File transcription](docs/USAGE.md#转写音频文件)
- **Customize dictation:** Change your shortcut, enable the dictionary, or set output rules by app. [Shortcuts](docs/USAGE.md#自定义快捷键) · [Dictionary and output](docs/DICTATION_WORKFLOWS.md)
- **Transcribe from the terminal:** Use the CLI in the macOS bundle to check status or transcribe an existing recording. [CLI guide](docs/CLI.md)

[Build from source](docs/PACKAGING.md#packaging-and-product-correspondence) · [Report an issue](https://github.com/forwaryan/voiceport/issues) · [MIT License](LICENSE)
