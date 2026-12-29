# 听写 Trace ID

macOS 的普通听写在 Controller 接受快捷键、快捷面板或工作台请求时分配一个随机 Trace ID。进入 Controller 并形成拒绝回执的请求也可查询。再次开始听写会换 ID。对同一录音显式重试或转写已保留片段时沿用 ID，用新的 `generation` 区分转写尝试。拒绝进入 Controller 的请求没有可关联的代次。

文件转写、转写来源测试、麦克风电平测试、手工选择正文复制和 Windows 桌面听写/托盘使用各自独立的随机 Trace ID，写入同一实例诊断目录下的 `operations.jsonl`。`file status` 的 `data.trace_id`、`sources probe-result` 的 `data.trace_id`、`microphone status` 的 `data.test.trace_id` / `observed_trace_id` 给出对应 ID；Windows 适配器通过 `Actions::trace_id()` 提供最近一次听写 Trace ID。记录仍只包含固定操作、阶段、结果、原因、路由、计数和关联 ID。

## 批量来源测试定位

从 `voiceport --json sources probe-result OPERATION` 取 `data.trace_id` 和失败行的 `data.results[].probe_index`。用同一实例执行 `voiceport --json trace TRACE_ID`，在 `data.events` 按该序号找 `probe` 的 `outcome` 和 `reason`，再看对应的 `probing`、`cancelling`、`cleanup_pending` 阶段。序号按本次请求顺序从 1 开始，单项测试为 1。每批重新编号，旧日志缺字段时关联未知。

例如三项合成测试中，第二项缺少配置，第一项探测失败，第三项工作线程异常。日记按写入顺序记录 `2, 1, 1, 3, 3`，其中第 2 项先记 `source_missing`，第 1 和 3 项各有一条 `probing` 和一条结果，原因分别为 `probe_failed` 和 `thread_panicked`。取消时，排队项也可能先于正在执行的项结算。只用本批报告对照序号，避免按当前目录或事件顺序推断来源。日记只记录序号，不写入来源 ID 或名称。

## 查看和导出

在工作台的「听写结果」展开「投递详情」，选中 `Trace ID` 后按 `⌘C`。若新一轮失败而界面仍显示上一轮正文，查看与要排查的那一轮对应的详情。这里还显示已有的原位确认、失败阶段和操作提示。

也可以从 `voiceport --json status` 的 `data.input.trace.trace_id` 读取最近一次 GUI 尝试的 ID。`generation` 对应 `data.input.gui_receipt.generation`。该 Trace 有过事件写入失败或未绑定到日志时，`write_failed` 为 `true`。安装版可用 `voiceport skills get trace` 离线查阅字段含义和定向复验命令。[随包排查指南](../skills/voiceport/references/operation-trace.md)

工作台侧栏「系统 → 诊断记录」列出本机留存的最近 Trace：时间、Trace ID、操作类型/阶段、结果或失败原因、目标/路由。可切换「全部记录 / 仅错误」，选中后复制 Trace ID 或打开日志位置；超过 200 条时仅显示最近 200 条并提示完整记录在日志目录。支持该入口的版本也可用 `voiceport app open diagnostics` 直达。页面只读取与离线 CLI 相同的固定字段，不显示正文、剪贴板或输入框内容。

文件转写失败后，因没有转写结果而导出失败时，诊断记录保留先前失败的阶段和原因。若只留存了导出事件，摘要显示导出失败。用同一 Trace ID 查询 `data.events` 可查看留存的 `export` 事件及其 `invalid_state` 原因。

```bash
voiceport --json dictation trace TRACE_ID
voiceport --json --socket /absolute/path/control.sock dictation trace TRACE_ID
voiceport --json trace TRACE_ID
```

不区分操作类型时使用 `voiceport --json trace TRACE_ID`。macOS 依次查找操作、听写和更新日记，返回 `data.kind`（`operations`、`dictation` 或 `update`）、`data.start_retained`（听写同时保留原 `trigger_retained`）与 `data.events`。Windows 桌面查询默认实例的 `operations.jsonl`。`dictation trace` 和 `app update trace` 保持各自原有字段。

