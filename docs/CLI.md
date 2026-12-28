# VoicePort CLI and product Skill

`voiceport` is the public executable. `voiceport-rs` retains the original help/host/demo/doctor/file-transcription interface and accepts the same new automation commands. macOS App control uses a local Unix socket connected to the running App's existing Controller, source Store and Keychain transactions. It does not simulate window clicks, start the App implicitly, or run a second transcription daemon.

## Install and find the CLI

Build the locked workspace with `cargo build --workspace --release --locked`. The public executable is in Cargo's release target directory. The signed App package includes `Contents/MacOS/voiceport` alongside `Contents/MacOS/voiceport-app`, and the product Skill under `Contents/Resources/skills/voiceport/`. For an installed bundle use its exact path:

```sh
"$HOME/Applications/VoicePort.app/Contents/MacOS/voiceport" --version
"$HOME/Applications/VoicePort.app/Contents/MacOS/voiceport" --help
"$HOME/Applications/VoicePort.app/Contents/MacOS/voiceport" skills get cli
```

These examples use the README's default installation at `~/Applications/VoicePort.app`. If the user selected another bundle location, substitute its actual path; packaging itself writes only the requested output path. Nothing writes `/usr/local/bin` or changes shell startup files. A user can add the chosen bundle's `Contents/MacOS` to their own PATH, or continue using the full executable path. App launch is explicit: open the intended bundle after checking its path/version. There is no implicit launch and no `app launch` subcommand.

## Commands and automation

The single versioned detailed command reference is [skills/voiceport/references/cli.md](../skills/voiceport/references/cli.md). It is compiled into both CLI entry points, together with [the core Skill](../skills/voiceport/SKILL.md) and [workflows](../skills/voiceport/references/workflows.md). `voiceport skills list` and `voiceport skills get [GUIDE]` work without an App or network and return the matching installed version; with `--json` the content is in `data.text`. Guides include `core`, `cli`, `workflows`, `trace`, `plugins`, `plugin-examples`, `plugin-protocol`, and `plugin-template`. `voiceport skills get trace` includes the installed [Trace ID guide](../skills/voiceport/references/operation-trace.md) and source-checkout test commands. The last four expose the [plugin onboarding Skill](../skills/voiceport-plugins/SKILL.md), [three examples](../skills/voiceport-plugins/references/examples.md), the existing manifest/protocol document, and the example Python bridge source. Reading the template does not execute it.

