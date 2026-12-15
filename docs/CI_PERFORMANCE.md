# CI 耗时与优化

## 实测基线

2026-11-16 读取现有 `macOS CI` 最近 12 次已完成且成功的运行。按 GitHub 的 `createdAt → updatedAt` 计算，总耗时中位数为 **117 秒**，范围 **109–159 秒**；该口径包含排队和收尾时间，不等于纯编译时间。

重点样本：

| 运行 | 变更/分支 | 总耗时 | job 耗时 | 缓存恢复 | 原合并检查步骤 |
| --- | --- | ---: | ---: | ---: | ---: |
| [43890179432](https://github.com/forwaryan/voiceport/actions/runs/43890179432) | README 界面截图 PR | 126 秒 | 122 秒 | 20 秒 | 84 秒 |
| [43873748885](https://github.com/forwaryan/voiceport/actions/runs/43873748885) | main | 159 秒 | 155 秒 | 18 秒 | 120 秒 |
| [43890895017](https://github.com/forwaryan/voiceport/actions/runs/43890895017) | README 截图合入 main | 157 秒 | 153 秒 | 17 秒 | 122 秒 |

第一条运行的完整日志显示：恢复缓存约 **903 MB / 946,700,776 字节**；Rust test 编译 12.74 秒、clippy 4.05 秒、release 编译 9.02 秒，打包测试 40.769 秒。缓存精确命中后打印 `not saving cache`，因为原 key 只随平台、工具链和 Cargo.lock 改变，后续同 key 不会更新工作区产物。不能把命中旧 target 缓存等同于当前源码无需重编译。

这说明当前最明显的浪费是文档 PR 执行整条原生构建链，以及恢复整个 target 目录的成本。现有约两分钟的基线也不足以直接采用其他项目宣传的十倍加速数字。

## 已实施方案

1. **macOS 文档 PR 快速路径。** 仅允许修改 `docs/LOOP_METHODS.md`、`docs/LOOP_LESSONS.md`，以及新增或修改 `README.md`、`docs/images/` 内的 Markdown 和常见图片，允许组合。`Rust and packaging` 仍执行范围回归和 `git diff --check`。涉及任一流程文档时，用 macOS 自带的 `libcmark-gfm` 离线解析两份文档，核对实际渲染的相对链接和按可见标题文字生成的锚点，包括互相引用和页内跳转，跳过代码示例和外链。范围判定无需解析库，专项检查和对应回归在缺库或解析失败时会报错。两份流程文档计入[输入完整性清单](PACKAGING.md#product-inputs-and-licence-materials)，未参与编译或包内容生成。其他文档默认全量，例如 CLI 用 `include_str!` 嵌入 `docs/TRANSCRIPTION_PLUGINS.md`。
2. **完整检查的触发范围。** 删除、改名、文件类型或模式变化、非普通文件、混入代码或工作流等其他路径、空差异和范围不明均执行全量。每次 `main` 推送保留双端全量验证。[Windows 原生 CI](WINDOWS.md#native-windows-ci) 在每个 PR 仍执行构建、链接、冒烟、特性检查和离线测试。macOS 文档快径通过只证明专项检查通过。
3. **核对实际测试树。** 双端记录检出提交、父提交与树。`scripts/ci_scope.py` 比较事件中的 base SHA 与实际 checkout HEAD，后者通常是 GitHub 合成的 PR merge commit。checkout 深度为 2，若仍缺少 base，只尝试获取精确 base，无法核实则全量。使用 NUL 分隔的 Git 原始差异，关闭改名检测，显式包含子模块，按状态和前后模式核对 `100644` 普通文件。
4. **精简 Rust 缓存。** 使用固定提交的 `Swatinem/rust-cache` 2.9.3。缓存键包含编译器、Cargo manifests/lockfiles 和相关环境，保存前清除工作区产物、增量数据与过时依赖。不缓存 Cargo bin，不跳过 `cargo fetch --locked`。依赖预取之后所有原有 Rust/打包检查继续离线执行。该 action 自动设置 `CARGO_INCREMENTAL=0`；仍会编译本工作区源码。
5. **取消过时 PR 运行。** 相同 PR 的新提交取消之前运行；main 用唯一 `github.run_id` 分组，不启用 cancel-in-progress。仅设置 false 仍会替换同组 pending run，不能保证每个 main 提交接受完整检查，因此 main 不共用并发组。被取消的旧运行不能当作验收通过。
6. **暴露实际耗时。** 第一轮将 Rust/streaming、release build、loop/hooks 和 packaging 拆分计时。第二轮先构建 release，再使用有界进程调度器重叠独立检查；各命令的实际耗时、退出码、完整日志和打包分片覆盖另存报告及 CI artifact，便于核对关键路径。

没有引入付费 runner、外部远程编译缓存或新凭据。没有把本地机器的测试速度当作 GitHub runner 的新速度。首次新缓存为空时可能较慢，最终效果需要分别记录冷缓存和热缓存运行。

## 调研依据与取舍

- [Swatinem/rust-cache 原始说明与固定版本](https://github.com/Swatinem/rust-cache/blob/d1527c8f67ef9af357290475d4af4b0fab8f12e0/README.md)：按编译器和依赖键控、清理工作区/增量产物，以及 macOS 缓存注意事项。采用依赖缓存方案，不声称它解决所有源码重编译。
- [GitHub actions/cache 原始说明](https://github.com/actions/cache#usage)：精确 key 命中后不创建新缓存；默认分支缓存可供其他分支恢复。更换方案后首次运行会创建独立缓存，旧缓存不手工删除。
- [GitHub workflow 并发文档](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/control-workflow-concurrency)：按 PR 分组并取消过时运行，不把取消当成功。
- [GitHub 必需检查排查文档](https://docs.github.com/en/pull-requests/how-tos/merge-and-close-pull-requests/troubleshooting-required-status-checks#handling-skipped-but-required-checks)：workflow 因路径筛选而不触发可能使必需检查停在 pending；保留原 job，显式执行适用范围。

公开讨论还常提到 sccache、自托管持久 runner、付费高速 runner 和测试分片。这些方案需要结合源码编译占比、缓存传输成本和 runner 启动成本另做实验。当前先消除已证实的文档构建浪费、缩小缓存，并保留下一轮可分析的分步骤计时。

本轮搜索了 Twitter/X 的 Rust、GitHub Actions、cache 和路径过滤相关关键词，没有获得可核实的原始帖子；未将第三方搜索摘要包装为推特实证。GitHub 原始 README 已通过 `gh api` 读取；文档站直接抓取受限，文档链接供后续核对，不声称本轮已逐段读取这两份网页。

## 第一轮验证与远端接受

本地 18 项行为回归通过，覆盖文档/源码混合、源码删除、源码重命名至 docs、异常文件名、配置与测试变化、main push、未知事件、空差异、缺失/非法 base、缺失 event、失败 base fetch、真实浅克隆成功获取精确 base、实际 merge checkout 引入的 base 变化、嵌入 CLI 的文档修改/删除，以及脚本入口与文档 whitespace 检查的通过和失败路径。另解析 workflow YAML，对照旧版本核对触发事件、只读权限、job 名称、runner 和所有原有检查命令均保留，并核对全量检查条件。

独立 worktree 基于 `13193d5d9f1d315c4c57bcf39a6adb78e8707460`，只包含本次四个 CI 文件的改动。其本地 Rust test/fmt/clippy、release build 和 64 项真实打包测试均通过；19 项 streaming、41 项 QQ Python、28 项 loop、202 项 hook、18 项 CI scope 回归及 QQ Node 入口通过。Rust 套件保留原有 3 项 ignored 测试，未将它们称为已执行通过。本机使用已安装的工具链别名 `1.95`，`rustc -vV` 证实其 release 为 1.95.0、commit 为 `59807616e1fa2540724bfbac14d7976d7e4a3860`。前次指定 `1.95.0` 的下载等待已停止，没有把它当作测试结果。独立复核未发现当前范围内剩余具体问题。

第一轮已发布至 PR #44，并在固定 source/merge SHA 上完成十次全量采样，数值见下文。README 快速路径和合入后的 main 尚未单独接受远端计时，不能将本地验证或代码 PR 采样扩大为这些范围的实测。

远端验证应分别记录代码变更 PR、后续文档 PR 和 main push 的精确 SHA、run/attempt、各 step 实际 conclusion/耗时及缓存大小。代码变更 PR 和 main 必须执行完整测试；文档 PR 必须执行范围测试和 diff 检查，并明确显示文档范围。不能将预期节省的时间写成已达到的性能提升。

## 第一轮十次测试的统计口径

用户要求在最终候选版本上实际测试十次。计划固定同一 PR source SHA 和既有 run，执行首次运行加九次明确的性能采样 rerun，顺序执行，逐次保存 run/attempt、jobs、完整日志和检查执行情况。这里的 rerun 是用户要求的采样，不是掩盖失败的重试；任一次出现失败或未执行全量步骤，保留该样本并停止诊断，不删掉异常值凑十次成功。

主要比较指标采用 GitHub `job.completed_at - job.started_at`，避免 rerun 复用原 `created_at` 导致从第二次起总耗时算错。旧版本十二次样本在此口径下为：平均 **118.92 秒**、中位数 **113 秒**、范围 **106–155 秒**。前文 117 秒为含排队/收尾的 workflow 总耗时，两种口径不能混用。

十次结果报告每次耗时、结论和缓存情况，并给出整体平均/中位数/范围/样本标准差；另列首轮和后九轮，按实际缓存日志识别冷/热缓存。README 快速路径不混入全量 CI 统计。历史样本来自不同提交，和新版本比较只能作为工程参考，不能冒充严格配对的因果实验。

## 第二轮：缩短串行关键路径

第一轮固定候选 `a54893d` 的十次全量 CI 耗时为 203、99、108、100、111、98、107、113、108、103 秒，10/10 成功。包含冷缓存平均 115 秒、中位 107.5 秒；后九次热缓存平均 105.22 秒、中位 107 秒，缓存约 418 MB。第十次 watcher 的网络超时经精确 API/jobs/logs 只读核验恢复，未增加 rerun。

打包步骤仍占约 40 秒。第二轮本机逐项 profile 执行全部原 64 项打包测试并通过，表明重复许可证源扫描、bundle 复制与签名是主要工作；本机 profile 含分析开销，不能和 hosted runner 的 40 秒直接比较。

第二轮保留所有原检查，改变调度与重复准备：

- 先完成锁定 release build，之后 Rust debug 检查与打包检查读取各自的产物；打包测试不得隐式重建 release。
- 打包使用两个独立 Python 进程分片：`RealBundleTests` 整个类与其他类分开，保留 class fixture 生命周期。动态发现并核对完整测试集合，不用固定数量或手写方法列表漏掉未来新增测试。Python mock 状态不跨进程共享。
- 将两个打包分片、Rust 和其他原有离线检查放入最多三个并发进程的有界调度。每个子进程独立日志、真实退出/超时及 owned process group；失败或中断须结算、清理，pending 不冒称 passed。Python unittest 进程另保留自身创建的 session group 清理回执，回执须匹配实际进程 PID 并完整确认退出，缺失或未完成时失败。该机制依赖解释器协作，不声称覆盖 SIGKILL 或外部程序自行创建的 detached session。`--workers 1` 用相同命令做本地串行对照。
- 18 项 CI 范围回归在初始步骤执行；调度器故障回归作为第八个完整检查通道并行执行，仅发现 `test_ci_checks.py`，不递归启动真实全套 CI。README 快速路径不会为此增加完整调度器测试的串行开销。
- 许可证扫描只在单次遍历中复用当前读取的 bytes 和 lowercase 数据，用同一 bytes 计算摘要及长度；不跨调用记忆内容。补充同路径内容改变、文件新增、符号链接替换、MPL 二进制文件和生成字节对应回归，保持完整真实 manifest 不变。
- 七项只检验源 manifest 独立性的反例只复制被修改的 manifest，仍要求在源 manifest 对比处触发原始具体断言；实际材料缺失/篡改与重签名测试继续执行。

源码、registry 和已构建 release 为共享只读输入，测试修改保留在各自临时目录。并行收益取决于 CPU/I/O 竞争，应以集成版本的 hosted runner 结果判断；未执行的新版本结果不写成已达成的一分钟目标。

## 第三轮（Item 173）：macOS CI 的 Rust 调试信息

2026-12-02 固定诊断树为 `c29ad7c18a633edc47c221700fa68bea25c28a30`（tree `91b2c6f01c1cc72359ca8d9ddba95664ac2ddfbb`）。以下五条是 `main` 的五个不同提交，各自首次运行且成功。runner 均为 `macos-15`，实际镜像 `macos-15-arm64 20261123.0558.1`，Rust `1.95.0`（`59807616e`），Node `22.23.5`。耗时由 GitHub run 和 job 时间戳计算，单位为秒。

| Main push | 作业 ID | 实际 checkout | 排队 | 创建至作业完成 | 作业 | Rust 缓存恢复 | Release 构建 | 离线检查 |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [46688914760](https://github.com/forwaryan/voiceport/actions/runs/46688914760/attempts/1) | 142790547873 | `c29ad7c` | 4 | 241 | 237 | 25 | 44 | 137 |
| [46682406399](https://github.com/forwaryan/voiceport/actions/runs/46682406399/attempts/1) | 142767078883 | `1601ae5` | 6 | 291 | 285 | 32 | 57 | 161 |
| [46677540609](https://github.com/forwaryan/voiceport/actions/runs/46677540609/attempts/1) | 142749469754 | `6980291` | 4 | 241 | 237 | 18 | 44 | 145 |
| [46656538051](https://github.com/forwaryan/voiceport/actions/runs/46656538051/attempts/1) | 142674428647 | `05fe8cb` | 4 | 236 | 232 | 23 | 46 | 129 |
| [46574614424](https://github.com/forwaryan/voiceport/actions/runs/46574614424/attempts/1) | 142393868937 | `4885181` | 3 | 247 | 244 | 18 | 48 | 148 |
| 中位数（范围） | | | 4 (3–6) | 241 (236–291) | 237 (232–285) | 23 (18–32) | 46 (44–57) | 145 (129–161) |

- 最新三份离线归档（15510988958、15507156230、15505205823）均以 3 个 worker 运行。Rust 组耗时 136.49 / 160.83 / 144.46 秒，测试编译 81 / 101 / 96 秒，47 条 Rust 测试 harness 汇总（含嵌套进程）报告的执行时长合计 23.95 / 27.67 / 20.11 秒，Clippy 18.87 / 16.41 / 16.52 秒。编译日志列出五个 workspace crate，依赖已复用，未出现 Cargo 文件锁等待。Streaming 19 个测试各次均不到 0.1 秒。真实 bundle 分片分别耗时 110.03 / 140.45 / 116.16 秒，是下一条最长路径。
- 五条均精确命中原 Rust 缓存，压缩体积 742,028,677 字节。以 46688914760 为例，下载进度从 0 到 100% 用时约 13 秒，`gtar`/`unzstd` 解压到恢复完成约 9.3 秒。热缓存免去了 Cargo 外部 crate 的重新编译，当前 checkout 的 workspace crate 每次仍重新编译。
- [45965476012 首次失败](https://github.com/forwaryan/voiceport/actions/runs/45965476012/attempts/1) 是 CI 调度器 teardown 测试 `test_timeout_cleans_owned_group_and_does_not_kill_other_group` 的 `os.killpg(group, 0)` 返回 `EPERM`，离线步骤以 1 退出。[同 SHA 第二次](https://github.com/forwaryan/voiceport/actions/runs/45965476012/attempts/2) 通过。两条结果独立保留。

选择先验证 macOS CI 的 `dev`/`test` profile 使用 `line-tables-only`。这减少 Rust 编译产生的变量和类型调试信息，保留文件/行号、默认调试断言与测试配置。正式 release profile 产物仍供应两组真实打包检查。对照用相同产品树上的全量 PR 运行，并按实际 cache 命中类型和 runner image 解释用时。

### 同一产品树的 PR 对照

[PR #110](https://github.com/forwaryan/voiceport/pull/110) 的对照和候选均以 `c29ad7c18a633edc47c221700fa68bea25c28a30` 为 base，实际 merge checkout 的第二个父提交为表中 head。两棵 checkout 树仅有 `.github/workflows/ci.yml` 的 job 环境差异。runner image 和 Rust、Node 版本与上述固定诊断运行相同。排队为 `job.started_at - attempt.created_at`，作业为 `job.completed_at - job.started_at`。使用 `/attempts/N` 的独立创建时间计算每次的等待。

| PR 阶段 | Run / attempt | 作业 ID | head | 实际 checkout | 缓存 |
| --- | --- | --- | --- | --- | --- |
| 对照 | [46698151741 / 1](https://github.com/forwaryan/voiceport/actions/runs/46698151741/attempts/1) | 142823830250 | `57bad9a9b911a1d1cdacdc7c2c55f0c5bbeb6184` | `f3e72dbb443e92aaff868014b17f399401ce9c9c` | 精确命中，742,028,677 B |
| 候选首轮 | [46699112346 / 1](https://github.com/forwaryan/voiceport/actions/runs/46699112346/attempts/1) | 142827311588 | `51411868a702c231c9043783ba006c1313d06fc6` | `4d98a4e8bf52a0c29fea45745953824b88018dd1` | 未命中，新存 440,707,890 B |
| 候选热缓存 | [46699112346 / 2](https://github.com/forwaryan/voiceport/actions/runs/46699112346/attempts/2) | 142831350924 | `51411868a702c231c9043783ba006c1313d06fc6` | `4d98a4e8bf52a0c29fea45745953824b88018dd1` | 精确命中，440,707,890 B |

| PR 阶段 | 排队 | 创建至作业完成 | 作业 | 缓存步骤 / 保存步骤 | Release 构建 | 离线检查 | Rust 测试编译 | Clippy | Rust 组 | 真实 bundle / 边界 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 对照 | 9 | 207 | 198 | 14 / 0 | 37 | 120 | 72 | 14.24 | 119.43 | 91.50 / 46.24 |
| 候选首轮 | 8 | 284 | 276 | 1 / 13 | 83 | 154 | 91 | 37.27 | 153.29 | 64.08 / 34.74 |
| 候选热缓存 | 5 | 191 | 186 | 12 / 0 | 39 | 111 | 62 | 17.73 | 110.38 | 87.35 / 49.05 |

热缓存初测中，作业缩短 12 秒（6.1%，3.30 → 3.10 runner 分钟），创建至完成缩短 16 秒，Rust 测试编译缩短 10 秒，Clippy 增加约 3.5 秒。每种缓存状态各一个样本，中位数和范围均为表中单次读数。历史主线样本用于说明波动幅度，合入后的 main 尚无候选实测。主线前移后，用一次已通过运行的同 checkout 复跑取得热缓存样本。

候选新建包含调试信息设置的缓存键。首轮冷缓存 release 编译了 149 个外部 crate 条目，Rust 组的 test/Clippy 编译了 151 个。两个热缓存运行在这两个阶段均为 0。热缓存压缩档案缩小 301,320,787 字节（40.6%），`gtar` 解压阶段约从 7.6 秒降为 4.3 秒，下载约 5.5 和 5.7 秒。首轮冷缓存相对热对照的作业增加 78 秒。这个新档案属于 PR scope，合入后的 main 需另观察新键的首次建立和后续命中。

三次 PR 运行的 release 构建、完整离线检查与证据上传均成功。逐项核对归档中的测试名称和结果，Rust 有 42 个 Cargo 测试目标，输出汇总含 562 项通过、7 项维持 ignored（含嵌套用例的输出），两组打包分别为 10 和 68 个相同用例，QQ Node 83 个，Python 的 scope、streaming、loop、hooks、QQ、CI runner 分别为 18、19、45、202、47、28 个。两组打包的 `selected_ids` 和 `executed_ids` 均吻合，八个离线检查均以 0 退出并确认进程清理。Rust 仍执行 `cargo test --workspace --all-targets --locked`、`cargo fmt --all -- --check` 和 `cargo clippy --workspace --all-targets --locked -- -D warnings`。三个 PR scope 步骤开启全量检查，随后 Cargo 和打包以离线模式执行。对照与候选的调度脚本、错误处理和真实 bundle 验证入口字节相同。

原始归档 ID 为 `15513249765`、`15515171877`、`15517301801`。复核时使用 GitHub API 的 `repos/forwaryan/voiceport/actions/runs/{run}/attempts/{attempt}`，其 `/jobs` 与 `/logs` 子路径，以及 `repos/forwaryan/voiceport/actions/artifacts/{id}/zip`。从该次 checkout 日志提取 merge SHA，再查询 `repos/forwaryan/voiceport/git/commits/{sha}` 核对 tree 与父提交。归档保留 `report.json`、两组打包报告、每组完整标准输出与错误输出。

## 复核 macOS 离线检查的关键路径

作业 [151135372595](https://github.com/forwaryan/voiceport/actions/runs/49131490561/job/151135372595)、[151137554993](https://github.com/forwaryan/voiceport/actions/runs/49132163278/job/151137554993)、[151139677409](https://github.com/forwaryan/voiceport/actions/runs/49132819595/job/151139677409) 和 [151143825389](https://github.com/forwaryan/voiceport/actions/runs/49134121002/job/151143825389) 命中相同依赖缓存，原 Rust 组仍耗时 113.95–213.88 秒。Cargo 的 `test` 行对应测试编译，`dev` 行对应严格 Clippy，签名与打包读取独立的 release 构建。三者各执行一次。不能拿其中一个 profile 的产物代替另一个，也不能把跨提交作业的耗时差算作本次提速。

- [完整检查](../scripts/ci_checks.py) 继续最多运行三组。`rust` 顺序执行全目标测试和 Clippy，`fmt-streaming` 在有空位时执行格式和离线 Streaming 检查。两组都要成功并确认清理。直接运行 `bash scripts/test_rust.sh` 仍按 test、fmt、Clippy、Streaming 的原顺序全部执行。
- [许可证检查](../scripts/license_materials.py) 每次重新读取当前锁定依赖。递归定位子目录与筛选普通文件共用一次目录枚举，不跟随目录链接，读取前重查文件类型，枚举失败即失败。材料清单仍按路径排序，并保留原有内容、摘要和字节数检查。
- 复测时固定产品源码、工具链、目标、features 和编译设置，用独立 target 交替运行。将空 target、只保留依赖的 target 和保留工作区产物的 target 分列。先核对完整测试目标与名称、原有 ignored、失败退出、清理和归档，再比较从 release 构建开始到所有离线组结束的墙钟时间。并行组耗时不能相加。另列失败和中断样本。

在 macOS arm64、Python 3.12.13 上交替运行四对，枚举同一批 7,883 个源文件的中位耗时从 0.493 秒降至 0.146 秒。无插桩的完整清单生成从 1.251 秒（1.238–1.270）降至 1.201 秒（1.078–1.218）。另做三对调用计数，每次 `scandir` 从 2,746 次降至 1,376 次，`open` 均为 8,054 次。162 个包、971 份材料生成的清单与仓库文件逐字节一致。以上是本机子项，托管作业使用 Python 3.15，需按实际归档另计。

[Cargo 的结论作业](https://github.com/rust-lang/cargo/blob/c1be0eb0fd471d2d96a8fec8afa5c32d85005aff/.github/workflows/main.yml#L21-L58) 逐项检查依赖结果，VoicePort 在本机调度器汇总所有已登记组。参考 [Tokio 按配置运行测试](https://github.com/tokio-rs/tokio/blob/c0187b1b035d88c25f42d1fc3e60011791ad8196/.github/workflows/ci.yml#L59-L123) 时，保留原 Cargo 入口和依赖缓存。这里没有引入新的测试执行器。

## 后续是否仍可能变慢

仍有可能。工具链/依赖变化会正常触发冷缓存；GitHub runner 的 CPU、磁盘和排队存在波动；测试和打包资源增长也会增加执行时间。缓存下载、解压、保存的成本如果超过省下的编译时间，缓存方案本身就需要重新评估。

本次措施降低重复工作的成本，并使原因可见，不能承诺永久不变慢。若后续构建开始读取 README 或图库文件，须同时收紧快速路径并添加反例；无法证实范围时继续回退到完整检查。后续提速应继续依据步骤耗时和实际输入关系，不能通过跳过需要的检查获得漂亮数字。