文件转写失败时，用 `file status` 返回的 `data.trace_id` 查询同一次操作，结合 `finished` 事件的 `stage` 和 `reason` 定位失败。`preparing` 表示打开文件或准备快照（含文件头检查），`checking_input` 表示校验或转换音频，`transcribing` 表示调用转写来源或检查返回结果。三处都可能报告 `invalid_audio`。旧记录或工作线程未报告阶段时，缺失的 `stage` 表示阶段未知。

用创建该 Trace 的实例 socket。`--json` 输出标准 CLI JSON 响应，按需重定向即可留存机器可读的副本。`data.events` 以本机日记写入顺序返回。`elapsed_ms` 是同一 Trace 内的单调时间，`triggered.unix_ms` 是收到触发时的 Unix 毫秒。不同线程写入的顺序可能与观察时间略有交错。`duration_ms` 只在现有计时能测到这一阶段时出现有效值。读回成功表示查询完成，听写与投递结果各看自己的事件。

`file start ID --confirm` 若在分配 Trace 后未能启动工作线程，失败回执和原提案的 `file status` 都会给出 `data.trace_id`。用该 ID 查询结束原因 `thread_start_failed`。在分配前被拒绝的提案没有本次 Trace ID。

App 退出后可以继续查询。`not_found`（退出 6）表示这个实例的留存中找不到 ID。`busy`（退出 4）表示读回时日记正被写入，稍后可重查。权限或文件异常返回 `trace_unavailable`。`trigger_retained: false` 表示当前记录未包含 `triggered`，例如 GUI 起点已轮转，或本轮通过独立 CLI 采集 ID 查询。中断、写入失败和轮转均可能造成缺项。

来源测试结束后，诊断记录的「目标 / 路由」只在单来源测试中显示对应路由。多来源批次的最后一项可能成功，即使整批失败。用同一 Trace ID 查询 `probe` 事件，逐项核对 `route`、`outcome` 和 `reason`。

## 用证据定位

诊断列表按 Trace ID 显示最新代次，旧结果的迟到复制仍可按原代次导出。同一代次的投递结算为部分写入、写入不明或停写未提交时，复制全文后仍可在「仅错误」看到原状态和守卫原因，阶段同时显示「已复制」。复制失败时显示「复制失败」，再次复制成功后显示「已复制」。两次复制都保留原投递或整理故障。正常投递后复制失败会进入「仅错误」，再次复制成功后显示复制完成。复制事件独立于目标写入，提交和确认次数以 `delivery` 为准。

在听写结果页成功复制失败预览后，查询该次 `manual_copy` 的 `copy` 事件。`source` 是原听写 Trace ID，用它查询转写失败的阶段和原因。手工选择正文的复制事件可能没有 `source`。

