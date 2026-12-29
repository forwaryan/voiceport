# 本地语音模型

在「偏好设置」中滚到底部的「来源与模型」，点「语音模型…」。窗口可浏览、下载本机模型及安装识别引擎。「管理转写来源…」打开来源管理窗口，可配置 GPT Transcribe 或 OpenAI-compatible 服务。 [云端配置](CUSTOM_SOURCES.md#云端配置)

可以按支持的语言和预览方式筛选，按模型大小从小到大或从大到小排序。已安装模型可点「前往来源」预览该模型；当前语言不兼容时，点「选兼容语言…」也进入同一来源页。选择兼容语言后，点「用于下一轮听写」一起保存来源和语言。「所有语言」是浏览筛选，不会改动「听写语言」。模型大小不代表速度或识别质量；「已安装」与「使用中」分别表示模型可在本机找到和当前所用来源。

「本地推荐」按「听写语言」和所选预览方式，从固定 ONNX 目录中选下载量最小的兼容模型。大小相同时按稳定来源 ID 排序。推荐位于筛选前，显示推荐理由、出字方式、模型下载量及安装状态。浏览语言、「已安装」和列表排序只影响下方列表。选择自动听写时，各模型仍按自身语言范围识别。中文或英语选择实时预览时建议 Paraformer，选择「全部预览方式」时建议 Whisper Tiny。粤语选择「全部预览方式」时建议 SenseVoice Small，选择实时预览时没有兼容模型。打开窗口、查看建议或改变浏览筛选均只读。CLI 查询见 [本地模型命令](../skills/voiceport/references/cli.md#local-models)。

在推荐区点「下载模型」可下载模型和所需的共享引擎。固定模型文件齐全但所需引擎不可用时，点「安装识别引擎」单独安装引擎。模型文件损坏时可点「更新 / 重装」。安装后，点「设为当前来源」将可用模型用于后续听写。正在刷新或已在使用时，推荐区只显示状态。

## 手动配置备用模型

在「偏好设置 → 来源与模型 → 失败重试」查看录音保留期限和音频去向，展开备用模型列表。选择标有「可添加」的本机模型，点「添加」加入末尾。列表按编号显示已保存的顺序。选择已添加的模型，点「上移」「下移」或「移除」。每次操作都保存在本机，首次使用和升级时列表为空。

面板按当前全局来源、识别语言和最近一次来源检查预览可用项。当前来源、语言不兼容的模型和不可用的模型不能加入。已保存的模型遇到这些情况时保留编号，暂时跳过。重新选择语言、切换来源或在「转写来源」刷新后，符合条件的模型恢复原位置。设置损坏时按空列表处理，重新添加可覆盖旧值。

在「听写结果」点「保留并重试…」时，列表先按保存顺序列出支持本轮录音语言、当前可用的本机备用模型。上一次实际使用的来源（包括场景指定的模型或上次手选的模型）和其他可用来源仍按原顺序列在后面。每次都要手选来源并确认音频去向。列表会提示未配置备用模型或当前没有可用的备用模型。配置只保存在本机，不会下载模型、发送音频或自动切换来源。命令行重试沿用原录音的来源快照。

## 只读使用 Orca 的 GGUF

在 Apple 芯片 Mac 上打开「语音模型…」，等待自动检查完成。找到标有 **Orca GGUF** 的行，点「前往来源」，然后确认「用于下一轮听写」。需要手动刷新时，先关闭模型窗口，在工作台的「转写来源」页点「刷新」，等检查完成后再打开「语音模型…」。已有的 ONNX 来源、云端来源和听写语言都不会因刷新而改变。一次明确选择同时保存来源 ID，重开后仍指向该格式。移走模型后，已保存的选择仍会保留。快捷面板会显示「当前来源不可用」和「更换来源」。即使刚才还看见「开始听写」，点击时复查失败也不会录音。若在切换前移走或替换文件，来源页、快捷面板和 CLI 都会拒绝将旧条目保存为新首选。恢复原件后再刷新即可。模型详情显示原因、文件名、大小、完整 SHA-256 和许可。

VoicePort 从 `~/Library/Application Support/orca/speech-models/` 直接读取下列两个固定文件。引擎已内置，无需启动 Orca、安装 sherpa-onnx 或额外下载 Silero VAD。不会复制、转换或更新模型，下载、导入、更新和删除操作对这两行均不可用。

| 来源 ID | 相对路径 | 语言 | 原件声明的权重许可 |
| --- | --- | --- | --- |
| `orca:gguf-sensevoice-small` | `sense-voice-zh-en-ja-ko-yue/SenseVoiceSmall-Q8_0.gguf` | 自动、中、英、日、韩、粤 | FunASR Model License v1.1 |
| `orca:gguf-whisper-tiny` | `whisper-tiny/whisper-tiny-Q8_0.gguf` | 自动、99 种 Whisper 语言，不含粤语 | Apache-2.0 |

两者均在停止后分段识别。App 文件转写也可选择相同来源。独立 CLI 可在 App 关闭时运行，默认自动检测语言，支持正文、TXT 和 Markdown。GGUF 暂不提供 SRT。

```sh
voiceport --json transcribe-local ./sample.wav --model orca:gguf-sensevoice-small
voiceport --json transcribe-local ./sample.wav --model orca:gguf-whisper-tiny --language en
```

只接受[目录](../crates/voiceport-macos/src/model_library/catalog.rs)中大小和 SHA-256 均匹配的 GGUF v3 Q8_0 版本。后台发现、明确刷新及每次实际加载都会先核对磁盘和文件编号，再重新计算摘要。引擎多次打开文件时使用同一编号，来源选择、应用规则和 CLI 仍使用原来的来源 ID 和模型路径。若显示「无法按文件编号访问 Orca GGUF 原件」，请检查原件是否可读、所在磁盘是否支持 macOS 按文件编号打开，再按上面的步骤手动刷新。编号无法解析或指向其他文件时，VoicePort 会停用该来源。窗口轮询只检查可读性、文件编号、字节数和纳秒级修改及状态变更时间，并复用同一文件的成功或失败结果。身份变化后先停用旧条目，打开模型窗口可触发后台复查。若同一原件上次加载失败，后台复查还会重试打开模型、创建识别会话，成功后才恢复可用。期间即使遇到临时读取错误，下次校验通过后仍须成功打开识别会话。也可以先关闭模型窗口，在「转写来源」点「刷新」主动重试。

内置 [transcribe.cpp 0.4.1](../crates/voiceport-macos/src/local_runtime/SOURCE.md) 使用双线程 CPU，加载时检查模型架构和变体，加载前后核对文件身份。应用规则同样只读核验原件。缺少依赖、版本不匹配、加载期间文件变化或识别截断时报告错误，不会改用同名 ONNX 或云端。若单文件或批量任务无法打开 GGUF 原件或创建识别会话，返回 `source_unavailable`。同一模型仍不可用时，App 队列的后续文件和「只重试失败」会显示加载原因。请按提示在 Orca 中检查原件或检查内置引擎，再刷新模型。解码失败或结果截断返回 `transcription_error`，不会把该文件前几段的文字作为完整结果。

## 可下载安装的 ONNX 模型

VoicePort 需要用 `HOME` 确认写入目录与 Orca 原件相互独立。即使指定了 `VOICEPORT_MODELS_PATH`，缺少有效的 `HOME` 时仍会停用安装、导入、更新和删除。已有的独立 ONNX 模型仍可使用。请恢复 `HOME` 为用户主目录的绝对路径，再重启 VoicePort。

| 模型 | 模型下载大小 | 支持范围 | 识别方式 |
| --- | ---: | --- | --- |
| SenseVoice Small | 239.5 MB | 中文、英语、日语、韩语、粤语 | 停止后在本机分段识别 |
| Whisper Large v3 Turbo | 1.04 GB | 100 种语言，含粤语 | 停止后在本机分段识别 |
| Paraformer · 中英双语 | 237.2 MB | 中文、英语 | 流式预览并在本机完成最终识别 |
| Whisper Tiny | 103.6 MB | 99 种语言，不含粤语 | 录音中可在本机分段识别，停录后一次出字 |
| Parakeet TDT v3 | 670.6 MB | 25 种欧洲语言，自动识别 | 停止后在本机分段识别 |
| Parakeet TDT v2 | 661.3 MB | 英语 | 停止后在本机分段识别 |
| Parakeet Unified EN | 663.0 MB | 英语 | 流式预览，560 ms 缓冲上下文 |
| Nemotron 3.5 | 682.2 MB | 28 个可选择语言代码，包含中、英、日、韩 | 多语言流式预览，560 ms 缓存上下文 |

大小为固定 ONNX int8 文件集的十进制下载量，另计共享识别引擎约 **10.0 MB**。560 ms 是模型上下文配置，实际 CPU 识别延迟取决于设备。窗口质量统一显示「未测量」；没有同音频准确率或速度排名。模型不支持当前听写语言时，列表会显示原因。旧的不兼容设置仍会在准备录音前被拒绝。

本地识别支持 **Apple Silicon / arm64 macOS**。音频留在本机，不读取云端登录；下载需要联网，识别无需联网。下载、导入和更新不会自动更改转写来源，在「转写来源」确认后才切换。模型缺失或识别失败会报告错误，不会自动上传云端。

安装后可关闭 App，用 `voiceport transcribe-local AUDIO --model ID` 转写已有文件。命令复用下文的模型/引擎发现和文件校验，不读取当前来源选择，不触发安装或下载。默认语言为 `auto`；需要显式语言时传 `--language CODE`。使用 ONNX 时，命令在加载前按固定发行物校验两份引擎库的字节数和 SHA-256，再从本次运行的私有副本加载。兼容 2.0.1 和 1.12.37 的原始发行库。缺少模型或引擎时，先在「语音模型」安装，再运行文件命令。若库与发行物不符，可先移出该引擎目录再安装，保留已有模型。支持范围与回执见 [独立本地文件转写](../skills/voiceport/references/cli.md#standalone-local-file-transcription)。

### 文件字幕（SRT）

Apple Silicon macOS 上使用 **Whisper Tiny 与 sherpa-onnx 2.0.1** 转写文件时，可以把识别器返回的分段导出为 UTF‑8 `.srt`。每段使用识别器给出的起点、时长和文字。时码按原音频坐标换算为毫秒，跨识别块继续累计，段落之间的静音保留在时间轴上。时码边界随识别结果而定。

正文、TXT 和 Markdown 始终使用普通解码的文字。符合资格的 App 文件任务、以及指定 `--format srt` 的独立 CLI，会复用已解码的 PCM，额外在含识别文字的块上运行时码识别。其他独立 CLI 调用只运行普通识别。额外识别可能增加本地耗时与内存；发现时码无效或分段文字不能覆盖对应的普通正文时，不再尝试该文件的后续时码。取消在原生调用前后生效，正在运行的原生解码须先返回。

分段时码缺失、不完整或无效时，普通正文仍可读取并导出 TXT 或 Markdown。SRT 导出返回 `missing_timestamps`，不创建该文件。其他来源、模型或旧引擎请求 SRT 时返回 `unsupported_format`。在批量转写中，SRT 导出会继续保存具有有效时码的成功项，并分别报告其他项的导出错误。写入沿用普通文件导出的新文件命名和防覆盖规则。

参考 [Buzz 的分段与导出](https://github.com/chidiwilliams/buzz/blob/804acd28eb8cf77ee6bdbbeee7fdb11c395a69d6/docs/docs/usage/6_transcription_viewer.md#L18-L28) 和 [whisper.cpp 的 SRT 写入](https://github.com/ggml-org/whisper.cpp/blob/197887742188b0ca0368e350b6815e57a80e1375/examples/cli/cli.cpp#L503-L521)。

## 推荐模型 · 仅供参考

在 macOS「语音模型」窗口点「推荐模型 · 仅供参考…」，按用途查看三个外部包。点对应的「打开 … 包页…」才会在默认浏览器打开 Hugging Face 文件列表。VoicePort 不下载、不安装、不导入这三款，也不能用它们听写或转写文件。它们不参与「本地推荐」，不改变来源或语言。要在 VoicePort 中使用中英双语实时预览，可在原列表明确下载 Paraformer。

| 用途 | 发布者与包页 | 权重及运行环境 | 仓库约大小 |
| --- | --- | --- | ---: |
| 中英混说 | [mlx-community/Qwen3-ASR-1.7B-8bit](https://huggingface.co/mlx-community/Qwen3-ASR-1.7B-8bit/tree/main) | MLX 8bit，Apple 芯片 Mac | 2.47 GB |
| 轻量听写 | [mlx-community/Qwen3-ASR-0.6B-4bit](https://huggingface.co/mlx-community/Qwen3-ASR-0.6B-4bit/tree/main) | MLX 4bit，Apple 芯片 Mac | 713 MB |
| 多人转写、区分说话人 | [OpenMOSS-Team/MOSS-Transcribe-Diarize](https://huggingface.co/OpenMOSS-Team/MOSS-Transcribe-Diarize/tree/main) | Transformers 原包，[官方示例](https://github.com/OpenMOSS/MOSS-Transcribe-Diarize)使用 CUDA，未确认原包的 macOS 支持 | 1.83 GB |

三包均标注 Apache-2.0，权重为 Safetensors。两款 Qwen 是 [Qwen3-ASR](https://github.com/QwenLM/Qwen3-ASR) 的社区量化版，不是 GGUF，也不是 VoicePort 可安装的 ONNX 文件集。大小按 [Voxt 固定版本的包估值](https://github.com/hehehai/voxt/blob/baa6f316a6648cc0ef90c70d724acd10085eedaa/Voxt/Transcription/MLXModelSupport.swift)取整，与文件列表核对，非运行内存。用途不是 VoicePort 实测的准确率或速度排名。

**识别词表与转写后替换不同。** Orca 事项 #99 的 Qwen3-ASR-0.6B int8 词表是隔离实验，不是这里的 4bit 包。13 对样本中，中英混说的目标命中从 1/5 到 4/5，同时出现近音误识和弱语音复读。不能外推到 1.7B、MOSS 或 Voxt 2。VoicePort 没有提供该识别词表；[本机词典](DICTATION_WORKFLOWS.md)只在转写或可选的云端整理后替换文字，不向识别模型传词。

## 下载、导入、更新与删除

1. 在「全部模型」选择「下载」。首次会安装 sherpa-onnx **2.0.1** 共享引擎，也可先点击「安装识别引擎」，再离线导入模型。
2. 窗口显示当前文件、进度和已下载大小。下载失败时会显示文件名及原因。「取消下载」会取消当前任务并清理暂存文件。关闭窗口时若有任务，先请求取消并等待后台清理。
3. 安装完成后点击「前往来源」，然后确认「用于下一轮听写」。来源和语言保存在 VoicePort 偏好中，不修改 Orca 设置。「已安装」可筛选本机已有的来源。
4. 「导入…」选择固定 ONNX 文件集所在文件夹。VoicePort 复制并核验每件文件的大小和 SHA-256；不执行其中脚本，不修改原文件。导入本身不联网；缺少兼容引擎时先明确安装引擎。
5. 「旧副本可用 · 可更新」表示权重仍可使用，但缺少当前安装回执或完整随附资料。可以点「前往来源」并确认继续使用，或点「更新」。当前自有副本也提供「重装」；不可用副本提供「更新 / 重装」。
6. 更新先在独立暂存目录完成下载、校验和许可写入，再用原子目录交换替换旧副本。失败或取消保留旧副本，安装期间不会发现半成品。升级不会改动 Orca 的文件。
7. 「删除」只移除 VoicePort 副本。当前所选模型须先切换到其他来源；保存的来源丢失后保留不可用选择，直到用户修复或主动更改，不自动回退。
8. 「详情」展示稳定来源 ID、语言、固定文件大小、完整 SHA-256、带 revision 的上游地址及许可/归属材料。

首次安装模型后即使模型阶段被取消，已经完整安装的共享引擎仍会保留。本版不做断点续传，也不自动后台升级。不同 VoicePort 实例通过文件锁串行安装。安装、更新及删除前会核对写入目录和实际目标。若它们与 Orca 目录或原件所在目录相同、互相包含，或软链接导致归属无法确认，操作将被拒绝。请将 VoicePort 的存储指向独立目录。窗口打开期间暂停录音、快捷键启动和其他来源编辑，避免安装、删除与识别争用文件。退出 App 会请求取消安装，等后台释放文件后退出。

## 存储与格式

VoicePort 独立存储，不要求安装 Orca：

```text
~/Library/Application Support/VoicePort/speech-models/
  runtime-2.0.1/
    package.json
    libsherpa-onnx-c-api.dylib
    libonnxruntime.dylib
    LICENSE-sherpa-onnx.txt
    LICENSE-ONNX-Runtime.txt
    ThirdPartyNotices-ONNX-Runtime.txt
  paraformer-bilingual-zh-en/
  whisper-tiny/
  whisper-large-v3-turbo/
  sensevoice/
  parakeet-tdt-v3/
  parakeet-tdt-v2/
  parakeet-unified-en/
  nemotron-3.5/
```

每件模型的文件名以 [固定目录](../crates/voiceport-macos/src/model_library/catalog.rs) 和窗口「详情」为准。四种新增模型均为 `encoder.int8.onnx`、`decoder.int8.onnx`、`joiner.int8.onnx`、`tokens.txt`。新安装副本写入 `VOICEPORT_MODEL.json`；有权重许可与归属要求的模型同时保留 `MODEL_LICENSE.txt`、`ATTRIBUTION.txt` 以及适用的 `Notice.txt`。下载和离线导入使用相同的资料，不需要另行联网获取。

「导入…」只接受目录中固定 revision 对应的 ONNX 文件集。任意改名文件、GGML/GGUF、zip、其他精度或版本不会通过。导入拒绝符号链接、FIFO 等特殊文件，打开后再次核验实际 descriptor 类型。

旧 `runtime-1.12.37` 可继续供原四模型和 TDT 模型使用；Unified EN 与 Nemotron 3.5 必须使用 2.0.1。安装引擎入口检查当前 2.0.1，不会因存在旧引擎而隐藏升级入口。C 桥针对两个版本分别使用其原始 C 头文件和配置布局，核对实际加载版本。

兼容的既有 Orca 模型仍只读发现于 `~/Library/Application Support/orca/speech-models/`，并可只读复用其旧 sherpa 1.12.37 引擎。同名 GGUF 由独立来源加载。对 ONNX，VoicePort 自有副本优先；自有副本损坏时明确显示不可用，不悄悄改用另一份文件。

稳定来源 ID 保留 `chatgpt`、`orca:paraformer-bilingual-zh-en`、`orca:whisper-tiny`、`orca:sensevoice`、`orca:whisper-large-v3-turbo`，新增 `orca:parakeet-tdt-v3`、`orca:parakeet-tdt-v2`、`orca:parakeet-unified-en`、`orca:nemotron-3.5`。`orca:` 是历史 ID，不表示必须安装 Orca。

## 固定来源与许可

模型管理参考 [Handy](https://github.com/cjpais/Handy/tree/aca8985190c3ad7f361d8a80cb30f179513ed690) 的离线目录、安装与选择分离、逐文件校验和暂存发布机制，以及 Orca 的模型列表交互。没有执行第三方安装脚本。

下列转换仓库由 sherpa 维护者提供，原始模型作者另列。完整逐文件 SHA-256、大小、固定 URL 见 [catalog.rs](../crates/voiceport-macos/src/model_library/catalog.rs)，不从浮动 `main` 下载。

| 模型 | ONNX 转换仓库及固定 revision | 权重许可 |
| --- | --- | --- |
| Paraformer | `csukuangfj/sherpa-onnx-streaming-paraformer-bilingual-zh-en` · `8e40c43232a1c5c66c82111efc5820d3accca11b` | 转换模型卡声明 Apache-2.0，注明来源 ModelScope |
| Whisper Tiny | `csukuangfj/sherpa-onnx-whisper-tiny` · `65176e2deb88badc814a94058666cadccc29b61c` | OpenAI Whisper MIT |
| Whisper Large v3 Turbo | `csukuangfj/sherpa-onnx-whisper-turbo` · `2ca6ff69fc878651b770880507669577ac41c2ff` | OpenAI Whisper MIT |
| SenseVoice | `csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17` · `2365baeacb507f821a0c8120fcee3d484dba7a07` | FunAudioLLM SenseVoiceSmall：FunASR 自定义模型许可 v1.1 |
| Parakeet TDT v3 | `csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8` · `ed5d745623472f97cfc2e6c2916ee248798fc5a8` | NVIDIA 原模型 CC BY 4.0 |
| Parakeet TDT v2 | `csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8` · `84b478d541cdbf0c296a7ab5f1e20a6f8f998114` | NVIDIA 原模型 CC BY 4.0 |
| Parakeet Unified EN | `csukuangfj2/sherpa-onnx-nemo-parakeet-unified-en-0.6b-int8-streaming-560ms` · `7551fd26fc810cc1e4e043e608db4d13b59be31e` | NVIDIA Open Model License Agreement（2025-10-24） |
| Nemotron 3.5 | `csukuangfj2/sherpa-onnx-nemotron-3.5-asr-streaming-0.6b-560ms-int8-2026-06-11` · `ab43d895f5985b1bbab8b6eac8607fcdc05343f3` | OpenMDW License Agreement v1.1 |

Nemotron 的原始模型准确对应 [`nvidia/nemotron-3.5-asr-streaming-0.6b`](https://huggingface.co/nvidia/nemotron-3.5-asr-streaming-0.6b/tree/ea30d66debe3740a08b573244286791d423d6b3e)，没有用旧的仅英语 Nemotron 替代。Parakeet 原始模型分别是 `nvidia/parakeet-tdt-0.6b-v3`、`nvidia/parakeet-tdt-0.6b-v2`、`nvidia/parakeet-unified-en-0.6b`；原模型 revision、完整许可和 ONNX 导出/量化修改说明随副本保留。

引擎为 npm `sherpa-onnx-darwin-arm64@2.0.1`，实际版本来源 git `af2d8d81dbfa61c4cea4c568da78f3982edca005`。归档下载量为 10,013,200 bytes，同时核验 SHA-256 与 registry SHA-512 integrity。安装只提取白名单内的 `package.json` 和两个 dylib。应用随附 sherpa Apache-2.0 许可、ONNX Runtime 1.28.2 MIT 许可及第三方声明，安装时写入引擎目录。

## 语言、识别与权限

语言菜单与 CLI 使用同一稳定代码表。每种模型有独立支持集，菜单可选不代表每个模型都支持。自动模式使用模型自身检测；仅英语模型的自动模式仍按英语识别。

- Paraformer：自动、`zh`、`en`。
- SenseVoice：自动、`zh`、`en`、`ja`、`ko`、`yue`。
- Whisper Tiny：99 种 Whisper 语言；Turbo：100 种，增加 `yue`。显式语言作为 Whisper 解码提示。
- Parakeet TDT v3：`bg`、`hr`、`cs`、`da`、`nl`、`en`、`et`、`fi`、`fr`、`de`、`el`、`hu`、`it`、`lv`、`lt`、`mt`、`pl`、`pt`、`ro`、`ru`、`sk`、`sl`、`es`、`sv`、`uk`；模型自身自动识别，选择代码用于兼容性校验。
- TDT v2 与 Unified EN：自动或 `en`。
- Nemotron 3.5：`en`、`es`、`fr`、`it`、`pt`、`nl`、`de`、`tr`、`ru`、`ar`、`hi`、`ja`、`ko`、`vi`、`uk`、`pl`、`sv`、`cs`、`no`、`da`、`bg`、`fi`、`hr`、`sk`、`zh`、`hu`、`ro`、`et`，或自动。上游区域变体归并成稳定代码；八个仅供 adaptation/fine-tuning 的语言区域不计为开箱支持。

本地来源只申请麦克风权限，不创建系统 Speech 预览。自动输入仍需要辅助功能授权；关闭自动输入可将结果保留在面板。语言和来源在开始录音时固定。失败后，命令行重试使用原快照，听写结果页手动选模型重试使用本次确认的来源。两种重试都关闭自动输入。

离线模型最多保留 180 秒归一化音频，每段最长 30 秒，在末尾五秒低能量窗口优先切分；长语句在分段边缘可能丢词或重复，没有跨段上下文或语义去重。流式模型在后台消费有界 PCM 队列，结束时补齐尾部上下文再获取最终文字；实时前缀投递继续遵循已有保护。单次录音最长三分钟。

任一时刻只有一个音频 tap，保留受保护 AAC 并将 PCM 放入有界队列，在后台混为单声道、重采样到 16 kHz。支持 float32/64、int16/32，交错/非交错，1–8 声道、8–192 kHz。[麦克风恢复](MICROPHONE.md#断连恢复)成功时，新 tap 会转换为本轮原始采集格式，再交给同一录音与识别流程。队列溢出时只在 AAC 已完整写入并验证的情况下保留录音供手动重试；无法确认设备或格式的录音不提交。

仅 ONNX Whisper Tiny（`orca:whisper-tiny`）的现场听写在积满 30 秒后，按 16 kHz 样本位置在最后五秒内选低能量切点，后台按顺序识别。停录且确认音频完整后补齐重采样尾部，剩余片段只处理一次，再交付一份终稿。短听写、文件转写和手动重试在音频完整后识别。

录音中若解码失败或待识别队列已满（最多等待一段），丢弃本轮试算，继续收集音频。正常封存后用同一模型和语言从头识别完整 PCM 一次。取消、采集断流、PCM 队列溢出或重采样失败时停止转写。整轮重跑失败沿用原有失败提示和手动重试条件。

模型载入和一次原生解码不能中途强制打断，取消在返回后生效。推理与 App 位于同一进程；底层库崩溃仍可能结束应用。C 桥核对版本并将常规 C++ 异常转为错误。

## 开发验证

GUI 隔离验证为测试实例设置非空绝对 `VOICEPORT_MODELS_PATH`，将自有模型与引擎存到专用目录；保留正常 HOME，配合独立 bundle ID、`VOICEPORT_SOURCES_PATH`、合成 CODEX_HOME 和私有控制 socket。模型 override 不改变 Orca 模型目录。App 可用 `--show-models` 直接打开模型库。

显式测试 `gguf_originals_decode_queued_audio_and_app_file` 需要上述两个原件与 `VOICEPORT_TEST_GGUF_WAV` 指定的合成英文 WAV。使用隔离 HOME 中的 Orca 模型根只读引用，独立 `VOICEPORT_MODELS_PATH`、`VOICEPORT_SOURCES_PATH` 和 `CODEX_HOME`。用 `say -v Samantha -o test.wav --data-format=LEI16@16000 'The quick brown fox jumps over the lazy dog.'` 生成样本，再运行 `cargo test -p voiceport-macos --lib --offline --locked gguf_originals_decode_queued_audio_and_app_file -- --ignored --nocapture`。该测试对照 App 文件路径和合成 PCM 队列，不启动麦克风。另一个显式测试 `gguf_originals_long_queue_matches_file_including_tail` 用 `VOICEPORT_TEST_GGUF_LONG_WAV` 指定的 31 至 40 秒、16 kHz 单声道英文合成样例，核对超过 30 秒时队列与文件结果一致，并核对首、中、尾的 London、fox、dreams 各出现一次。

普通测试不联网、不申请权限、不录音：

```sh
cargo test -p voiceport-macos --lib --offline --locked
```

显式 `official_download_installs_engine_and_model_and_decodes_silence` 用例下载固定引擎和模型后，通过生产桥解码合成静音。`VOICEPORT_TEST_MODEL` 指定目录中的稳定来源 ID；`VOICEPORT_TEST_RETAIN_ROOT` 如需保留安装必须是全新绝对目录，测试拒绝复用已有目标。`--offline` 约束 Cargo 依赖解析，此显式测试本身仍会下载。

`expanded_model_transcribes_pinned_public_fixture` 通过 `VOICEPORT_TEST_MODELS_ROOT`、`VOICEPORT_TEST_MODEL`、`VOICEPORT_TEST_PUBLIC_WAV` 指定专用安装和固定公开样例，对比正式文件转写与队列输入路径。公开英文 fixture 为固定 Tiny revision 的 `test_wavs/0.wav`（212,044 bytes，SHA-256 `6bc58a4efdf20daac252b6b1502632601a71efe0308f6757dc1eda34891a7e4f`）。单个英文样例不代表全部语言的准确率或跨模型质量评估；合成静音只证明协议与执行链。

2026-11-17 开发自检已对上述固定英文样例实际运行四个新增模型：Parakeet TDT v3、TDT v2、Unified EN、Nemotron 3.5 均产生非空转写，正式文件与队列输入的最终文字一致；Unified EN 与 Nemotron 也产生了非空实时预览。安装使用目录中固定的 ONNX 文件与摘要校验。同次兼容性自检也在 2.0.1 引擎下运行了原有 SenseVoice、Whisper Tiny、Whisper Large v3 Turbo 和 Paraformer，四种模型均产生非空转写且文件与队列路径一致。该单样例结果只证明这些执行路径可用，不提供准确率排名或全语言保证。

开发自检、不同会话的独立复核、GUI 操作、固定公开音频解码和真实麦克风/目标接收应分别记录。普通测试不外推真实录音、用户音频上传或生产 App 验收。
