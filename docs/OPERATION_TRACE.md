# 听写 Trace ID

macOS 的普通听写在 Controller 接受快捷键、快捷面板或工作台请求时分配一个随机 Trace ID。进入 Controller 并形成拒绝回执的请求也可查询。再次开始听写会换 ID。对同一录音显式重试或转写已保留片段时沿用 ID，用新的 `generation` 区分转写尝试。拒绝进入 Controller 的请求没有可关联的代次。

## 查看和导出

在工作台的「听写结果」展开「投递详情」，选中 `Trace ID` 后按 `⌘C`。若新一轮失败而界面仍显示上一轮正文，查看与要排查的那一轮对应的详情。这里还显示已有的原位确认、失败阶段和操作提示。

也可以从 `voiceport --json status` 的 `data.input.trace.trace_id` 读取最近一次 GUI 尝试的 ID。`generation` 对应 `data.input.gui_receipt.generation`。该 Trace 有过事件写入失败或未绑定到日志时，`write_failed` 为 `true`。安装版可用 `voiceport skills get trace` 离线查阅字段含义和定向复验命令。[随包排查指南](../skills/voiceport/references/operation-trace.md)

```bash
voiceport --json dictation trace TRACE_ID
voiceport --json --socket /absolute/path/control.sock dictation trace TRACE_ID
```

用创建该 Trace 的实例 socket。`--json` 输出标准 CLI JSON 响应，按需重定向即可留存机器可读的副本。`data.events` 以本机日记写入顺序返回。`elapsed_ms` 是同一 Trace 内的单调时间，`triggered.unix_ms` 是收到触发时的 Unix 毫秒。不同线程写入的顺序可能与观察时间略有交错。`duration_ms` 只在现有计时能测到这一阶段时出现有效值。读回成功表示查询完成，听写与投递结果各看自己的事件。

App 退出后可以继续查询。`not_found`（退出 6）表示这个实例的留存中找不到 ID。`busy`（退出 4）表示读回时日记正被写入，稍后可重查。权限或文件异常返回 `trace_unavailable`。`trigger_retained: false` 表示起点已不在可读记录中，或只有旧版本的录音故障记录。中断、写入失败和轮转均可能造成缺项。

## 用证据定位

1. 保存这次 Trace ID 和选择的实例，用同一 ID 读回事件。按 `generation` 看各次尝试，优先找第一条带失败/超时观测的阶段。保留后续事件。采集失败可能先报告超时，随后才观察到同一轮录音槽释放。
2. `failure`、`released` 是录音故障诊断的原有观测。`opening`、`input_node`、`starting` 和 `first_frame` 区分打开、准备及首帧问题。`capture_sealed` 记录结束结果以及当时实际取得的摘要。普通取消可以只有 `outcome=cancelled`、`summary.signal=unknown`、回调/帧数与 `first_frame_ms` 为 `null`，即使实时电平已经出现。声音检查仍按麦克风页的指引操作。[录音诊断](MICROPHONE.md)
3. `transcription` 的 `completed` 与 `result_ready` 分别表示转写已产出最终文字和结果已在面板可用。转写 `failed` 或 `empty` 时，先核对同一代次的采集与既有来源/语言设置。`recovery_available` 记录保留录音或片段的事实，随后显式重试的 `retry_requested` 使用新代次。`cancel_requested` 记录请求，`transcription.state=cancelled` 表示转写已经取消。普通取消可能没有 `released`。在新操作开始前读取同一 socket 和 PID 的 `status`，用 ID、代次对齐取消，检查 `data.state=idle`、`data.pending=false` 和 `data.audio_input_busy=false`，确认当前录音槽已经空闲。App 退出后的导出仍可证明记录到的取消阶段，普通取消的资源释放需要上述实时证据。
4. 最后一条结算的 `delivery` 显示提交、确认、停写标志与观察到的守卫。`confirmed` 表示全部提交操作都已读回。`submitted` 只确认请求已提交。`partiallySent` 与 `uncertain` 需要在目标位置检查。若 `keyboard_final` 显示 2 次提交、1 次确认且 `check=readback`，说明第二次写入提交后未成功确认。`check=menu_focus_restore` 标明停在菜单回到原输入位置的检查，`menu_restore_expired` 表示回切超过时限。`focus_application_changed` 和 `focus_element_changed` 分别表示观测到了不同的应用或元素，`focus_read_cannot_complete` 表示焦点查询返回 AX 无法完成，`focus_unknown` 表示现有证据无法细分。守卫只说明实际观测，发起原因仍需独立证据。已有写入不明时请先检查原输入框；主动复制产生的 `copied` 可按同一个 ID 和代次读回。[投递回执与恢复](INPUT_DELIVERY.md)
5. 经授权后，用合成短句在隔离目标里走原快捷键或快捷面板流程。保留稳定对照与失败复现的两个 ID。修复后用同样的入口、条件和合成句再取新的 ID，比较首次异常阶段、边界、先后时序、提交/确认计数以及手动复制。需要验证用户原输入框接收时，由操作者查看目标。查询 Trace 本身无需读取目标、正文或剪贴板。

## 留存和接入

日志沿用录音诊断的 `<socket>.audio-capture.jsonl`，在实例的私有控制目录创建，一次保留当前与上一批，每批最多 64 KiB。目录由当前用户所有且权限为 `0700`，单链接普通文件权限为 `0600`。追加、轮转与读取有同一非阻塞锁。失败时继续听写；无权限、文件不可用、其他访问正在持锁时可能缺少事件。日记随 macOS 临时目录保留，仅在本机，无自动上传。导出由明确的 CLI 查询触发。

可持久化字段限定为随机 ID、代次、时间、固定阶段/枚举、状态和计数，另保留录音系统实际返回的固定错误域及数字状态。没有录音、转写或输入框正文、设备或应用标识、按键、凭据、剪贴板内容或自由文本错误。查询对日记按类型解析后重编码，未知字段不会随导出返回。

可复用入口在 `voiceport_control::trace`。生产者在开始时分配 `Trace`，给异步任务传递绑定代次的句柄，通过结构化 `Event` 记录实际观察。显式继续同一操作时用 `continuing` 绑定新的代次。采集原生错误继续通过录音诊断的 `CaptureRecord` 写到相同日记。覆盖面以 macOS GUI 听写及已绑定结果的显式复制为主。CLI 发起的听写仍用自己的 operation ID，音频故障保留可查询的 `audio_capture.attempt`。文件转写、来源测试、麦克风电平测试、手工从文本视图选择并复制正文和 Windows 暂未接入。记录自动投递里程碑和最终确认数，逐段输入事件不单独写盘。`result_ready` 表示当前结果已经可以显示，近期听写历史的独立保存状态由历史页管理。重启后从历史恢复的正文没有当前进程的代次。