1. 保存这次 Trace ID 和选择的实例，用同一 ID 读回事件。按 `generation` 看各次尝试，优先找第一条带失败/超时观测的阶段。保留后续事件。采集失败可能先报告超时，随后才观察到同一轮录音槽释放；打开或启动准备超时会先记录故障，再立即记录同一轮释放，顺序始终是 `failure`（`lane_held=true`）在前、`released`（`lane_held=false`）在后，旧线程迟到返回不会漏记或改写。
2. `failure.startup` 或 `capture_progress` 汇总初次采集的候选类别、节点和引擎就绪、采样接入及首帧时间。`failure`、`released` 记录故障与释放。`opening`、`input_node`、`starting` 和 `first_frame` 区分打开、准备及首帧问题。`capture_sealed` 记录结束结果以及当时实际取得的摘要。普通取消可以只有 `outcome=cancelled`、`summary.signal=unknown`、回调/帧数与 `first_frame_ms` 为 `null`，即使实时电平已经出现。声音检查仍按麦克风页的指引操作。[录音诊断](MICROPHONE.md)
3. `transcription` 的 `completed` 与 `result_ready` 分别表示转写已产出最终文字和结果已在面板可用。转写 `failed` 或 `empty` 时，先核对同一代次的采集与既有来源/语言设置。`recovery_available` 记录保留录音或片段的事实，随后显式重试的 `retry_requested` 使用新代次。`cancel_requested` 记录请求，`transcription.state=cancelled` 表示转写已经取消。普通取消可能没有 `released`。打开或启动准备期间的取消/停止同样只有取消与 `capture_sealed(outcome=cancelled)` 等事件，不记录 `failure`/`released`，但会立即让出音频槽，迟到返回的旧调用不追加记录。在新操作开始前读取同一 socket 和 PID 的 `status`，用 ID、代次对齐取消，检查 `data.state=idle`、`data.pending=false` 和 `data.audio_input_busy=false`，确认当前录音槽已经空闲。App 退出后的导出仍可证明记录到的取消阶段，普通取消的资源释放需要上述实时证据。
4. 最后一条结算的 `delivery` 显示提交、确认、停写标志与观察到的守卫。`confirmed` 表示全部提交操作都已读回。`submitted` 只确认请求已提交。`partiallySent` 与 `uncertain` 需要在目标位置检查。若 `keyboard_final` 显示 2 次提交、1 次确认且 `check=readback`，说明第二次写入提交后未成功确认。`check=menu_focus_restore` 标明停在菜单回到原输入位置的检查，`menu_restore_expired` 表示回切超过时限。`focus_application_changed` 和 `focus_element_changed` 分别表示观测到了不同的应用或元素，`focus_read_cannot_complete` 表示焦点查询返回 AX 无法完成，`focus_unknown` 表示现有证据无法细分。守卫只说明实际观测，发起原因仍需独立证据。已有写入不明时请先检查原输入框；主动复制产生的 `copied` 可按同一个 ID 和代次读回。[投递回执与恢复](INPUT_DELIVERY.md)
5. 经授权后，用合成短句在隔离目标里走原快捷键或快捷面板流程。保留稳定对照与失败复现的两个 ID。修复后用同样的入口、条件和合成句再取新的 ID，比较首次异常阶段、边界、先后时序、提交/确认计数以及手动复制。需要验证用户原输入框接收时，由操作者查看目标。查询 Trace 本身无需读取目标、正文或剪贴板。

## 云端文字整理失败

在「仅错误」查找「文字整理」，或按 Trace ID 与 `generation` 查询 `event=text_processing_failed`。这条事件表示语音识别已完成，面板保留原文，自动输入已停止。`transcription.state=completed` 和 `result_ready` 仍可读回。复制原文后，列表保留失败原因并标明「已复制」，导出中另有 `copied`。本轮不留历史也有这些诊断记录。

- `reason=http` 附 `http_status`，例如 503。`timeout` 表示超时，`transport` 表示其他通信错误。`refused` 表示服务拒绝或内容过滤，`invalid_response` 表示响应无效、不完整、超限或含有密钥。
- `credentials` 表示密钥不可用或已变更，`input_limit` 表示正文为空或超限，`capture_unconfirmed` 表示未确认完整录音，`cancelled` 表示已取消，`local` 表示本机准备失败。

只记录固定原因和可用的 HTTP 状态码。整理成功、纯结束词、本机处理和手动换模型跳过整理均无此失败事件。旧日志缺少该事件时，无法从零写入回执推断整理结果。

## 转写失败的来源和阶段

在同一 Trace ID 下按 `generation` 查找 `event=transcription`、`state=failed`。普通听写和手动重试各自记录失败。CLI 独立听写沿用采集 Trace ID，失败时 `dictation result` 也给出 `data.trace_id` 和 `data.transcription_failure`。手动重试使用新操作 ID 和代次。系统 → 诊断记录显示最近一次转写失败的来源、阶段和原因，保留录音后仍可按「仅错误」筛选。重试后查看原失败请按 ID 导出事件。

普通 GUI 听写在 ChatGPT 建立连接超时后再次连接时，原代次增加 `event=connection_retry`，其中 `failure` 记录首次 `chatgpt/connect/timeout`，`duration_ms` 是首次等待和重试准备耗时。该事件表示已请求重试，结果以同代次后续 `transcription` 为准。若取消和停写已先结算，迟到的重试事件仍可导出，诊断列表保留停写错误，不再显示重试中。成功时仍只有一个最终结果，失败时保留最后一次失败原因。重启后可按原 ID 读回留存的事件。

文件转写遇到插件错误时，用 `file status` 的 `data.trace_id` 查询 `event=finished`。外层 `reason=transcription_error` 表示任务失败。插件提供分类时，`failure` 也使用下列字段。例如 `stage=connect`、`reason=connection` 表示连接失败，`stage=response`、`reason=http`、`http_status=503` 表示已收到 503 响应。缺少 `failure` 时无法从这条事件细分插件原因。

