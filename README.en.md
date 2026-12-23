# VoicePort

**Use one app’s speech-to-text in another app’s text field.** Dictate into a document, terminal, or chat through an adapter, and have VoicePort try to insert the text at the original cursor. You can also use an on-device model or a compatible API.

[Quick start](#quick-start) · [简体中文](README.md)

<table>
  <thead>
    <tr><th scope="col">Quick panel</th><th scope="col">Speech models</th></tr>
  </thead>
  <tbody>
    <tr>
      <td align="center" valign="top"><a href="docs/images/voiceport-quick-panel-preview-macos.webp"><img src="docs/images/voiceport-quick-panel-preview-macos.webp" alt="The VoicePort quick panel in Chinese shows automatic insertion enabled, ChatGPT as the selected source, and the shortcut to start or stop dictation." width="340"></a></td>
      <td align="center" valign="top"><a href="docs/images/voiceport-speech-models-macos.png"><img src="docs/images/voiceport-speech-models-macos.png" alt="The speech models window in Chinese shows on-device models, a language filter, and controls to import or download models such as Whisper and SenseVoice." width="340"></a></td>
    </tr>
  </tbody>
</table>

## Quick start

1. **Install.** Download the ZIP ending in `macos-arm64.zip`, `INSTALL.zh-CN.md`, and `SHA256SUMS.txt` from the same release. Follow the [release installation steps (Chinese)](docs/MACOS_UPDATES.md#安装-github-下载版) to verify the archive and signature. After installing, open `~/Applications/VoicePort.app`.
2. **Choose a source.** See the current source in the [first-run check (“首次使用与自检”)](docs/USAGE.md#首次使用与自检).

   <p><a href="docs/images/voiceport-dictation-source-choice-en.webp"><img src="docs/images/voiceport-dictation-source-choice-en.webp" alt="A person says ‘Meeting at 3 pm,’ and the same words appear in the text field. Top: audio uploads to ChatGPT after recording. Bottom: audio stays on the Mac and is transcribed there." width="460"></a><br><sub>One phrase, two dictation routes (illustration)</sub></p>

   - **ChatGPT (default):** Reuse your ChatGPT sign-in from Codex, or run `codex login`. VoicePort uploads the audio to ChatGPT after you stop recording.
   - **On-device model:** On Apple silicon, download a model and its engine in Speech Models (“语音模型…”), then select it in Transcription Sources (“转写来源”). Downloads need internet access. Transcription runs offline on your Mac, with no account required.
3. **Grant permissions.** Dictation needs microphone access. Automatic insertion also needs Accessibility access. Choose transcription-only mode if you want to review or copy the text manually.
4. **Dictate one sentence.** Put the cursor in the target app’s text field. Press **Control + Option + Space** and wait for the recording indicator (“正在录音”) before speaking. Press the shortcut again when you finish. The menu bar panel shows the active source. The workbench lets you review or copy the result.

### Platform support

- **Apple silicon Mac.** The development preview supports macOS 13+ and is self-signed with VoicePort Local Signing. It has no Apple notarization.
- **Intel Mac.** Builds and runtime behavior still need verification.
- **Windows x64.** The source includes a tray UI and a global dictation shortcut. CI covers compilation, linking, and offline tests. Desktop operation, microphone capture, and cross-app insertion still need verification. A Windows download is unavailable.

## How dictation works

With automatic insertion on, VoicePort attempts to place the transcript where you started recording.

<p><img src="docs/images/voiceport-voice-to-cursor.webp" alt="Illustration of dictation insertion. The upper field shows the recording indicator and original cursor. In the same field below, the dictated time, 10:30, has been added at that cursor." width="420"><br><sub>Dictation insertion illustration</sub></p>

- **If the input position changes.** Switching targets, moving the cursor, or editing can stop further insertion.
- **After recording.** If the status says the input was submitted, check the original field before pasting manually. The result remains available to copy. Review the inserted text before running a command or sending a message.

## Transcription sources

Each recording uses one selected source. That choice determines whether transcription runs offline and where the audio goes. Check availability and the audio destination in Transcription Sources before switching.

- **On-device models.** Download or import SenseVoice, Whisper, or another supported model. Recognition runs on the Mac. Filter models by language or preview mode. Some models offer a streaming text preview.
- **ChatGPT.** The default source uses your Codex ChatGPT sign-in and sends audio to the ChatGPT transcription endpoint after recording. The optional on-device text preview uses macOS Speech Recognition permission.
- **Compatible HTTP API.** In the add-source menu, choose the option to connect a transcription API. Select GPT Transcribe or enter a compatible service’s transcription address, model, and required key. VoicePort sends audio to that endpoint. The service decides how it processes, retains, or forwards the audio.
- **App or service plugin.** VoicePort hands the recording to a local adapter. That program may forward audio to the app or service it calls.

### Connect an app with a plugin

A plugin calls an app or service’s existing speech-to-text capability. Each source saves a plugin and the settings it needs. You can use the same source to dictate into different apps.

<a href="docs/images/voiceport-app-bridge.svg"><img src="docs/images/voiceport-app-bridge.svg" alt="VoicePort passes recorded audio through an adapter plugin to the selected source app or service. Text returns through the adapter and can be inserted into the original text field." width="580"></a>

- **Install an adapter.** Install the adapter program and import its local JSON manifest from the add-source menu. Review the program and arguments, then configure, enable, and select the source. The program runs with your user permissions when transcribing.
- **Try QQ SmartPtt.** The experimental adapter was tested with a separate QQ instance and synthetic speech. It requires the bridge, a QQ sign-in, and network access. WeChat can be a target for text input. Its speech recognition is currently unavailable as a source. [QQ bridge setup (Chinese)](scripts/qq_bridge/README.md)
- **Write an adapter.** External v1 plugins exchange JSONL over a local program’s stdin and stdout. After recording, VoicePort hands the program WAV audio, the language, and the source settings, then reads the returned text. [Plugin protocol](docs/TRANSCRIPTION_PLUGINS.md)

## Workbench and settings

- **Audio files.** Transcribe WAV, M4A, and MP3 files and export TXT or Markdown. With an on-device model, you can select up to 16 files at once and retry individual failures.
- **Dictation settings.** Choose a microphone, customize your shortcut, or use hold-to-talk. The dictionary can replace terms, and app-specific output rules can apply a saved dictation profile.
- **Dictation history.** Eligible final transcripts stay on the Mac. Search by app, text, or delivery status, and clear the history when needed.

## CLI and integration

The macOS bundle includes the matching CLI. `status` queries the running app. `skills get` reads the bundled guides offline.

```bash
voiceport="$HOME/Applications/VoicePort.app/Contents/MacOS/voiceport"
"$voiceport" --json status
"$voiceport" skills get plugins
```

On an Apple silicon Mac with Whisper Tiny and its recognition engine installed, transcribe an existing recording offline. The app can be closed.

```bash
"$voiceport" transcribe-local ./sample.wav --model orca:whisper-tiny --language en
```

The `file` command group uses the running app to process audio files. `transcribe` uses ChatGPT. A dictation started from the CLI returns its result through the CLI. Automatic insertion is a GUI dictation feature.

[CLI command reference](docs/CLI.md)

## Build from source

On an Apple silicon Mac, install Rust 1.95, macOS Command Line Tools, and Python 3.11 or later. Follow the [packaging steps](docs/PACKAGING.md#packaging-and-product-correspondence) to build the app bundle, then install it with `scripts/install_app.py` from this repository. Before updating an existing install, finish any active task, quit the app from the menu bar, and verify the installation path and signing identity.

## Contributing

Contributions are welcome, including app adapters and input compatibility fixes. For an adapter, include how to invoke it, its runtime dependencies, and what you tested. For an input issue, include your OS version, target app, transcription source, and steps to reproduce. [Report an issue](https://github.com/forwaryan/voiceport/issues)

VoicePort is available under the [MIT License](LICENSE).