Use `app capabilities` alongside `--version` to confirm which groups the running App supports. `--version` identifies the CLI binary and `app status` identifies the running App. Use `app update status` for its update snapshot and `app update check` to explicitly request a release lookup. Save `data.trace.operation` and `data.trace.trace_id` before another update action and run `voiceport --json app update trace TRACE_ID` for that instance, even after exit. See the [offline trace guide](../skills/voiceport/references/operation-trace.md). Download and install through the [supported update commands and confirmation flow](MACOS_UPDATES.md#在命令行查询更新) or the workbench’s Software Updates page. The quick panel and the context menu’s update status item both open that page. The CLI reference documents the [App and native panels](../skills/voiceport/references/cli.md#app-commands-macos), [sources and plugins](../skills/voiceport/references/cli.md#sources-and-plugins), [dictation](../skills/voiceport/references/cli.md#dictation-and-test-operations), [preferences](../skills/voiceport/references/cli.md#preferences), [microphones](../skills/voiceport/references/cli.md#microphone), [models](../skills/voiceport/references/cli.md#local-models), [dictionary and scenes](../skills/voiceport/references/cli.md#dictionary-and-scenes), [recent dictation](../skills/voiceport/references/cli.md#recent-dictation), and [file transcription](../skills/voiceport/references/cli.md#single-file-transcription).

Use `app-rules match BUNDLE_ID` to preview the saved selection for a supplied identifier. `app-rules enable on` validates local-source bindings before saving. See [application output rules](../skills/voiceport/references/cli.md#application-output-rules) for configuration commands and response fields.

On Apps advertising `shortcut` in `app capabilities`, use `shortcut get`, `shortcut validate BINDING`, and `shortcut set BINDING --confirm`. See [supported keys and registration behavior](USAGE.md#自定义快捷键).

Use `history overview` for local aggregate counts and timing estimates when `app capabilities` reports `history_overview: true`. See the [history response fields](../skills/voiceport/references/cli.md) and [counting rules](DICTATION_WORKFLOWS.md#听写回顾).

`app open files`, `app open file`, and `file open` all open the workbench’s file-transcription page. `app open history`, `app open updates`, and `app open diagnostics` open Recent Dictation, Software Updates, and the local Diagnostics trace list on supporting Apps, as reported by `data.app_open_workbench`. These commands bring the workbench forward. Use `history list` or `app update status` for read-only automation. `history list --application BUNDLE_ID` filters by the retained, case-sensitive ID when `data.history_filters` includes `application`. When `data.history_pagination.offset` is true, `history list --limit 5 --offset 5` reads the second page of metadata. `data.total` counts all matches. Use `history show ID` for one complete transcript.

Source IDs identify configured instances. Multiple instances can use the same plugin. The App persists selection using its normal preferences. A disabled or removed selected ID remains unavailable until the user chooses another one.

For automation use `voiceport --json [--socket ABSOLUTE_PATH] COMMAND`. The versioned response is `{schema_version:1,status:"ok"|"error",data:...,error:null|{code,message}}`; stdout contains one result object and diagnostics use stderr. Status includes state/busy/source/language/version/bundle/PID/permissions and no transcript, credentials or target content. The exit codes are 0 success, 1 operational failure, 2 invalid arguments/request/config, 3 App missing, 4 busy, 5 explicit confirmation missing, 6 ID missing, 7 unsupported platform/operation, and 130 cancelled. Exit 0 can indicate submission or receipt retrieval. Inspect the corresponding business state for completion and success. Use `error.code` for command errors and `data.error.code` for errors inside a file job status.

`plugins import MANIFEST` shows the local program/argv/origin and returns confirmation_required without persistence until `--accept-program` is explicitly supplied. Import never executes code. `sources test ID` likewise requires `--accept-upload`; the accepted action sends built-in one-second silence and returns an operation ID, without microphone/target/automatic delivery. Empty text is a valid result, not recognition-quality proof. Only explicit `dictation start --source ID` records; it pins source/language and fixes automatic delivery to false without modifying the GUI's preferences or current target. Stop/cancel/result require the current CLI operation ID and cannot control an unrelated GUI generation. Busy operations reject mutations and graceful quit. Cancellation remains observable as stopping until the worker releases its resources. Local adapter cleanup has one bounded initial confirmation phase. If termination cannot be confirmed, the App retains the recording and blocks new operations and graceful quit. A further explicit `dictation cancel ID` requests one background observation without another signal or a renewed termination budget; status/result polling does not request recovery. Do not automate repeated cancellation or force an exit to clear this state. Once cleanup is confirmed, an original cancellation releases the recording; an original transcription error retains it for a later explicit retry.

`dictation retry OPERATION` explicitly re-transcribes that retained failed CLI recording using the same pinned source/language and `delivery:"none"`. It requires the original matching ID and Controller generation, failed state with current `retry_available:true`, and no busy work or pending cleanup. GUI recordings, superseded generations and legacy synthetic `sources test` operations are ineligible. Acceptance returns a new operation ID; use it for result/cancel, as the old ID then returns `not_found`. Terminal dictation errors include data `{operation,state:"failed",retry_available:bool,delivery:"none"}`. Retry availability reflects current ownership/retention, so later GUI work can invalidate a previous report. Retrying may upload audio again: only explicit user consent authorizes it, and a lost reply must never trigger automatic resubmission.

`--language CODE|auto` accepts the same stable speech-language codes as the model window, including `zh`, `en`, `ja`, `ko`, `yue`, `fr`, `de`, `ar` and `hi`. Models and services may support a subset. An unsupported local-model language is rejected before recording; HTTP forwards an explicit code and omits it for `auto`. Source and language remain pinned for the entire recording/retry.

CLI recording uses existing microphone/Speech grants only and never invokes OS authorization requests. Microphone permission must already be granted; missing optional Speech permission only disables device-side preview. Inspect `status` for permissions without changing them. During microphone opening, `state` remains `permissions` and `opening_microphone` is true. Stopping at that stage cancels the operation and immediately releases the shared audio slot, so a new dictation or microphone query can start while the abandoned native call is still blocked; its late return is ignored. `audio_input_busy` tells you the App's native audio slot is occupied, including when a cancelled recording or a timed-out recovery, stop, admission or input check is still waiting for macOS to release input. Microphone starts and device-list queries can return `busy` during that interval. See [opening and stopping the microphone](MICROPHONE.md#打开和停止麦克风).

Secret values are accepted only through dedicated stdin options (`sources secret ID FIELD --stdin`, or `--secret-stdin FIELD` during add/update); stdin must be a pipe/file, with nonempty bounded input. Values never appear in argv, response, exported Store or diagnostics. The App stores independent Keychain references using the same validated transaction as GUI editing. Normal metadata commands do not read secrets; credential values are pinned only for an explicit operation. Runtime errors omit raw service bodies and adapter stderr.

The original portable `host`, `demo`, `doctor`, and `transcribe AUDIO` contracts still use their original arguments, including the host's own JSONL protocol, auth-path precedence and Ctrl-C cancellation. Keep `transcribe AUDIO` for the portable ChatGPT operation. The `file` command group uses the macOS App and supports its eligible local and configured sources. For existing files and an explicitly selected, already installed model, use `voiceport transcribe-local AUDIO [AUDIO ...] --model ID [--language CODE|auto]`. One path retains the single-file output; for a batch use `--json` and inspect `data.results` even if some files failed. It runs in the CLI process on Apple Silicon macOS, with no App, socket, recording, network, download, or upload. See the [standalone command and errors](../skills/voiceport/references/cli.md#standalone-local-file-transcription). Windows supports the portable commands and offline Skill/help; it does not support App commands or `transcribe-local`.

For subtitle export, pass `--format srt` to standalone `transcribe-local --output-dir` or to the App’s `file export --output`. See [supported models and timestamp requirements](LOCAL_MODELS.md#文件字幕srt).

## 同一实例的文件转写与听写

`file export` 找到任务并执行导出后，成功或失败的 JSON 回复都带有 `data.trace_id`。用 `trace` 查询同一任务的 `export` 事件，核对结果和失败原因。

先用 `status --expect-bundle ABSOLUTE_APP` 核对 `data.readiness.instance`、`data.socket` 和 `data.pid`，再读 `app capabilities`。后续调用使用同一 `--socket`，用 `status --expect-bundle ABSOLUTE_APP --expect-pid PID` 复查。`mismatch` 也可能退出 0。PID 变化后，旧操作 ID 不能继续使用。

- **文件转写**先用 `file sources` 和 `file plan` 核对来源、语言和去向。确认后运行 `file start ID --confirm`。用原提案 ID 或返回的任务 ID 读取 `file status`，其中 `working` 和 `cancelling` 表示处理阶段。`ready` 后可按需取文字或导出新文件。取消后继续读取原状态。已受理的任务在 `file status` 中返回 `data.trace_id` 和 `data.trace_write_failed`。后者为 `true` 表示未绑定日记或至少一次写入失败，包含转写完成后的导出事件。即使 `state` 为 `ready`，Trace 也可能缺项。任务失败或取消时，`file status` 仍可退出 0，而 `file result` 返回对应错误。图形界面可用 `app open files` 打开工作台，选择文件并确认去向。
- **听写**先用 `sources destination ID` 核对来源及去向。录音和去向获得授权后才调用 `dictation start`。在 `status.data.operation` 与本次 ID 一致时，可读取打开麦克风、录音、转写或停止清理阶段。`dictation stop` 结束录音并提交转写，`dictation cancel` 请求取消。最终文字由 `dictation result` 显式读取。结果超出单帧时，匹配版本的 CLI 和 App 会分块读取同一操作的完整结果，校验通过后一次输出。操作被替换或分块校验失败时返回错误。旧版本组合仍可能返回 `frame_too_large`。图形界面可用 `app open result` 打开听写页查看其本轮结果。
  GUI 结果由 `dictation gui-result` 和 `gui-jobs dictation-result` 读取，两个入口均不分块。本轮不留历史时，终稿和原文均返回 `not_found`，请在面板手动取回。其他会话整理失败时默认在 stderr 提示，stdout 输出原文，JSON 的 `data.text_processing_error` 记录失败原因。所选文字超过 32000 字节时返回 `output_too_large`，请用 `app open result` 查看面板。此时若整理失败，错误消息仍提示失败，JSON 保留 `data.text_processing_error` 和 `data.next`。GUI 重试需按原会话的文字去向单独授权，`--accept-text-upload` 同意发送去掉已配置末尾结束词后的全部非空正文。

使用 `voiceport skills get workflows` 获取随对应二进制分发的完整示例。仓库中的指南覆盖 [同实例检查](../skills/voiceport/references/workflows.md#connect-to-the-intended-app)、[文件操作](../skills/voiceport/references/workflows.md#transcribe-a-selected-file)、[听写](../skills/voiceport/references/workflows.md#explicit-recording)和[失败处理](../skills/voiceport/references/workflows.md#failure-handling)。

普通 CLI 听写完成后，`dictation result` 的 `data.capture_attempt` 给出本轮采集 Trace ID。用 `dictation trace` 查询同一轮录音。匹配版本的 App 和 CLI 在分块读回长文本时也保留该 ID。没有本轮采集的结果省略此字段。

## Interrupted recordings

After confirmed input loss, a failed CLI result can report `fragment_available:true` for the current operation. `dictation fragment OPERATION` reads the pinned source, language, destination and one-attempt `confirmation` token. It does not read transcript text or send audio. HTTP destinations show a redacted origin. Loopback HTTP and external programs may relay audio.

After the user confirms this specific audio destination and requests transcription, run `dictation transcribe-fragment OPERATION --confirm TOKEN`, adding `--accept-upload` when the preview reports `requires_accept_upload:true`. Acceptance returns a new ID in `data.operation`. Use `dictation result NEW_OPERATION` to read the result when authorized or `dictation cancel NEW_OPERATION` to request cancellation of the transcription. The result reports `incomplete:true` and `delivery:"none"`. Before submission, `dictation cancel OPERATION` can discard the retained offer. Stop alone cannot submit a fragment. A new dictation invalidates the old offer. If a submission reply is lost, inspect status on the same App instance before taking further action.

`dictation retry` 和 `dictation transcribe-fragment` 成功受理后，若有对应 Trace，回执中的 `data.trace_id` 沿用原录音的 ID，`data.generation` 标识这次转写的新代次。用 `dictation trace` 查询该 ID，按新代次定位 `retry_requested` 及后续事件。

`voiceport dictation transcribe-fragment --help` 可离线查看命令指南。

## 来源连通性与耗时测试

`voiceport sources --help`、`voiceport dictation start --help`、`voiceport dictation retry --help` 或 `voiceport help sources` 可离线查看对应指南，JSON 模式仍通过 `data.text` 返回。

新增 `sources probe` 复用 GUI 的独立测试引擎，覆盖 ChatGPT、本地模型和自定义来源，保留当前听写文字、录音及设置。先查看测试目标，再按明确授权提交一次：

```sh
voiceport --json sources probe chatgpt
voiceport --json sources probe chatgpt --language zh --accept-upload
voiceport --json sources probe-result OPERATION
voiceport --json sources probe-cancel OPERATION
```

`OPERATION` 使用实际返回的 ID；隔离实例的每条命令均携带同一个 `--socket`。`sources probe --all --language en --accept-upload` 串行测试全部目录项，需已授权所有目的地；不可用项只记失败，不执行。报告返回逐来源固定状态码、样例执行耗时和完成时间，不返回样例识别文字或原始错误正文。退出 0 表示报告已读取，完成且全部通过须检查 `state:"completed"` 与 `all_passed:true`。静音测试不代表识别准确率。

用报告的 `data.trace_id` 查询 Trace，按 `data.results[].probe_index` 对照本批各来源的阶段和原因。[批量来源测试定位](OPERATION_TRACE.md#批量来源测试定位)

取消和清理未确认时仍保持 busy，不能启动新任务或正常退出；只读轮询不触发新的清理观察。再次显式取消只检查一次，不能自动反复调用。独立操作 ID 不接管 GUI 测试；旧 `sources test` 与 `dictation result/cancel` 的插件样例协议继续兼容。新操作需要同样包含这些命令的 App，旧 App 会返回 `invalid_request`，应显式启动匹配版本后再使用。

`sources probe` 和 `sources probe-result` 的 `data.trace_write_failed` 为 `true` 时，当前批次的 Trace 未绑定日记或至少一次写入失败。此时按 `data.trace_id` 查询可能缺少事件或返回 `not_found`。来源测试结果仍看 `all_passed` 和各行状态。

仓库开发者比较两个版本的合成听写时，使用 `python3 -I scripts/performance_compare.py --help` 和[性能基线操作指南](PERFORMANCE_BASELINE.md#生成-pr-对照-markdown)。这是本地开发入口，不是安装版 `voiceport` 的录音或来源探测命令。

## GUI 听写失败或没有文字

排查录音故障时，先看 `data.audio_capture.fault`、`data.audio_capture.lane_held` 和 `data.audio_input_busy`。`data.audio_capture.attempt` 可用于查询同一轮录音证据。详见[本机录音诊断](MICROPHONE.md#录音故障与本机诊断)。

使用同一个 `--socket` 执行 `voiceport --json status`，将 `data.input.gui_diagnostics` 的 `session`、`generation` 与 `data.input.gui_receipt` 及正在排查的 GUI 尝试对齐。`capture.signal` 可用于区分未采到帧、静音、低电平以及已采到信号。需要打开下一步页面时，使用 `app open microphone` 查看输入设备和测试控件，或用 `app open settings` 查看来源与识别语言。页面内的操作仍由使用者触发。[信号档位和结果页规则](INPUT_DELIVERY.md#听写结果的投递详情)

## 听写 Trace ID

在工作台展开「投递详情」，或从 `status.data.input.trace.trace_id` 取得最近一次 GUI Trace ID。对 CLI 发起的听写，保存 `dictation start` 成功回执的 `data.capture_attempt` 作为采集 Trace ID，旧版可在本轮录音中查 `status.data.audio_capture.attempt`。执行 `voiceport --json --socket ABSOLUTE_SOCKET dictation trace TRACE_ID` 导出本机保留的结构化事件，App 可以处于退出状态。`not_found` 表示这个实例的留存范围内无匹配记录。`dictation result` 仍用于显式取回 CLI 听写正文。按同一 `generation` 找最后一条已结算的 `delivery`，从 `route` 看选路依据，从 `progress` 看分段投递的 UTF-16 单元数。缺项保留未知，终端提交后仍须核对接收效果。[留存、阶段解释和复现流程](OPERATION_TRACE.md)

文件转写、来源测试、麦克风电平测试、手工选择复制和 Windows 听写/托盘写入同一诊断目录的 `operations.jsonl`；`file status` 的 `data.trace_id`、`sources probe-result` 的 `data.trace_id`、`microphone status` 的 `data.test.trace_id` / `observed_trace_id` 给出对应 ID。不区分类型时执行 `voiceport --json trace TRACE_ID`：macOS 依次查找操作、听写和更新日记，返回 `data.kind`、`data.start_retained`（听写保留 `trigger_retained`）与 `data.events`；Windows 桌面读取默认实例操作日记。只保留固定枚举、计数和关联 ID，不记录正文、剪贴板、文件名或设备信息。

CLI 听写失败时，若本轮已有 Trace，`dictation result` 的 `data.trace_id` 可直接用于 `dictation trace`。采集失败时，它与 `data.capture_failure.attempt` 指向同一次采集。

## 已识别但未输入

先用同一 `--socket` 读取 `status`，核对 `bundle_path`、PID 和 `permissions`，然后查看 `input.gui_receipt` 的 `session`、`generation`、转写和投递状态。`input.automatic` 与 `input.start` 仍用于检查设置和启动路径。旧版 App 可能缺少 `gui_receipt`，旧 `input.method` 和 `input.failure_stage` 可能沿用此前一轮的值。需要展示设置时用 `app show --settings`。CLI 听写始终为 `delivery:"none"`。

`voiceport --json --socket ABSOLUTE_SOCKET status --expect-bundle ABSOLUTE_APP [--expect-pid PID]` 从一次状态查询计算 `data.readiness`。它核对预期 App 实例，给出麦克风、可选语音预览、辅助功能、快捷键状态及可执行的检查项。路径必须为绝对路径，PID 可选。它沿用原 `status` 的退出码和同用户 IPC；旧 App 缺失的字段报告 `unknown`。诊断只读取现有权限与状态。 [CLI 指南](../skills/voiceport/references/cli.md#app-commands-macos)

GUI 的来源 App 负责识别，目标 App 接收文字。QQ 或微信目标输入失败时，先按[投递排查流程](../skills/voiceport/references/workflows.md#recognized-text-not-delivered)检查原目标；不要自动探测来源、重传音频、重试识别或重新录音。微信当前与旧版路径、选路字段和接收证据的区别，见[投递状态契约](INPUT_DELIVERY.md#cli-状态字段与投递回执)。

使用显式 `dictation copy-last` 将最近合格 GUI 结果复制到剪贴板。`dictation paste-last --target-pid PID --target-bundle ID` 要求指定正在前台的目标应用，保持所需控件和选区。动作回执见 `status.data.input.repaste`。遇到 `possible_duplicate` 或投递结果不明时，检查目标后再决定是否手动粘贴。[CLI 参数和回执](../skills/voiceport/references/cli.md#dictation-and-test-operations)

## QQ 安装诊断

`voiceport --json qq doctor` 自动检查 `/Applications/QQ.app` 和 `~/Applications/QQ.app`；多份安装时使用 `qq doctor --qq /绝对路径/QQ.app` 指定。诊断器随 CLI 编译分发，无需源码目录、运行中的 VoicePort 或桥接 socket，依赖可用的 `/usr/bin/python3`。它只读安装元数据并用系统 codesign 验证官方签名、腾讯团队、沙盒及入口资源封存，不启动或修改 QQ，不登录、不读聊天/账户/Keychain、不上传音频。完整命令与错误码见 [CLI 指南](../skills/voiceport/references/cli.md#qq-installation-diagnostics-macos)。

`status:"ok"`/退出 0 表示诊断报告已产生；安装问题在 `data.blockers` 中。`connection_status:"not_tested"`、`transcription_verified:false`、`automatic_setup_supported:false` 明确说明尚未测试真实连接。普通 QQ 不会自动提供 VoicePort 桥接，安装检查通过也不能作为转写联通证明。缺运行环境、失败或超时均返回固定可读错误，原始子进程输出不进入错误信息；其他平台返回 `unsupported`。

Discover GUI-owned work with `gui-jobs list`. Use the returned instance ID, operation ID and generation for individual reads or supported retries. For a settled local batch, `gui-jobs batch-retry INSTANCE BATCH REVISION --confirm` queues the failed rows shown as eligible in that revision, using their original files and source. Any change to the eligible rows invalidates the old revision. Review the fresh snapshot before confirming again. Read the new revision and row states with `gui-jobs list`. See [GUI job commands](../skills/voiceport/references/cli.md#gui-jobs).

Use `first-run trial start` or `first-run practice start` to open a tracked native check. The user operates the trial button or focused Space control. Read the outcome with `first-run trial result OPERATION` or `first-run practice result OPERATION`. `first-run check-input` verifies the isolated App text view. See [first-run checks](../skills/voiceport/references/cli.md#first-run-checks).

## IPC boundaries

The shared `crates/voiceport-control/` crate holds protocol and transport only. Schema 1 uses a four-byte big-endian length and JSON, with a 262144-byte limit, one request per connection, five-second total transport deadline, at most four active connections and a four-request queue. Reads/writes recompute remaining deadline, so slow partial frames cannot extend it indefinitely. The listener runs separately from AppKit and never joins on the UI thread. Excess connections receive busy when possible; invalid version/frame/JSON never reaches Controller dispatch. Request deadlines are checked before main-thread dispatch and before starting a prepared recording/sample.

The default macOS path is `/private/tmp/voiceport-control-UID/control.sock`. Override with `VOICEPORT_CONTROL_SOCKET` on the App and explicit `--socket` on the CLI. Empty/relative/overlong paths, linked ancestors, unsafe ownership/modes and non-socket objects fail rather than falling back. The immediate directory must be owned by the effective user with mode 0700, the socket mode 0600. Both ends verify peer UID. Startup serializes publication and recovery. It reclaims a socket from a crashed instance only when the public path still matches VoicePort’s private ownership link and a nonblocking connect returns connection refused. A live listener, a changed path or a socket of unknown origin is preserved. Graceful shutdown removes only its own matching paths. For an older socket without ownership evidence, use a fresh explicit path for a test instance or have the owner verify that the original process has exited and move that socket aside. No TCP management endpoint exists. This is a same-user boundary, not a sandbox against hostile same-UID code.

The App timer drains bounded requests on its main thread, and all Controller transitions stay there. Store I/O and credential pinning run on a bounded background path serialized with GUI edits, permissions and sessions. GUI/CLI use the same Store validation and save/credential transaction. A socket timeout or lost reply is ambiguous for a mutation already dispatched; no write/upload is automatically retried. Inspect state before a new user-requested action. Configuration persistence errors after atomic rename may likewise have committed. Full lifecycle and real device/service behavior require their own evidence.

## Test instances

For packaged **VoicePort Test**, use its `Contents/MacOS/voiceport-test`. It selects the dedicated test socket and rejects other `--socket` values. `--json --version` includes `data.build_profile:"test"`, and `app update status` reports `state:"disabled"`. See the [test ZIP commands and data locations](PACKAGING.md#isolated-macos-test-zip).

For a manually isolated development App, keep normal HOME and use an independent bundle ID and ad-hoc signature, synthetic CODEX_HOME, a unique 0700 socket parent and explicit `VOICEPORT_SOURCES_PATH` on the test App child. Recent dictations are stored beside the specified source configuration, so use a private directory dedicated to the test profile. Always pass its `--socket` to the CLI and compare status bundle_path/PID before mutations. These overrides do not isolate system Keychain or TCC automatically. Never use production audio, keys, App paths or targets in automated validation. Source tests use synthetic silence and controlled services; recording tests use inert controller/recorder fixtures and never request permissions. See the [workflow guide](../skills/voiceport/references/workflows.md) and [custom-source isolation notes](CUSTOM_SOURCES.md).

## Skill layout and installation

Product Skills live at repository root: `skills/voiceport/SKILL.md` covers App control with CLI/workflow references; `skills/voiceport-plugins/SKILL.md` covers connecting a new service, with examples, a JSON HTTP adapter template, and a generator that creates a new reviewable adapter/manifest directory without executing or importing it. Both complete directories are bundled under `Contents/Resources/skills/`. The CLI source remains in `crates/voiceport-cli/`; protocol code lives in its small shared crate. The Skill is not a repository-development instruction in `.claude/skills`, and packaging does not modify the user's global Agent configuration.

The structure follows two inspected fixed-version examples: [agent-browser](https://github.com/vercel-labs/agent-browser/tree/4b0e9f01fa8d214d39bbfe5391257640634fb9a0/skills/agent-browser) keeps a short discovery entry and returns installed-version guidance through its CLI; [Google Workspace CLI](https://github.com/googleworkspace/cli/tree/cd3697e07eb520056dcf142d0c7439bbb9ba32e9/skills) separates root skills from Rust crates and uses capability references. VoicePort embeds its repository Skill files directly, avoiding a second drifting command manual or a Node runtime.

To install manually, copy the complete `skills/voiceport` or `skills/voiceport-plugins` directory from the chosen checkout or App resources into the supported Agent's skill directory, retaining its directory name (for example `~/.claude/skills/voiceport-plugins` or `~/.codex/skills/voiceport-plugins`), after inspecting the destination and deciding whether to replace an existing installation. Alternatively, a standard skills installer supporting repository selection can select only the `voiceport` skill from this repository; use that installer's actual help for its syntax. See the [manual installation example](../skills/voiceport/references/workflows.md#install-the-matching-skill). Installing a Skill grants no recording, upload or delivery authorization. Agents should start with status, configuration inspection and explicit synthetic testing, not GUI clicks.

The product inventory includes `skills/` files and directory modes, including untracked Skill inputs. Bundle checks require the exact source Skill tree, the current signed CLI and App executable, locked license manifest and signatures. No new external dependency is introduced; the shared protocol uses already-locked serde/serde_json/libc. License metadata must still be regenerated when Cargo build inputs change.