`reason=transcription_failed` 表示这次转写未完成。可选的 `failure` 只包含下列字段。旧记录或缺少细分证据的事件没有 `failure`，原因未知。`stop_requested.source` 仅表示停录动作。耗时、采集完成和未投递均不足以判断网络故障。

- `source` 为 `chatgpt`、`http_plugin`、`jsonl_plugin` 或 `on_device`。只记录来源类别。
- `stage` 为 `dispatch`（派发）、`preparation`（准备）、`authentication`（凭据检查）、`connect`（连接）、`request`（请求）、`response`（响应）、`recognition`（识别）、`plugin`（外部程序）或 `cleanup`（清理）。
- `reason=connection` 表示 HTTP 客户端报告连接失败，可能涉及网络、代理或 TLS。`timeout` 表示超时，`transport` 表示请求或读取过程中通信失败。外部插件等待超时只说明插件未及时完成。`http` 表示收到非预期 HTTP 状态，`authentication` 表示凭据问题或服务返回 401/403。收到这些 HTTP 状态时同时给出数值 `http_status`。
- `invalid_response` 表示响应格式或大小不符合协议。`local` 表示本机处理失败。`unknown` 表示无法细分，例如外部插件只报告转写失败。自定义插件错误码、原始响应、URL、密钥和正文均不进入这些字段。

来源测试用 `sources probe-result` 的 `data.trace_id` 查询批次，查看 `probe` 事件。插件提供结构化失败证据时，`reason` 为 `probe_failed`，`failure` 给出 `source`、`stage`、`reason` 和可用的 `http_status`。例如 `connect` 与 `connection` 表示连接失败，`response` 与 `http` 表示收到了 HTTP 错误响应。旧记录或未分类的失败可能缺少 `failure`。批次取消或超时以各自的结束原因判断。

## 区分开麦超时、停录和浮层隐藏

诊断记录汇总开麦故障时，若保留了 `failure`，后续的转写未启动、失败封存和释放仍保留具体阶段与原因。若只剩失败封存和释放，汇总显示封存失败，具体阶段未知。

- 同一代次的 `failure` 指向 `input_node/timeout`，`capture_sealed` 的首帧与帧数字段为空，且没有 `capture_started`，可定位到开麦准备超时，本轮未接纳首帧。随后的 `released` 记录共享录音槽何时让出。`failure.startup.node_ready_ms` 为空表示期限内未确认节点就绪。系统调用是否返回、为何超时仍待现场证据。
- `stop_requested.source` 记录控制器接受停止请求的入口：`shortcut_release`（按住模式，系统松键事件和按键状态补偿共用此值）、`shortcut_toggle`、`space`、`menu`、`ui_toggle`（普通窗口或菜单的共用切换动作）、`control`、`limit`、`capture_error` 或 `transcription_worker`。`unknown` 表示入口未细分，旧 schema 1 无 `source` 的记录也按 `unknown` 读回。`triggered.origin` 只说明开始入口。开麦时收到停止可能走取消，尚未发出的请求不会记录；有停止请求不代表用户原本就想在此刻停止。
- `dictation start` 成功回执的 `data.capture_attempt` 是本轮采集 ID，与同一实例本轮录音中的 `status.data.audio_capture.attempt` 一致。旧版启动回执缺少该字段时可在录音中查 `status`。启动成功仅表示已接受请求，尚未写入事件时查询可能返回 `not_found`。正常的 `dictation stop` 在该 ID 下记录 `stop_requested.source=control`，封存时用同一代次写入 `capture_sealed`；CLI 的操作 ID 用于 `stop` 和 `result`，不是 Trace ID。开麦准备中执行 `stop` 仍走取消，不记作正常停录。
- `overlay_hidden` 只在本轮已呈现的浮层被程序撤下时记录一次，随后若重新呈现，再隐藏时才产生新事件。`reason` 是 `disabled`、`no_stage`（状态投影不再提供浮层）、`focus_unavailable`、`focus_guard`（包括因原焦点失配而撤下状态投影）或 `no_placement`。旧版也可能把投影侧焦点保护记为 `no_stage`。`recording` 表示撤下时控制器是否仍在录音阶段，不能证明此刻已收到音频。结合后续停止和封存证据判读。系统遮盖、会话换轮和退出清理不在此事件的覆盖范围。此事件不改变采集、转写或诊断历史的状态。
- `clipboard_target_captured` 记录本轮通过兼容粘贴目标捕获时的绑定。`binding=field` 表示已绑定具体控件，兼容粘贴仍以提交次数为回执。`binding=window_only` 表示只绑定原窗口，此时 `missing_focus_ax_status` 保留无值、不支持属性或未实现的 AX 状态码。`wechat` 只记录应用是否命中内置微信规则。此事件不包含应用或窗口标识、读到的选区、正文或剪贴板，也不改变诊断历史的终态。停录时复核已绑定的兼容目标失败会在 `delivery` 中记录 `check=pre_write` 及实际守卫。

