# macOS 性能基线

产品基线为 `0b6bd0cbaed04d14e66a0c3d8567c2185298f260`（VoicePort `0.3.16`，build `22`）。该提交缺少 Python 驱动和 Rust debug example。#54 同机配对先把冻结探针移植到产品基线，再测 #63 的 freeze-05。两侧均运行实际 `voiceport` CLI、生产 Controller、IPC 和 AppKit 定时器，设备、识别和更新使用合成输入。

## 生成 PR 对照 Markdown

两侧从各自干净的 checkout 用现有 `fixture` 入口采样，保留 `report.json` 和同目录原始日志。用实际完整提交 SHA 替换变量；基线和候选按顺序采样，保持同主机、开机期、SDK、工具链、构建配置、供电和负载条件。每侧用新证据目录，先按项目规则协调共享锁。命令默认 30 轮、空闲 60 秒；缩短只作 smoke。

```sh
# 每侧在对应 checkout 执行；为 REPORT_DIR 指定全新私有目录。
python3 -I scripts/performance_baseline.py fixture --expected-head "$SIDE_SHA" \
  --evidence-dir "$REPORT_DIR"

# 从能解析两个提交的仓库运行；stdout 可本地保存、检查后手工粘贴。
python3 -I scripts/performance_compare.py "$BASE_REPORT" "$CANDIDATE_REPORT" \
  --base-sha "$BASE_SHA" --candidate-sha "$CANDIDATE_SHA" \
  --environment-id same-host-session-01 > comparison.md
```

`--environment-id` 是采样者对上述条件一致的声明，不是从同型号机器推断。用不含身份或路径的标签，另在私有证据中保留实测环境。未声明或报告环境字段不一致时不算差值。比较器核对 schema 1 的夹具报告、完成/退出/清理回执、HEAD 与干净状态、固定夹具源码及样本清单、同窗同样本数、原始 stdout 的摘要与逐轮顺序，并用最近秩从原始样本复算汇总。每个运行模式须有恰好一条已达到请求时长、面板状态匹配且与报告一致的实际 idle 观测。两侧的有序听写观测向量完全相同，不能证明独立采样，即使日志格式或报告元数据不同也不比较。样本清单为报告的固定清单身份，设备实际用的是源码生成音频，由夹具源码身份另行核对。历史 #54 补丁物化树不是干净 checkout，仍用该配对的冻结比较器。