## 分段写入停在哪里

先用同一 ID 和 `generation` 找 `settled=true` 的最后一条 `delivery`。原有的 `method` 是选中的方式，`receipt` 记录状态、停写标志、提交和读回确认的**操作次数**。`check` 指向检查步骤，`guard` 记录实际观察到的停止原因。`duration_ms` 沿用最终投递阶段计时，可能为空。缺少结算事件时只能描述最后一次可见进度。工作台仍按操作显示回执，重试只沿用原尝试的投递证据。

同一事件新增可选的 `route` 和 `progress`。旧 schema 1 日志可直接读回。缺项或 `null` 表示未观测，不按零补齐。以下为同一百字合成输入的对照，每字占一个 UTF-16 单元。

| 合成条件 | 原有方式、次数（提交 / 确认）与结论 | 新增分类与依据 | 新增预期 / 提交 / 确认单元 | 快照比较 |
| --- | --- | --- | --- | --- |
| 网页输入框持续返回旧快照 | `keyboard_final` 1 / 0，`uncertain`，`check=readback`，`guard=readback` | `web_editor` / `web_ancestor` | 100 / 20 / 0 | `unchanged` |
| 仅英文标签命中兼容终端 | `terminal` 5 / 0，`submitted` | `terminal` / `terminal_label` | 100 / 100 / `null` | `null` |
| 英文或简繁中文标签、网页文本框和 xterm 类名均匹配 | `terminal` 1 / 0，`submitted` | `terminal` / `terminal_label_web_field_class` | 100 / 100 / `null` | `null` |
| 同名空框不支持类查询，始终无回显 | `terminal` 5 / 0，`submitted` | `ambiguous_web_field` / `unmarked_empty_final_only` | 100 / 100 / `null` | `null` |
| 同名空框提交两段后只回显第一段 | `terminal` 2 / 0，`partiallySent`，`check=pre_write`，`guard=ownership` | `ambiguous_web_field` / `unmarked_empty_final_only` | 100 / 40 / `null` | `shorter_prefix`，`observed_prefix_utf16=20` |
| 同名网页框不支持类查询，已有草稿 | `keyboard_final` 5 / 5，`confirmed` | `web_editor` / `unmarked_nonempty` | 100 / 100 / 100 | `matched` |
| 网页输入框逐段读回 | `keyboard_final` 5 / 5，`confirmed` | `web_editor` / `web_ancestor` | 100 / 100 / 100 | `matched` |
| 应用编辑区分块读回 | `keyboard_final` 5 / 5，`confirmed` | `app_editor` / `app_rule` | 100 / 100 / 100 | `matched` |

首行用普通网页框固定截断时的键盘路径。合成接收器在首段后分别保留 20 或 0 个单元，返回的旧快照和整条诊断相同。Trace 可以证明后续 80 个单元未提交，无法推算目标实际收到多少。同名空框落后回显的例子中，第三段写前检查停止追加。此时只能证明已提交 40、快照显示前 20，后续 60 未提交。检查原目标后再决定是否补写。复验使用 `cargo test --offline --locked -p voiceport-macos --test stop_failure -- --case orca-input-routes`，覆盖真实选路和投递代码，焦点、AX 和接收器均为替身，不代表桌面实测。

- `route.target` 是捕获时的分类。`route.basis` 是实际命中的分支。`app_rule` 表示应用兼容规则，`web_ancestor` 表示网页控件检查。`method=terminal` 包含受保护的 Orca 草稿请求、兼容终端事件和只投递最终稿的同名空框。Orca 的 `accepted` 只计一次 `submitted`，确认数为零。`unknown` 或丢失写入回执记为 `uncertain`，最终文字仍在面板。后者的真实用途未知，预览和停录时都不向它追加本地草稿。[当前选路条件](INPUT_DELIVERY.md#输入路径)
- `progress.expected_utf16` 是最终载荷的 UTF-16 单元数。受保护的 Orca 草稿请求按原终稿计数，Quartz 按规整后的文字计数。`submitted_utf16` 累加成功提交段的长度，终端已提交的稳定预览只计一次。没有可用最终稿时总量未知。`confirmed_utf16` 只累计整段文字及选区都读回匹配的长度。终端没有内容确认，始终为 `null`。计数不含原字段或被替换的选区，`🙂` 占两个单元，`e` 加组合重音占两个，CRLF 规整为空格后占一个。普通 AX 替换、兼容粘贴和未进入分段会话的路径不提供该进度。边界报错可能已有副作用，即使提交计数为零也应检查原目标。
- `progress.comparison` 只描述当前步骤取得的快照。`matched` 表示匹配预期，`unchanged` 表示仍与写前相同。`text_matched_selection_differs` 表示文字匹配预期而选区不符。`selection_changed`、`text_changed`、`text_and_selection_changed` 分别表示相对原快照只有选区、只有文字或两者变化。文字发生部分变化也不能推断某个前缀已被接收。失焦或读不到快照时不沿用上次比较。
- 同名空框的追加保护只比较已有回显。`shorter_prefix` 表示可见文字恰好是已提交文字的非空严格前缀，只有此时 `progress.observed_prefix_utf16` 才给出可见长度。`prefix_mismatch` 表示其他文字不符，`echo_lost` 表示先前出现过回显、当前为空。文字完整而选区不符仍记 `text_matched_selection_differs`。这些观察均不增加确认量。`comparison=null` 本身也无法证明从未出现过回显。
- `check=readback` 说明检查发生在读回阶段，`guard=readback` 表示读回超时。相同超时可能看到旧快照或文字已匹配而光标未跟上。`guard=ownership` 表示与允许的快照不符，`guard=selection` 表示选区无法读取或无效。键盘读回时，两次 AX 读取之间按键被处理可能短暂得到写前文字（空 Orca 编辑区为占位文字）与写入后选区的混合快照；该快照按等待处理，持续到期限以 `guard=readback` 结算时，比较值可为 `selection_changed` 或 `text_and_selection_changed`，不按 `ownership` 停止。旧英文终端路径等待上一段 AX 正文和光标的检查属于 `pre_write`，超时记为 `guard=readback`。明确识别的 xterm 与类名查询返回 `-25204` 的英文网页终端都只提交一次。后者的依据仍是 `terminal_label`。回执为 `submitted` 时仍需在接收端确认实际插入。发键前确定拒绝时，提交次数为零，`check=pre_write`。事件边界上的未知结果记为 `submission`，不会补发。取消结合 `cancel_requested` 检查。短暂无变化后成功读回按最终结果解释。

## 留存和接入

听写 Trace、更新 Trace、操作 Trace 与音频捕获诊断持久保存在应用数据目录 `~/Library/Application Support/VoicePort/diagnostics/<实例>/`（非 macOS Unix 为 `~/.local/share/VoicePort/diagnostics/<实例>/`；Windows 桌面为 `%LOCALAPPDATA%\VoicePort\diagnostics\default/`）。普通实例为 `default/`，测试实例为 `test/`，验收实例为 `acceptance/`；自定义 `--socket` 按规范化后的 socket 路径生成独立目录 `<目录名>-<hash>`，不同实例互不覆盖。目录内 `audio-capture.jsonl`、`update.jsonl` 与 `operations.jsonl` 各保留当前和上一批。听写与采集共用的 `audio-capture.jsonl` 每批最多 1 MiB，更新与操作各批仍为 64 KiB；`*.lock` 为同一非阻塞锁。Unix 上目录由当前用户所有且权限为 `0700`，单链接普通文件权限为 `0600`；Windows 桌面依赖 `%LOCALAPPDATA%` 的默认 ACL，并检查普通文件与重解析点，不强制 Unix 的 `0700`/`0600` 模式。追加、轮转与读取有同一非阻塞锁。失败时继续原操作；无权限、文件不可用、其他访问正在持锁时可能缺少事件。日记仅保存在本机，无自动上传；应用退出或重启后仍可查询。导出由明确的 CLI 查询或诊断页触发。

旧版本留在 `<socket>.audio-capture.jsonl` / `<socket>.update.jsonl` / `<socket>.operations.jsonl` 的记录在 Unix 上仍可离线读取，并会并入诊断页列表；新事件只写入应用数据目录，不迁移或改写旧文件。Windows 桌面不读取旧 sidecar，只使用自身默认实例目录。`VOICEPORT_DIAGNOSTICS_PATH` 仅供测试和夹具指定隔离目录，普通使用无需设置。macOS 测试与验收构建分别使用 `VoicePort Test` 与 `VoicePort Acceptance` 应用数据目录。

每条新听写事件记录写入端编译版本 `app_version`，macOS 运行包版本一致且能读取数字构建号时另记 `app_build`。旧事件缺省，查询时不补写当前版本。

可持久化字段限定为随机 ID、代次、时间、版本与构建号、固定阶段/枚举、路由、结果、固定原因、计数和关联 ID，另保留录音系统实际返回的固定错误域及数字状态。没有录音、转写、文件名、来源 ID/标题、输入框或剪贴板正文、设备名称/UID、按键、凭据或自由文本错误。手工复制只在选定正文非空时记录固定入口，不读取所选文字或剪贴板；Windows 听写只记录固定操作阶段和错误枚举。查询对日记按类型解析后重编码，未知字段不会随导出返回。

更新检查 `checked` 事件在 `outcome=lookup_failed` 时附带固定 `reason` 码：`network`（连接/网络失败，含 TLS 或代理拒绝连接）、`timeout`（请求或 CLI 超时）、`http_status`（非成功 HTTP 状态或受限/限流响应）、`parse`（响应、版本或资源解析/校验失败，不含传输层连接失败）、`cli`（GitHub CLI 不可用、鉴权或退出失败）、`unknown`（本地条件或无法细分的失败）。旧日志没有 `reason` 字段仍可读取，此时按未知处理；成功结果不写 `reason`。

分段诊断借鉴 OpenTelemetry 的[事件属性](https://github.com/open-telemetry/opentelemetry-specification/blob/f4e8561cda3d325bf588c9fc19ea13ed3e113a2b/specification/trace/api.md#add-events)、[低基数错误分类](https://github.com/open-telemetry/semantic-conventions/blob/2a74abc0e06bf342acd10730469043daaabc368f/docs/registry/attributes/error.md#error-type)和[已恢复状态及隐私处理](https://github.com/open-telemetry/semantic-conventions/blob/2a74abc0e06bf342acd10730469043daaabc368f/docs/general/recording-errors.md)。在原有里程碑附固定枚举与累计量，只在实际停写时报告守卫。无需引入 SDK、外部上报、自由文本错误或逐段日志。比较复用原有快照，不为诊断增加目标读取、写入、等待或重试。

可复用入口在 `voiceport_control::trace` 与 `voiceport_control::trace::operations`。生产者在开始时分配 `Trace`，给异步任务传递绑定代次的句柄，通过结构化 `Event` 记录实际观察。显式继续同一操作时用 `continuing` 绑定新的代次。采集原生错误继续通过录音诊断的 `CaptureRecord` 写到相同日记。覆盖面包括 macOS GUI 听写、音频捕获与转写、投递各阶段与停止守卫、显式复制、软件更新检查/下载/安装，以及文件转写（准备、处理、清理等待、就绪、取消、完成与导出原因）、转写来源测试（逐来源路由/探针结果、清理等待、批次计数）、麦克风电平测试（打开、接入、检查输入、复核及结束原因）、手工选择正文复制（听写页、最近听写、文件转写、快捷历史、快捷恢复入口）和 Windows 听写/停止/恢复/重试/手工复制。CLI 发起的听写仍用自己的 operation ID，音频故障保留可查询的 `audio_capture.attempt`。记录自动投递里程碑和最终确认数，逐段输入事件不单独写盘。`result_ready` 表示当前结果已经可以显示，近期听写历史的独立保存状态由历史页管理。重启后从历史恢复的正文没有当前进程的代次。