退出 `0` 表示受支持的合成阶段有完整配对证据，不是预算通过或性能提升；退出 `1` 仍输出 Markdown，标明失败、缺失或不兼容；用法错误退出 `2`。计数为有效 / 已观察但无有效阶段值 / 未观察。日志无法复核时计数未知，不当作零。任一全局证据不成立时不算差值；缺失阶段只禁用该行差值，整份报告仍以非零退出。`Recording` 不代表首个音频帧，现有探针不对首帧计时。离屏准备只并排报告，不能算差值或套用真实点击预算。只生成本地 Markdown，不读取或上传真实音频，不发送 PR 更新。沿用 [Hex v3.5.2](https://github.com/anomalyco/hex/blob/v3.5.2/docs/perf.md#in-a-pull-request) 的人工解读与生成证据分离做法，不引入其工具或外发步骤。

定向回归：`python3 -I -m unittest discover -s Tests/CITests -p test_performance_compare.py`。

## 固定并物化两侧源码

从 #54 配对归档取得 `reference.patch`、`freeze-05.patch` 和独立比较器 `check.py`。两份补丁均以产品基线为 HEAD。freeze-05 的物化树等于 #68 旧 head `1108b427be7b323a585c3de5611d5204976757b3` 的提交树。后续文档修订产生的提交有自己的树 ID，复跑历史配对仍固定下列输入。

| 输入 | SHA-256 | 应用后的 Git tree |
| --- | --- | --- |
| `reference.patch` | `ea96e8281134ad03237146c470e8e4767d30f74b256f851590c3d107e9484258` | `1a1b064c3725a255f3fbc70b09d35baccf6c71ad` |
| `freeze-05.patch` | `cde63d70357d2a81f3c2e1e390767221eb943730242d057e5fa7b23069ad1615` | `3815feb1d0e49d95e0960f64bd6df11735d108b1` |
| `check.py` | `27cb5da02d24bbe7232203e004728ca1399908b59d0f3beef91a8e5ac32d7213` | 在两侧 checkout 外运行 |

基线移植补丁共 14 个文件，带入驱动、样本清单、说明、debug example 及所需的 debug 接线。它导出合成音频和本地文件识别计时入口，在既有隐藏面板刷新路径加计数，并让 debug 音频夹具的 CLI `status` 使用合成辅助功能状态。基线沿用 `showQuickPanel:`、100 ms `Delegate::tick` 和关面板后仍调用 `refresh_contents` 的生产路径。候选的工作台、打开时准备和隐藏时刷新门控属于 freeze-05 的产品差异。保留整份基线探针补丁可复核原计时范围，直接从候选复制整个面板或 Controller 会改变被测基线。

从能够解析上述两个提交的本地仓库 Git 根运行以下命令。将 `inputs` 指向已取得的输入目录。两个新 checkout 只借用本地 Git 对象，应用补丁、写索引与输出证据均在私有目录内进行。

```sh
set -eu
umask 077
repo=$(git rev-parse --show-toplevel)
inputs=/absolute/approved/vp54-pair-inputs
base=0b6bd0cbaed04d14e66a0c3d8567c2185298f260
old_head=1108b427be7b323a585c3de5611d5204976757b3
reference_tree=1a1b064c3725a255f3fbc70b09d35baccf6c71ad
candidate_tree=3815feb1d0e49d95e0960f64bd6df11735d108b1
objects=$(git -C "$repo" rev-parse --path-format=absolute --git-path objects)
test "$(git -C "$repo" rev-parse "${old_head}^{tree}")" = "$candidate_tree"

verify_sha256() {
  test "$(shasum -a 256 "$1" | cut -d ' ' -f 1)" = "$2"
}
verify_sha256 "$inputs/reference.patch" ea96e8281134ad03237146c470e8e4767d30f74b256f851590c3d107e9484258
verify_sha256 "$inputs/freeze-05.patch" cde63d70357d2a81f3c2e1e390767221eb943730242d057e5fa7b23069ad1615
verify_sha256 "$inputs/check.py" 27cb5da02d24bbe7232203e004728ca1399908b59d0f3beef91a8e5ac32d7213

mkdir -p "$repo/.voiceport"
replay=$(mktemp -d "$repo/.voiceport/vp54-replay.XXXXXX")
materialize() (
  side=$1
  tree=$2
  checkout="$replay/$side"
  git init -q --template= --object-format=sha1 "$checkout"
  printf '%s\n' "$objects" > "$checkout/.git/objects/info/alternates"
  cd "$checkout"
  git checkout -q --detach "$base"
  git apply --check --index --whitespace=error "$inputs/$side.patch"
  git apply --index --whitespace=error "$inputs/$side.patch"
  test "$(git write-tree)" = "$tree"
  git read-tree "$base"
  python3 -I "$inputs/check.py" pin --head "$base" --tree "$tree" > "$replay/$side.pin.json"
)
materialize reference "$reference_tree"
materialize freeze-05 "$candidate_tree"
printf '%s\n' "$replay"
```

`git write-tree` 核对全部索引内容。`git read-tree` 将私有索引还原到基线，保留物化文件，复现原报告的未提交补丁状态。`pin` 再核对实际文件字节、模式、额外文件和最小输入。任何一步失败都应保留退出码并停止。裸基线 `git show "$base:scripts/performance_baseline.py"` 会失败，物化成功后两侧均可运行 `python3 -I scripts/performance_baseline.py fixture --help`。

## 在同机顺序复跑

在同一开机期、同一 macOS/SDK、Rust/Cargo、Python、构建环境、电源及负载条件下，使用已就绪的离线依赖和获准的离屏 AppKit 环境。等同 UID 主机锁与各 checkout 锁空闲，先基线、后候选。沿用上段变量，每侧使用全新的证据目录及其独立 target。

```sh
(
  cd "$replay/reference"
  python3 -I "$inputs/check.py" run .voiceport/vp54-30x60 \
    --head "$base" --tree "$reference_tree"
)
(
  cd "$replay/freeze-05"
  python3 -I "$inputs/check.py" run .voiceport/vp54-30x60 \
    --head "$base" --tree "$candidate_tree"
)
python3 -I "$inputs/check.py" compare \
  "$replay/reference/.voiceport/vp54-30x60" \
  "$replay/freeze-05/.voiceport/vp54-30x60" \
  "$replay/freeze-05/fixtures/performance/samples.json" \
  --head "$base" --tree "$candidate_tree" > "$replay/pair-comparison.json"
```

`run` 在两侧实际调用 `scripts/performance_baseline.py fixture --detached --runs 30 --idle-seconds 60 --expected-head "$base"`，另传各自的 `--evidence-dir`。驱动持有双锁，以 `cargo build --offline --locked` 构建 debug example 和 CLI，再依序启动 `headless`、`detached` 两个进程。保留 `report.json`、各检查的 stdout/stderr、`comparison-input.json` 和 `pair-comparison.json`。两侧均须核对源码与环境的运行前后摘要、二进制与样本清单身份、三项实际退出码和清理。锁冲突应记录为未启动，待锁释放后换全新证据目录。缩减 `--runs` 或 `--idle-seconds` 的直接驱动运行只用于 smoke。最近秩 `ceil(p × n)` 在 30 次时取第 15 项和第 29 项。

## 指标边界

| 场景 | 起止和判据 |
| --- | --- |
| 受阻 IPC | 合成设备确认进入打开门闩后，从发起实际 CLI `status` 子进程到读回回复。包含进程启动、私有 socket 和 100 ms 主线程调度。逐轮校验服务 PID、`permissions`、`opening_microphone=true`，再发 Stop 并读回取消。 |
| 首个有效状态 | 第二次 CLI Start 放行合成设备。分别记录发出 Start 到读回接纳及首次观察到 Controller `Recording`。合成音频电平到达后才发出 Stop。 |
| 停止至终稿 | 从发出 Stop 分别计至 AAC 已封装且验证、Controller `Ready` 和 CLI `dictation result` 返回固定合成终稿。CLI 听写为 `delivery=none`。 |
| 投递确认 | 独立 GUI Controller 夹具注入终稿，至确认 `Confirmed` 和自有合成目标内容。初始 `A|B` 最终为 `A合成回执 VoicePortB`，写入一次。该同步计时属于另一会话。 |
| 隐藏刷新 | `headless` 完成听写后测面板未创建的 60 秒窗口。`detached` 释放并收束双门闩后测已创建且隐藏的 60 秒窗口。计数只覆盖快面板内容刷新。 |
| CPU、唤醒、内存 | Darwin `proc_pid_rusage` 给出分窗口的 user＋system 单核 CPU 百分比、两种内核唤醒增量、结束 RSS 和被测进程存续峰值 phys footprint。峰值含该进程在窗口前的工作，CLI 子进程内存另属其进程。 |

`headless` 不创建 `NSApplication`、状态栏项或窗口。`detached` 预建脱离窗口的快捷面板并预跑一次，再测 30 次普通路径。合成设备打开和更新查询均进入门闩后，再在同一个至少 2 秒的阻塞窗口内测 30 次。计时从调用离屏刷新探针至滚动复位且打开按钮通过 `enabled` 和无 window 的断言。基线走 `owner.refresh()`，候选额外走 `prepare_quick_panel(panel)`。因此 `detached_probe_source_equal=false`，两侧离屏 p95 各自报告，不能直接相减、算改进率或套用点击预算。

历史配对的受阻 `status` p95 为 `123.783 / 123.332 ms`（基线 / 候选），两侧均在 `250 ms` 预算内。已创建且隐藏面板的 60 秒刷新为 `600 / 0`，未创建面板为 `0 / 0`。阶段耗时及单窗口 CPU、唤醒、内存是观测值。隐藏刷新计数的入口见 [quick_panel.rs](../crates/voiceport-macos/src/app/quick_panel.rs)。听写提示层、电平和历史各有自己的刷新入口与可见性条件，需各自观测。

真实状态栏点击需在获准的专用隔离图形会话中另测，从系统分发状态栏点击事件计到实际弹层可见且目标控件可交互。每轮关闭并复位，在两侧用同样的合成注入方法各测 30 次暖态无阻塞、30 次设备和更新各延迟 2 秒，并单记首次构建。真实点击 p95 的原型预算是 `100 ms`。#54 的离屏配对未覆盖事件投递、弹层展示、焦点切换、真实设备枚举或点击首屏。

## 发行版启动与状态菜单

在已获准且独占的 macOS VM 中，从已登录、解锁的本地 Aqua 控制台运行。使用可丢弃的测试账户和离线环境，预先放置固定的 Developer ID 发行版 `VoicePort.app`，路径避开系统与用户的 `Applications`，账户中无日常应用数据或登录凭据。使用预期发行版本、build 和 Team ID，记录包的来源提交。探针核对虚拟机、启动 UUID 和会话，沿用同机双锁与发行包的布局、签名检查。每轮只读检查 Darwin 进程表，发现已有 VoicePort 进程或无法确认进程表时拒绝启动。进程检查失败报告记录 `process_check` 的阶段与状态。系统读取失败时附操作和 `errno`，不保存进程表或可执行文件路径。系统辅助功能与事件投递权限仅预检。运行期间保留菜单栏可见并闲置该桌面，跨版本比较使用一致的账户初态。

```sh
python3 -I scripts/launch_performance.py \
  --authorized-isolated-vm "$BOOT_UUID" "$AQUA_SESSION_ID" \
  --app /absolute/staged/VoicePort.app \
  --release "$VERSION" "$BUILD" "$TEAM_ID" \
  --evidence-dir .voiceport/launch-release-01
```

| 报告指标 | 起止和判据 |
| --- | --- |
| `ipc_ready_ms` | 从派生发行版进程前到 bundled CLI 在独占 socket 返回首个匹配 PID 与包路径的 `status`。包含 CLI 启动和采样等待。 |
| `menu_ready_ms` | 同一启动起点，到系统 AX 树中能在屏幕准确命中该 PID 的状态栏项。与 IPC 独立取样。 |
| `first_click_ms` / `warm_click_ms` | 从发送系统右键抬起事件前，到真正的菜单中「打开结果与设置…」已启用、支持 AXPress 且可在屏幕命中。每次发送前核对 Aqua 会话、状态栏项所属 PID、屏幕命中及菜单已关闭。首次关闭经读回确认后才发温态点击。 |
| `idle` | 已确认菜单关闭（未投递点击时跳过该检查），在无普通应用窗口且匹配 IPC 状态为 `idle`、无忙碌或发现任务时开始 60 秒窗口。窗口结束只做一次有界状态判断，稍后恢复的状态不计入该轮。能识别的首启窗口使该阶段记 `unavailable`，原因为 `first_run_window`。以两次 Darwin 计数读回时刻计算时长和单核 CPU 百分比，另记录两种唤醒增量和结束 RSS。 |

默认每轮一个新进程、各一次首点和温点、一个空闲窗口，合计 30 轮。`--runs 1` 供启动核验。进程级首轮保留系统缓存。报告保存包输入摘要、逐轮结果、清理前已观察到的进程退出码和最终清理回执。延迟汇总沿用最近秩 P50/P95。阶段期限为 5 秒，每次 AX 和 IPC 查询使用该阶段的剩余预算。权限或事件无法取得时记 `unavailable`，未进入的阶段记 `not_measured`，期限内的非重试观察错误记 `failed`，逾期记 `timeout` 并保留原错误码。菜单 AX 查询出错时附 `error_operation`，可区分元素发现、归属、几何、屏幕命中及菜单操作。结构化 IPC 超时仅在剩余预算内重试，空闲窗口末端仍只判断一次。报告终态和命令退出码相对应。是否取得真实菜单样本须读各指标计数。此探针测右键状态菜单，左键快捷面板的真实点击预算按上节另行取证。

点击投递逾期时，该次点击保留 `timeout`，并以 `phase: click_dispatch` 和 `posted` 记录投递阶段及是否已经发送鼠标抬起事件。已发送时仍在限定时间内尝试复位，首点逾期时跳过温点。

探针只用 `status`、系统菜单事件与只读进程计数。通过定向回归可单独检查计时和数据分类，实测值保存在隔离 VM 的私有证据目录。

```sh
python3 -I -m unittest discover -s Tests/LoopTests -p test_launch_performance.py
```

### 同机交替比较两份 App

在同一获准的隔离 Aqua VM 及同一开机期，预先暂存两份真实 `VoicePort.app`，两份使用同一签名类型及签名身份。`--candidate-app` 启用配对，固定两侧版本、build 和来源提交。探针在测量前后核对两份包的完整布局、签名及固定输入摘要，来源 SHA 由采样者按实际构建记录提供。Developer ID 包传 Team ID，使用本地签名的预览包时加 `--preview` 并传两份包共用的证书 SHA-1。两份包内容相同的 A/A 正控在报告中单列。保持 VM 配额、系统、供电、菜单栏和负载条件一致，不直接对比不同机器或不同开机期的报告。

```sh
python3 -I scripts/launch_performance.py \
  --authorized-isolated-vm "$BOOT_UUID" "$AQUA_SESSION_ID" \
  --app "$BASE_APP" --release "$BASE_VERSION" "$BASE_BUILD" "$TEAM_ID" \
  --candidate-app "$CANDIDATE_APP" --candidate-release "$CANDIDATE_VERSION" "$CANDIDATE_BUILD" \
  --pair-commits "$BASE_SHA" "$CANDIDATE_SHA" \
  --evidence-dir .voiceport/launch-pair-01
```

使用没有已有 VoicePort 偏好或正式数据的新测试账户。探针读取原生账户的 `NSHomeDirectory()`，核对录音缓存不存在或为空，并记录采样起止的缓存与偏好验空结果。每轮按基线、候选顺序各启动一次，从相同测试设置开始，跳过上手窗口，关闭自动更新和自动粘贴。探针拒绝非空偏好，只在本轮已确认导入且自有进程组已退出时清理临时设置。清理前读回失败时仍尝试有界删除并验证结果，报告保留任何清理错误并暂停采样。两侧每次各自使用独立空目录作为 HOME、临时目录、IPC 和来源/模型数据路径。运行前保持访客网络离线并留出独占桌面。若清理回执未知，应核对该次进程组和测试账户的偏好域后再运行。

`menu_usable_ms` 从开始派生进程计到首个真实右键菜单中目标项可操作。它包括轮询和事件投递，沿用上表的 AX、PID、命中和目标菜单项检查。`idle_rss_bytes` 是同一轮进程的空闲窗口结束 RSS，默认 60 秒，`--idle-seconds` 缩短仅作 smoke。轮次一按每侧在该次命令中的首个进程报告，后续轮次按温态报告，每轮仍启动新进程，系统缓存和 VM 开机期保持连续。此处首次指配置完成后的首次采样，右键首点和同进程温点仍保存在各轮原始记录中。

`report.json` 的 `launch_pair` 模式记录实际启动顺序、每轮包版本与测量状态，以及两侧各档最近秩 P50/P95、有效数 `n` 和状态计数。`delta` 为候选分位数减基线分位数。整轮缺失、输入变化或清理未确认时不算差值。AX 或事件投递不可用、菜单观测超时、首次引导窗口或空闲观测失败时，保留原因，对应档位的缺测指标不算差值。完整配对退出 `0`，指标缺测或证据不完整退出 `1`。默认 30 轮指每侧 30 个进程，`--runs 1` 只测首次。数值供同机观察，无性能提升或预算判决。入口供显式运行，默认 CI 不启动 App 采样。交替和固定测试配置的参考见 [TypeWhisper 启动对照](https://github.com/TypeWhisper/typewhisper-mac/blob/e5660a759e3086fe8b7d3d48763075f3ff379c3c/scripts/performance/launch_benchmark.py#L1-L32)。

## 中文和中英混合语音

[样本清单](../fixtures/performance/samples.json) 固定四条原创拟制语句、顺序、分段、声音和语言。清单语句采用 CC0-1.0，可公开复用。#54 配对记录了清单摘要，合成听写的音频来自夹具，终稿为固定字符串。以下文件识别实验使用 eSpeak NG 1.52.0 在本地生成普通话和英语片段，留存合成器及各 WAV 的精确摘要。`cmn` 与 `en-us` 交替模拟中英混排，跨版本比较复用同一组实际 WAV。自然口音、真实环境和跨语种产品准确率需用各自的样本评估。

在包含探针的 checkout 根运行。合成一次，随后给每侧 `model` 传同一份样本目录、模型和 runtime，分别指定一致的轮数、对应的 `--expected-head` 和新证据目录。下例对应上述以基线为 HEAD 的物化树。

```sh
python3 -I scripts/performance_baseline.py synth \
  --espeak /absolute/approved/espeak-ng \
  --evidence-dir .voiceport/perf-samples-01

python3 -I scripts/performance_baseline.py model \
  --model-id orca:paraformer-bilingual-zh-en \
  --model-dir /absolute/approved/model \
  --runtime-dir /absolute/approved/runtime \
  --samples-dir /absolute/path/to/perf-samples-01 \
  --expected-head 0b6bd0cbaed04d14e66a0c3d8567c2185298f260 \
  --runs 30 \
  --evidence-dir .voiceport/perf-model-01
```

只传已获授权、已就绪的本地模型和运行时。按[固定目录](../crates/voiceport-macos/src/model_library/catalog.rs)核对 ID、版本和资产。脚本留存模型、dylib 和样本文件的大小、SHA-256 及文件输入起止一致性。CER 对参考和假设应用 Unicode NFKC、完整 casefold，移除空白及 Unicode P/Z 类别，保留拉丁字母、汉字、数字和其他符号。按 Unicode 码点计算 Levenshtein 插入、删除、替换的最小距离，以归一化参考码点数为分母，重复轮次分别累加分子和分母。保留简繁、数字写法和拼词差异。模型失败时保留日志，套件退出非零。

每个样本的进程冷态为 30 个新进程中的第一次识别。进程热态在另一个新进程中预跑一轮，再测 30 次。每轮观察 `Session::new`（路径检查、dylib 打开、识别器创建）、读入和送帧、flush 与终稿，并收集首个非空局部结果。无局部结果时该指标为 `n=0`。进程冷态保留 OS 页缓存，文件摘要核对会先读取资产，热态每轮仍创建识别器。#54 配对未测真模型、CER、真实模型 Stop 延迟或预热收益。

## 定时合成 PCM 的本机听写

对上述 `model` 命令追加 `--live`，固定当前 checkout 的完整 HEAD，并换一个全新的证据目录。此模式在 Apple Silicon 上预检支持中文的流式模型，例如 Paraformer。计时前创建一份私有只读输入副本，报告摘要、仓库 SHA-256 预检和全部轮次均使用该副本。模型或运行时不符则不采样，运行结束移除临时副本。普通文件模式沿用原有校验。默认每档 30 轮，`--runs 1` 可验证接线。短段使用 `zh-schedule.wav`（`zh`）。长段按清单顺序拼接四条完整非空语音并重复一次，段间加清单指定的静音，使用自动语言。含不完整 PCM 帧的样本会被拒绝。报告保留两个实际 WAV 的摘要、时长、语言、参考文字和原合成器身份。整轮按音频时长执行，长段 30 冷加 30 热会持续占用同机验证锁，应预留时段。

| 字段 | 测量边界 |
| --- | --- |
| `capture_first_frame_ms` | 探针 Start 到首包送入生产 PCM 队列。校验首包后、尝试入队前取时；成功入队才计数。预先解码 WAV，名义每 20 ms 送一包。 |
| `first_nonempty_partial_ms` | Start 到识别 worker 在 Stop 前发出的首个非空局部结果。 |
| `stop_to_final_ms` | 送完最后一包后显式 Stop，计到生产流式路径返回有效终稿。包括队列尾部消费及模型冲刷，截止在会话析构前。 |
| `open_ms` / `final_ms` | 识别线程构造 `Session` / Start 到终稿。`recognizer_open_share` 是两者逐轮相除，构造可与供帧重叠。 |

每档记录成功、识别失败和未获得有效逐轮回执的次数。各延时的 `n` 只计成功轮中观察到该阶段的值，`unobserved` 也包括成功但未发出局部结果的轮。报告的 `checks` 单列子进程失败与退出及清理回执，原始 JSON 行留在 stdout。子进程失败或回执缺失时停止继续采样，在清理已确认时保留日志中已写完且顺序正确的轮次。失败轮、失败预跑或缺行使套件退出非零；CER 仅纳入成功轮。峰值是各档已记录的最大进程存续 phys footprint，热进程包含预跑的影响。只将真模型结果用于构造成本的判断。

该入口覆盖生产流式 PCM 队列、重采样、识别和终稿路径。真实键盘、麦克风、应用规则选源与模型快照、AAC 封装、界面及投递仍需各自的测量。设备性能数值供同机分析使用，Rust 合成回归只校验接线。统计语义可用 `python3 -I -m unittest discover -s Tests/CITests -p test_performance_baseline.py` 复核。

## 预热是否值得

[生产本地路径](../crates/voiceport-macos/src/local_runtime.rs) 的 `transcribe_live` 和 `transcribe_file` 都先调用 `Session::new`。流式来源在开始听写后启动工作，离线来源等缓存封装后才提交。`Native::open` 调用 [C++ 桥](../crates/voiceport-macos/src/local_runtime/bridge.cc)，打开两份 dylib 并创建 recognizer。作用域结束时销毁 recognizer 并 `dlclose`。取得配对真模型结果后，可对照各样本冷、热态的 `open_ms`、`final_ms`、`recognizer_open_share` 和峰值内存，评估构造成本。要量化保留识别器的收益，还需实际测复用路径。公开参考见 [CC0 1.0](https://creativecommons.org/publicdomain/zero/1.0/) 和 [eSpeak NG 1.52.0](https://github.com/espeak-ng/espeak-ng/releases/tag/1.52.0)。
