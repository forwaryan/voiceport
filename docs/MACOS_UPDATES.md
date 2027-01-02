# macOS 更新与权限身份

日常使用固定的 `~/Applications/VoicePort.app`，bundle ID 始终为 `io.github.forwaryan.voiceport`。版本号可以变化；应用名称、安装位置和代码签名身份不应随一次调试构建改变。`dist/` 中的独立包只作构建产物，避免从多个预览包交替启动日常应用。

## 安装 GitHub 下载版

适用于 macOS 13 或更新版本的 Apple 芯片 Mac。需要 Git 和 Python 3.11+。从 [GitHub 最新发行页](https://github.com/forwaryan/voiceport/releases/latest) 下载同一版本的 macOS arm64 ZIP、`INSTALL.zh-CN.md` 和 `SHA256SUMS.txt`，放在一个新的空目录。若已安装，先保存听写结果并正常退出 VoicePort。

在终端进入下载目录，把示例里的标签和 ZIP 文件名换成下载时发行页上显示的值。校验清单中两项都显示 `OK` 后，才解压和验签。

```sh
release_tag='v0.3.28'
zip_name='VoicePort-v0.3.28-macos-arm64.zip'
shasum -a 256 -c SHA256SUMS.txt &&
  work_dir="$(mktemp -d /private/tmp/voiceport-download.XXXXXXXX)" &&
  ditto -x -k "$zip_name" "$work_dir" &&
  app="$work_dir/VoicePort.app" &&
  codesign --verify --deep --strict "$app" &&
  codesign -dv --verbose=4 "$app"
```

确认验签通过，且输出含 `Identifier=io.github.forwaryan.voiceport`。使用 VoicePort Local Signing 的开发预览应显示 `Authority=VoicePort Local Signing`，这类发行未经 Apple 公证。

安装器在发行标签对应的源码中。核对签名后，在同一终端执行以下命令。安装器的第一个参数是刚解压的 `VoicePort.app`。如果你原先装在其他位置，把 `destination` 改为原安装路径。

```sh
destination="$HOME/Applications/VoicePort.app"
git clone --depth 1 --single-branch --branch "$release_tag" \
  https://github.com/forwaryan/voiceport.git "$work_dir/source" &&
  python3 -I "$work_dir/source/scripts/install_app.py" "$app" \
    --destination "$destination" &&
  open "$destination"
```

## 为什么更新后可能要重新授权

macOS 通过代码签名要求（designated requirement，DR）识别程序是否属于同一个应用。Apple TN2206 说明，新版本应该满足旧版本的 DR。固定 bundle ID 或目录名称本身不能证明签名身份连续。

未配置持久身份时使用的 ad-hoc 签名不使用持久证书，DR 可能绑定会随构建改变的代码哈希。系统设置中的开关即使显示开启，实际运行进程也可能未获辅助功能权限。更换签名证书、在本地构建与正式发行版之间切换，也可能需要重新授权。不能以固定路径或签名检查通过承诺所有系统版本永久免授权。

## 使用固定签名身份打包

先在本机查看可用证书的公开元数据：

```sh
security find-identity -v -p codesigning
```

正式分发应使用 Apple Developer 账号的 Developer ID Application 身份，保持 Team ID、bundle ID 和签名要求连续，并按 Apple 流程配置 hardened runtime 和公证。选定身份后长期复用，不要每次创建新证书。Apple Development 可用于本机开发，但不能替代正式分发流程。私钥保留在 Keychain，不放入源码、环境配置文件或 GitHub；本脚本的证书签名支持本身不等于已公证的发行包。

```sh
VOICEPORT_CODESIGN_IDENTITY='证书指纹' \
VOICEPORT_APP_DIRECTORY="$PWD/dist/release/VoicePort.app" \
bash scripts/package_app.sh
```

已有 release 编译结果时加 `--skip-build`。为了让后续打包默认复用同一身份，可以在获得可用证书后，将公开 SHA1 指纹保存为当前用户固定路径 `~/.config/voiceport/signing.json` 的普通 JSON 文件（路径及父目录不能是符号链接）：

```json
{"schema_version": 1, "identity": "0123456789ABCDEF0123456789ABCDEF01234567"}
```

上面的指纹仅为格式示例，须替换成 `security find-identity -v -p codesigning` 列出的真实 40 位十六进制 SHA1。文件只接受 `schema_version` 和 `identity` 两个字段，不存放私钥、密码或可执行配置。脚本只读取此固定用户路径，不执行或 source 配置，也不写入实际配置或 Keychain。

`VOICEPORT_CODESIGN_IDENTITY` 显式选择优先于保存的身份；环境变量支持 SHA1 指纹或完整且唯一的证书名称，最终传给 `codesign` 的是核验后的指纹。无显式选择时读取保存的指纹。打包在编译或暂存前通过 `security find-identity -v -p codesigning` 核验所选身份；不可用、名称不唯一或查询失败都会中止，不会降级。保存配置无效、无法读取或含符号链接时，即使有环境变量覆盖也会明确失败，须先修正配置。已保存身份时拒绝显式 `VOICEPORT_CODESIGN_IDENTITY=-`，避免意外切回 ad-hoc 导致权限身份变化。

只有没有保存配置、也没有选择证书时，才保留本地 ad-hoc 构建行为并明确警告权限可能需要重授；此时也可显式选择 `-`。固定签名身份用于保持后续更新的身份连续性，不保证所有 macOS 版本永远无需重新授权。这里不自动生成或信任自签名证书、更改 Keychain 搜索列表或修改 TCC 数据库；自签名不能替代上述正式发行流程。

## 本机签名预览

[本机预览入口](PACKAGING.md#local-certificate-signed-preview) 使用已有证书的固定指纹。它仅在原生身份枚举和该指纹的签名调用中使用显式登录 HOME。冷构建前先签一份一次性 Mach-O，再验证其严格签名与叶证书。枚举、签名或验签失败时，查看私有 `preview.json` 对应阶段及原始日志。若 macOS 要求人工授权，待有权限的操作者确认后，再从新目录运行。

本机预览的公证状态为 `not_performed`，Gatekeeper 可能拦截。以 `preview.json` 的 `ready` 状态及同一回执中三件附件的 SHA-256 复验作为交付条件。已有安装还须检查签名要求连续性。隔离升级和回退使用旧 ZIP 对应的明确提交或 tag 编译 updater 测试，候选生成过程无需调用日常 App。

## 成熟项目的实际做法

以下按固定提交核对，区分开发包、CI 产物与正式发布：

| 项目 | 已核对的实现 | 对本项目的启示 |
| --- | --- | --- |
| [AltTab 正式 CI](https://github.com/lwouis/alt-tab-macos/blob/ec4f94a8b98a5b9df152af64f74aa4f9f811dd18/scripts/codesign/setup_ci_master.sh) / [公证打包](https://github.com/lwouis/alt-tab-macos/blob/ec4f94a8b98a5b9df152af64f74aa4f9f811dd18/scripts/package_and_notarize_release.sh) | 从受保护配置导入证书，公证必须得到 Accepted，再 staple；[本机 setup](https://github.com/lwouis/alt-tab-macos/blob/ec4f94a8b98a5b9df152af64f74aa4f9f811dd18/scripts/codesign/setup_local.sh) 单独生成自签名证书 | 本机开发签名与正式发布分开；不能从开发脚本推断发行包身份 |
| [VS Code 签名](https://github.com/microsoft/vscode/blob/d53b9e1def17b1919021ee08c87a5b9453207fe2/build/darwin/sign.ts) / [发布公证](https://github.com/microsoft/vscode/blob/d53b9e1def17b1919021ee08c87a5b9453207fe2/build/azure-pipelines/darwin/codesign.ts) | 从构建配置读取签名身份与专用 Keychain，启用 hardened runtime，发布执行签名和公证 | 使用明确身份与受保护凭据；证书不可用时中止发布 |
| [GitHub CLI 发布说明](https://github.com/cli/cli/blob/3d5a9e355a837f2f5ee78d7484c118cc1342ad1a/docs/release-process-deep-dive.md#signing) | production 导入 Developer ID Application，使用 `--timestamp --options=runtime`，通过 Keychain profile 调用 notarytool | 正式发布需要开发者证书和独立公证资格；GitHub 托管代码不会自动提供 Apple 签名 |
| [Rectangle 项目设置](https://github.com/rxhanson/Rectangle/blob/875182d2690e4b8fdf485467b31a3233d630581f/Rectangle.xcodeproj/project.pbxproj) / [公开构建 CI](https://github.com/rxhanson/Rectangle/blob/875182d2690e4b8fdf485467b31a3233d630581f/.github/workflows/build.yml) | 固定 Team ID，开发/正式 bundle ID 分开，Release 启用 hardened runtime，使用 Sparkle；公开 CI 显式 ad-hoc | CI 构建成功不等于正式发行；自动更新框架与 TCC 身份连续是不同层次 |

VoicePort 的推荐流程是：取得可用的 Developer ID Application 身份并固定 Team ID/bundle ID，保存公开指纹，构建时复用身份；正式发行还要启用 hardened runtime、时间戳、公证及 staple，验收后再分发。首次从 ad-hoc 迁移只做一次正常系统授权；后续每个包继续满足已安装版本的 DR，并以实际运行进程核验权限。公证解决 Gatekeeper 分发检查，不代替用户授予辅助功能、麦克风或语音识别权限。

**当前实现范围：** `package_app.sh --distribution` 已支持 Developer ID、hardened runtime 和安全时间戳，`release_macos.py` 管理公证、staple、Gatekeeper 与最终 ZIP；`install_app.py` 验证更新签名连续性。没有真实证书时不能把本地包称为已正式签名或已实现跨更新保留权限。证书续期也应核验 DR 连续性，不能仅因 SHA1 改变就断言必须重新授权。

## 正式发布与首次配置

需要 Apple Developer Program 成员资格、Keychain 中包含私钥的 Developer ID Application 证书，以及 Apple 公证凭据。GitHub 仓库、免费构建额度或普通 Apple ID 不会自动提供这些资格。由有权限的团队成员在 [Apple 开发者账户](https://developer.apple.com/account/)中创建或管理证书；不要将私钥、密码、`.p12` 或 `.p8` 发进聊天或提交到 Git。当前脚本不会创建开发者账号、购买资格、导出私钥或修改本机信任。

选择该证书的真实 SHA1，并按上文保存 `signing.json`。将证书所属团队的 10 位标识设为 `VOICEPORT_TEAM_ID`。发行入口 `prepare` 会调用打包脚本并核验 Developer ID Application 身份。

GUI 与 CLI 均带 hardened runtime 和安全时间戳。主程序带 `audio-input` 与 `disable-library-validation` 两项 entitlement，CLI 只带 `disable-library-validation`。该项允许本地模型后端加载另行安装、签名身份不同的 sherpa/ONNX 动态库；仍复用引擎路径、版本和架构检查。CLI 本地文件转写不用麦克风权限。两者都不启用 JIT、调试或不受限可执行内存。依据：[Apple hardened runtime](https://developer.apple.com/documentation/xcode/configuring-the-hardened-runtime)、[audio-input](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.device.audio-input)、[library validation](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.cs.disable-library-validation)。这些 entitlement 不自动授予 TCC 权限。

从已确认的远端 `main` 提交的干净工作区打包。构建前记录 `git rev-parse HEAD` 并核对实际提交；与预览的 `preview.json` 不同，正式发行的 `release.json` 记录版本、签名和归档摘要，不记录源码提交。使用一个尚不存在的输出目录。首次在本机交互运行 `xcrun notarytool store-credentials voiceport-notary`，按提示输入凭据。后续复用该 Keychain profile。

```sh
python3 -I scripts/release_macos.py prepare dist/release-run --team-id "$VOICEPORT_TEAM_ID"
python3 -I scripts/release_macos.py submit dist/release-run --notary-profile voiceport-notary
```

`prepare` 只构建/签名并生成提交候选；代码签名的安全时间戳会访问 Apple，尚不会上传 App 公证。`submit` 将该候选提交 Apple，记录原始回执与 submission UUID，再等待 Accepted，执行 staple、票据校验和 Gatekeeper assessment。全部通过后才生成 `VoicePort-macos-arm64.zip` 与带 SHA256 的 `release.json`，供人工检查及分发。`notarization-upload.zip` 是恢复候选，不能当成已验收发行包。流程不会安装、退出或启动日常 App，也不录音、不上传音频或触发输入。

中断后从原目录按已保存 ID 恢复，不重新提交：

```sh
python3 -I scripts/release_macos.py resume dist/release-run \
  --notary-profile voiceport-notary
```

每次命令调用前将意图 fsync 到 `journal.jsonl`，随后保存独立结果。已有 submit intent 会阻止再次上传；`resume` 可从成功上传的原始回执恢复 UUID，包括回执已保存但 completed 事件尚未写入的中断。如果上传回执确实未知且无 UUID，先核查原 journal 和 Apple 公证历史，不能新建目录盲目重发。遗留 `.release-lock` 表示需确认原进程已退出和所有未知副作用；脚本不自动删除锁或接管仍运行流程。公证未 Accepted、文件变化、票据校验或 Gatekeeper 失败均不会产生可分发 ZIP。

## GitHub 手动发布构建

[Signed macOS package](../.github/workflows/macos-release.yml) 只允许在 `main` 手动触发，使用独立 `macos-release` environment；应在 GitHub 设置中为该 environment 配置 required reviewers 和 main 部署限制。用实际运行的 `Check out main` 步骤日志核对检出 SHA，并将该 run 与产物回执关联。工作流不在 PR 中读取签名凭据，不自动创建公开 Release。当前工作流文件不代表这些仓库设置或 secrets 已经配置。

在该 environment 中配置：

| 类型 | 名称 | 内容 |
| --- | --- | --- |
| Variable | `APPLE_TEAM_ID` | 真实 10 位团队标识 |
| Variable | `MACOS_SIGNING_IDENTITY` | Developer ID Application 的 40 位 SHA1 |
| Secret | `MACOS_CERTIFICATE_P12_BASE64` | 通过团队正常流程准备的证书及私钥导出，base64 编码 |
| Secret | `MACOS_CERTIFICATE_PASSWORD` | 导出文件密码 |
| Secret | `APPSTORE_CONNECT_PRIVATE_KEY` | Apple 公证 API 的 `.p8` 内容 |
| Secret | `APPSTORE_CONNECT_KEY_ID` / `APPSTORE_CONNECT_ISSUER_ID` | 该 API key 的标识与 issuer |

这些值仅在 GitHub secrets UI/团队已有凭据管理流程中设置，不能写入源码。CI 在导入凭据前构建并验证产品；在临时 Keychain 导入证书、保存公证 profile，随后移除明文临时文件，always 步骤清理 Keychain。签名身份必须匹配预期指纹与 Team ID，缺失不降级。正式产物 artifact 只含已验收 ZIP 和 `release.json`。

失败时另保存公证回执，以及清楚标注不可分发的原始提交候选。不要直接 Re-run jobs：工作流会拒绝同一 run 的重跑，避免对未知提交重复上传。恢复时将原始候选与 receipts 下载到新的独立目录，先以团队预期 Team ID 核验包；用 `ditto -x -k notarization-upload.zip 恢复目录` 还原 `VoicePort.app`、保留原 prepared/journal/receipts，并运行 `resume`。CI 的临时 Keychain 不可恢复，需要在本机配置自己的公证 profile。没有已确认 UUID 时仍按上文核对 Apple 历史，不自动重交。首次运行还需实际验证 GitHub runner 为 arm64、证书链和公证资格；本地模拟测试不能证明真实 Apple/CI 发布成功。

## 核验最终 ZIP 和附件

发布方把最终 ZIP 和明确要交付的附件放入新目录。下面以签名发布工作流的 ZIP 和现有 `release.json` 为例：

```sh
python3 -I scripts/macos_artifacts.py manifest /absolute/attachments \
  --archive VoicePort-macos-arm64.zip --attachment release.json
```

保存输出的 `manifest_sha256` 到可信的构建回执或独立审核记录。校验方从该记录读取摘要、预期版本、构建号和签名身份，对实际下载或拟发布的目录执行：

```sh
python3 -I scripts/macos_artifacts.py verify /absolute/attachments \
  --manifest-sha256 "$EXPECTED_MANIFEST_SHA256" \
  --version "$EXPECTED_VERSION" --build "$EXPECTED_BUILD" \
  --signature distribution --team-id "$EXPECTED_TEAM_ID"
```

逐项核对清单与实际附件名称、大小和 SHA-256，拒绝多余或缺失条目。随后在临时目录检查最终 ZIP 的唯一 App 根、成员路径和类型、包结构、版本和构建号、arm64 GUI/CLI、代码签名及预期身份。两个可执行文件在 ZIP 中记录的 Unix 权限都须为 `0755`。App 树中记录了 Unix 权限的目录须允许所有者列出内容和遍历。解包在写完子项后应用目录权限，再检查包结构和签名。只接受对应到 App 成员的 `ditto` AppleDouble 条目，解包时跳过这些元数据。退出 0 时以 JSON 输出已核对的附件、版本、构建号和签名类型。独立校验阶段不创建签名、不启动或安装 App。公证票据、Gatekeeper、公开发布资产读回和隐私扫描继续按正式流程检查。

已知使用旧签名策略的正式包（build 24 及更早）在核对可信清单摘要、预期版本和构建号时，可加 `--legacy-distribution-cli`，要求 CLI 权利集为空。当前策略默认要求 CLI 仅有 `disable-library-validation`，不会因版本或验证失败自动切换。`prepare` 生成新版候选凭据，`submit` 和 `resume` 按原凭据 schema 区分旧候选（1）和新候选（2），并核对原归档和可执行文件摘要。

开发预览改用 `--signature preview --certificate-sha1 "$EXPECTED_CERTIFICATE_SHA1"`，同时核对 App 和 CLI 的固定签名证书。校验隔离测试包或合成夹具时使用 `--signature test`，核对测试专用 App/CLI 身份与 ad-hoc 签名。构建及使用方式见[隔离测试 ZIP](PACKAGING.md#isolated-macos-test-zip)。

## 检查与安装更新

Mac 下载页和更新器共用仓库的 `releases/latest`。更新器只接受与发行标签对应的 `VoicePort-v<版本>-macos-arm64.zip` 或 `VoicePort-macos-arm64.zip`，两者同时存在时拒绝安装。[Linux 本地听写](LINUX.md) 从源码独立运行。仅发布 Linux 包的发行若成为最新正式版，会使 Mac 用户找不到更新包。

从 VoicePort 右键菜单的更新项或工作台侧栏的「软件更新」进入更新页，手动点击「检查更新」查询发行信息。查询成功后显示当前版本与 GitHub 最新发行版本，并区分发现更新、两者相同、本机版本较新和发行包不可用。查询失败时可在页面查看原因。只有已经核对的发行标签才会作为最新版本显示。

「自动检查更新」默认关闭。在「软件更新」页可选每 1、6、12 或 24 小时检查一次。已有设置保留开关，未设置间隔时沿用 12 小时。关闭时也可以先保存间隔。开启会安排一次检查，已在检查时沿用当前这次。修改间隔立即按最近一次已发起的检查重算下次时间。启用了自动检查的应用启动后约 15 秒安排首查。休眠时间计入间隔，唤醒时已到期只查一次。检查失败也等待当前间隔，手动检查可随时发起，但不会与正在进行的检查或下载重叠。

开启自动检查时，右键点击菜单栏 VoicePort 图标可看到「发现新版 v… · 下载并重启」。只有当前查到且支持应用内安装的候选才显示该项。查询到同一版本只保留一个菜单项。检查中、查找失败、下载或校验中、关闭自动检查或不再有新版时会撤下该项。已打开的菜单会撤销失效的操作，下次打开时显示最新候选。后台检查只查询发行信息。

点菜单里的「下载并重启」会开始下载并打开「软件更新」。校验通过且可以安全退出时，VoicePort 会自动安装并重启。可在页面查看进度，选择「取消自动安装」保留本次下载。发现新版或校验完成后，也可以在该页选择「重新检查」。重新查询成功会按新结果刷新并清理旧暂存包。查询失败时，缓存版本标为「上次已知」。

快捷面板在「打开完整界面」旁用小标提示「有新版」「检查中」「下载中」「校验中」「可安装」等状态。点击小标或用 Tab 聚焦后按空格，打开软件更新页。通常空闲或已是最新版时，小标会收起。检查或下载失败可通过小标进入详情，查看原因及可用的重试操作。

在更新页点击一次「下载并重启」，即可开始下载、校验和暂存。校验通过且可以安全退出时，VoicePort 会自动安装，由更新助手从原安装位置打开新版。再次打开菜单或更新页会读到同一次下载的最新进度。下载、校验或等待重启期间都可以选择「取消自动安装」。下载和校验仍会继续，准备好后可手动选择「安装并重启」。重新检查也会撤销已验包的自动安装。

公开下载先使用该仓库的 GitHub 发行链接。连接上限为 10 秒，等待响应或新数据的上限为 20 秒。收到完整包体前遇到临时域名解析失败、网络不可用、超时或连接重置等网络故障，应用丢弃残包，用同一客户端和同一资产 ID 在 `api.github.com` 上匿名重新下载一次。两次合计最多 10 分钟。每次最多跳转三次，目标限 HTTPS 443 端口的 `release-assets.githubusercontent.com` 或 `objects.githubusercontent.com`。恢复时不切换代理，也不拼接部分内容。

通过 GitHub CLI 获取发行信息时，仍使用该 CLI 下载同一资产。包体未收齐、进程仍在运行且连续 20 秒没有新数据时，应用结束并回收原进程，再从头尝试一次。应用按每次读到新字节的时刻计算空闲时限和下载速度。即使进度显示一次更新了多段数据，应用仍逐段检查间隔。中途已经超时，后续到达的数据不会消除这次超时。处理延迟和关闭标准输出都不会延长时限。收齐预期字节后，应用在剩余总时限内等待输出结束和进程正常退出，不再重取。两次共用 60 秒总时限。CLI 报错退出或正常退出但包体截短时均不重试。

只要持续收到新数据，下载就能在总时限内继续。TLS 握手被拒、HTTP 请求被拒、响应格式异常、正常关闭时内容截断、包大小不符、摘要或签名校验失败时均停止，不自动重试。每次点击最多产生两次下载尝试，只有完整下载并通过全部校验的包才能交给安装助手。

应用检查固定 GitHub 仓库的正式发行。按 `HTTPS_PROXY`、`https_proxy`、`ALL_PROXY`、`all_proxy` 的顺序选取第一个非空值。没有显式代理时，使用 macOS 手动配置的 HTTPS 代理，由系统按目标主机判断排除项。公开请求分别检查发行 API、下载地址和允许的跳转主机。`gh` 使用 API 和资产主机的排除结果。两条路径都按 `NO_PROXY`、`no_proxy` 的顺序选取第一个非空值，在固定的 HTTPS 目标上统一计算绕过名单。逗号分隔的域名忽略大小写，匹配自身及子域名。前导点或 `*.` 仅匹配子域名，单独的 `*` 匹配全部目标。指定端口时仅 `:443` 生效。应用只向 `gh` 传递匹配的 API 和资产主机名。每次检查或下载开始时读取配置。应用不会把听写专用的 `VOICEPORT_HTTPS_PROXY` 用于更新。

公开查询的连接上限为 10 秒，等待响应或新数据的上限为 20 秒。遇到临时连接故障或超时时，应用在同一次检查内用同一客户端重新请求一次。两次共用 60 秒，丢弃第一次收到的部分数据。TLS 或代理拒绝、HTTP 错误和解析失败不重试。CLI 和页面都只显示这次检查的最终结果，自动检查仍按原间隔安排。

公开查询遇到限流或访问限制时，使用在常见固定位置找到的 GitHub CLI（`gh`）及其现有 GitHub 登录。查询和下载分别读取当前代理配置，向 `gh` 传递选定的 `HTTPS_PROXY` 和 `NO_PROXY` 绕过规则。若代理地址含凭据或无法用作 HTTP 或 HTTPS 代理，应用会提示配置错误并停止这次 `gh` 请求。私有发布需要已登录且有仓库权限的 `gh`。应用接受 `vX.Y.Z` 标签下明确上传的 `VoicePort-vX.Y.Z-macos-arm64.zip` 或签名发布脚本生成的 `VoicePort-macos-arm64.zip`，同一个发行只能有一个候选，且 GitHub 必须提供有效的资产 SHA-256。

系统 `/Applications/VoicePort.app` 也可检查版本，但必须手动安装。应用内安装只允许当前 OS 用户拥有的真实 `~/Applications/VoicePort.app`，不接受符号链接、其他用户可写的目录或自定义控制端点。主目录、`Applications`、应用包和私有暂存目录都要通过所有者、POSIX 模式和 macOS 扩展 ACL 检查。无 ACL 或仅有拒绝项的目录可通过 ACL 检查。存在授予项或无法读取 ACL 时，请按手动安装说明更新。下载后检查大小和 SHA-256，再验证包版本、构建号、系统兼容性和签名连续性。

验包完成后，VoicePort 会保留安装包和本次安装选择。如果仍有听写、文件转写、投递或其他任务在运行，或退出会丢失待保留的结果或录音，更新页会显示等待原因。任务结束、待保留结果处理完毕后，应用会自动安装并重启一次。

- 在应用里听写后，如果正文已完整投递，且本机「最近听写」已将本次正文标为可用并能完整读回，就无需再复制正文。应用会在一次独立的只读事务中核对历史清空标记、本轮记录 ID、原始可用标记、投递回执和完整正文，长文也逐字核对。即使普通历史页能从正文恢复可读状态，原始标记冲突时更新仍会等待。仅提交但尚未确认、写入未完成、历史已被任一进程清空、正文缺失或无法核对时，请在「听写结果」复制并保存本次原文或正文。若另有文字处理前的原始转写，请先把正文粘贴到要保存的位置，再打开「查看识别原文」并复制。复制失败、复制另一轮听写或编辑过的副本时，当前原文继续保留。需要重试的录音继续等待处理。
- 在文件转写页导出结果，也可用原操作编号运行 `voiceport file export` 保存。批量导出后，仍有写入失败的结果时，更新会继续等待。查看文件结果和取消导出都会保留原有的等待状态。
- 命令行听写可用原操作编号重复运行 `voiceport dictation result ID`。读取结果后请在调用方保存，再取消自动安装并明确确认手动安装。

若要自行决定何时重启，可以取消自动安装。更新包已就绪时，点一次「安装并重启」即可安装。若此时任务仍在运行，应用会等待，并在任务结束、待保留内容处理完毕后自动接续。等待期间仍可取消自动安装。若点击时已有退出会丢失的内容，确认框会提示保存，按内容提供「查看听写」或「查看文件转写」入口。只有确定可以舍弃这些内容时才选择「放弃并安装」。确认后应用再次检查任务和保留内容。选择稍后、查看结果或未能启动更新助手时，可以重试安装或重新检查。

等待时请保持 VoicePort 运行。可以关闭工作台。自行退出应用后，这次安装意图失效。再次启动时，即使磁盘仍有暂存包，也需要重新检查并主动发起更新。

更新助手等待正常退出，复核实际用于交换的两个目录，再原子替换并核对新版是否启动。只有控制端点可证明空闲时才回退，回退前也会复核这两个目录。若无法确认启动的结果或控制端点归属，则保留两个包，不重试不确定的动作。

从出现「目前不能重启」的旧本地 `0.3.13` 迁移时，请先保存需要保留的文字。如果还需要失败录音的转写，可在旧应用内明确选择重试。重试可能再次上传录音。等任务结束并确认可以舍弃剩余内容后，再正常退出。在同一路径用下方手动安装器安装签名连续的已校验新版。对于仍处于 `ready` 或 `failed` 的旧应用，`--quit-idle` 会拒绝替换。系统目录安装还应先确认所有用户均已退出 VoicePort。若启动或回退受旧 socket 阻塞，请先由该用户确认没有实例仍在使用，再按 [CLI 的控制端点说明](CLI.md) 处理。

### 在工作台查看软件更新

打开工作台的「软件更新」，可查看当前版本、最近查到的发行版本和更新状态。状态下方只显示当前可用的操作，每个操作的位置固定。Tab 从左向右浏览可用按钮。操作结束且该按钮收起时，键盘焦点回到工作台侧栏。

重新检查期间或失败后，已有发行版本标为「上次已知」。页面显示本次检查失败的原因。查询发行信息失败时，仍可下载上次查到的更新。如果安装位置无效，页面会收起下载和重试按钮。恢复安装位置后请重新检查。已有的下载失败原因和已校验的暂存包会在刷新失败时保留。

页面和菜单使用同一次检查与下载。切换页面或关闭工作台后再打开，会读到仍在运行的更新进度。

连接时，页面显示发行信息中的包大小。下载时显示已收字节数和可用速度，例如「下载中 42% · 1.8 MB/s」。总量可信时同时显示百分比和进度条。两秒没有收到新数据时显示等待提示并隐藏旧速度。收齐预期字节后，若仍在等传输确认，进度保持 `99%` 并显示「已收齐，等待传输确认…」。确认传输成功并开始验包后才显示 `100%` 和「正在校验并暂存」。

自动重试时，页面显示「正在从头重新下载」，进度和速度从零重新计算。取消自动安装的选择对第二次尝试仍有效。下载或校验失败时，页面保留原因和最后一次收到数据时的字节数。后台检查会等到用户手动操作或重启应用后再恢复。若网络或代理暂时不可用，恢复后可选「重试并重启」，从零开始下载、校验并尝试安装同一候选。若校验失败，请「重新检查」获取新的发行信息，或打开发布页查看手动安装说明。

### 在命令行查询更新

运行 `voiceport --json app capabilities` 检查当前 App 是否公布 `app_update`，然后用同一控制端点执行 `voiceport --json app update status`。这是进程内快照，包含当前版本、最近一次验证的发行版本、检查结果和当前操作编号。新查询正在运行或失败时，如果仍有上次已知版本，`latest_version_stale` 为 `true`。启动后尚无成功查询时，`latest_version` 为 `null`。快照随 App 退出清除。

需要重新查询时，明确执行一次 `voiceport --json app update check`，随后用 `app update status` 查看结果。退出码 0 表示请求已接收或快照已读取，上次查询结论见 `last_check_state`。下载或验包失败时，`state` 为 `download_failed`，`reason` 给出本次失败原因，`last_check_state` 仍单独反映版本查询结果。忙碌时检查请求返回退出码 4，并带有当前快照。两条命令与 App 的软件更新页共用状态。`app capabilities` 的 `app_open_workbench` 含 `updates` 时，可用 `voiceport app open updates` 直达。该命令只打开页面。可在页面内确认下载和安装，重启前 App 会检查任务与待保留结果。完整字段见 [CLI 命令参考](../skills/voiceport/references/cli.md#app-commands-macos)。

`app update auto-check` 读取 `data.automatic_checks`，其中 `enabled` 是开关，`interval_hours` 是保存的间隔。`app update auto-check on|off` 改开关，`app update auto-check interval HOURS` 改间隔并读回，`HOURS` 接受 `1`、`6`、`12` 或 `24`。无效间隔返回退出码 2。不支持写入设置的安装或测试实例返回 7，应用正在退出时返回 4。`app update plan` 返回可信候选的 `check_id`，或已暂存下载的 `download_id` 和当前重启阻塞原因。`app update download CHECK_ID` 仅下载、校验和暂存。下载回执指向同一实例的签名与路径检查流程。

保存需要保留的听写、录音和文件结果后，用 `app update install DOWNLOAD_ID --confirm-restart` 安装仍处于就绪状态的同一份更新。若应用忙或仍有结果待处理，该次申请终止，请处理后重新确认。需要在原生界面放弃保留结果时，打开 `app open updates`。要取消某次 GUI 下载携带的自动安装授权，使用 `app update cancel-auto-install DOWNLOAD_ID`，回执中的 `auto_install_pending` 随即变为 `false`。收到 `restart_requested` 后，保留安装 Trace ID 复查实际重启。

### 用 Trace ID 复查一次更新操作

在「软件更新」页选中「检查 Trace ID」「下载 Trace ID」或「安装 Trace ID」旁的编号，按 `⌘C` 复制。也可以从 `voiceport --json app update status` 读取 `data.trace.trace_id` 和 `data.trace.operation`（`check`、`download`、`install`）。开始前 `trace` 为空，旧版可能没有该字段或只记录检查。忙碌时拒绝的重复请求保留当前编号。

**下载后准备手动安装时，先保存下载编号。** 退出后仍可执行 `voiceport --json app update trace TRACE_ID`。指定实例时，在 `app` 前加上原来的 `--socket ABSOLUTE_PATH`。如果 `data.install_ids` 有值，对其中每个编号再执行一次同样的命令。列表按保留的手动安装起点排序，可能包含多次「稍后」、交接失败或中断。每份 `data.events` 只属于所查编号，列表次序无法证明哪一次安装成功。

- 查询检查 ID 时，`data.download_ids` 列出保留的 `download_started.check_id` 指向该检查的下载。查询下载 ID 时，列表按 `retry_of` 给出直接重试。按日志顺序逐个查询这些 ID，继续检查下载和安装。只要关联起点仍在，原操作的事件轮转后也可能得到名单，此时 `start_retained` 为 `false` 且 `events` 可能为空。
- `started` 和 `checked` 记录版本检查。`download_started.check_id` 指向产生候选的检查，刷新失败时保留旧候选的来源。手动重试另取编号，`retry_of` 指向前一次下载。自动重试和自动安装沿用本次下载编号。
- 按 `transfer.attempt` 分开看每次尝试的 `route`、`received` 和 `total`。`attempt_started` 才表示本轮已经发起。`release` 转到 `asset_api` 或 `github_cli` 重取时，字节从零计，页面回显的上轮字节不计入本轮。`response_received` 或 `cli_started` 之后，`first_body` 标记首次读到有效数据。`last_progress_ms` 从本轮开始计到实际读取，`idle_ms` 表示观测时距该次进展的时长，缺少读数时为空。
- 已知总量且已收到部分数据时，页面刷新观察到两秒没有增长才记 `stalled`，再次增长记 `resumed`。这与传输超时分别计时。`body_complete` 只说明字节收齐，CLI 还要看 `cli_exited` 或 `cli_exit_failed`。以 `attempt_finished.outcome` 判断本轮结果。`received` 后看 `verification_started`、`digest_verified` 和 `ready`，依次表示开始验包、摘要相符和验包暂存完成。`failed.reason` 区分准备、传输、长度、摘要、暂存、解包、包预检和安装身份复核失败。
- 若 `attempt_finished.outcome` 为 `invalid_asset`，再看 `failed.reason`。完整归档响应声明的长度不符、读取时超出预期、HTTP 正常结束仍不足，或 CLI 成功退出后输出不足，均记为 `length`，传输即告失败，未进入验包。响应类型或范围不符、读取中断、超时和 CLI 非零退出仍记为 `transfer`，不能仅凭进度判断长度。等长但 SHA-256 不符时，先有 `received` 和 `verification_started`，再记 `verification`。
- `waiting_for_install` 表示等待安全退出。`auto_install_cancelled` 只撤销自动安装，`refresh` 表示是否由刷新触发。手动安装的 `install_started.download_id` 指回下载。`install_deferred` 表示选择稍后或先查看结果，`install_blocked` 表示未通过重启检查。`handoff`、`helper_started`、`shutdown.acknowledged`、`old_process_exited` 和 `replaced` 分别记录交接尝试、助手创建、正常退出确认、旧进程退出和应用包替换。
- `launch_requested` 和 `launch_uncertain` 记录启动请求的回执。只有 `restart_confirmed` 表示同一控制实例、安装路径、目标版本、新进程和替换包身份都已核对。兼容旧回复时，若端点信息缺失、不同或进程号无效，助手在 `update-result.txt` 中也只写未能确认，沿用原来的回退判断。`restart_unconfirmed` 或记录中断时，新版是否运行仍未知。`rollback_restored` 仅说明旧包已恢复。助手的 `helper_elapsed_ms` 从接续时起算，`elapsed_ms` 从交接前的末值继续，未计入进程间空档。

每个实例在应用数据目录 `~/Library/Application Support/VoicePort/diagnostics/<实例>/` 单独保留 `update.jsonl` 和上一批，各最多 64 KiB；普通实例为 `default/`，测试/验收实例分别为 `test/`、`acceptance/`，自定义 `--socket` 按规范化路径生成独立目录，互不覆盖。旧版本留在 `<socket>.update.jsonl` 的记录仍可离线读取，并会并入诊断页列表，新事件只写入应用数据目录。每次下载的常规 `progress` 每六秒至多一次，最多 100 条。停滞、恢复和后续等待合计最多 16 条，首次等待安装和尝试终态单独保留。记录只含随机编号、规范版本、时间、计数和固定分类。写入失败时更新继续，`data.trace.write_failed` 提示可能缺项。轮转、中断或清理会丢失记录。若只剩手动安装的反向关联，`start_retained` 为 `false`，`events` 可为空。缺少关联时不能据此排除安装尝试。工作台「系统 → 诊断记录」可查看最近更新、听写与操作 Trace 及错误，或打开日志位置；不区分类型时可用 `voiceport --json trace TRACE_ID` 离线读回。[离线排查指南](../skills/voiceport/references/operation-trace.md)

检查失败时 `checked.reason` 给出固定原因码：`network` 表示连接或网络失败（含 TLS/代理拒绝连接），`timeout` 表示请求或 GitHub CLI 超时，`http_status` 表示非成功 HTTP 状态或受限/限流响应，`parse` 表示响应、版本或资源解析/校验失败（不含传输层连接失败），`cli` 表示 GitHub CLI 不可用、鉴权或退出失败，`unknown` 表示本地条件或无法细分的失败。成功结果不写 `reason`；旧日志缺少该字段时仍可读取并按未知处理。

### 应用内更新失败后，是否需要手动恢复？

看到「VoicePort 更新未完成」时，记下弹窗里的暂存目录。更新助手在 `~/Applications/.voiceport-update-*/` 中交换 `VoicePort.app`，并尝试在同一目录写入 `update-result.txt`。**不要直接安装暂存包。** 换包前失败或回退成功后，暂存的可能是新版候选包。每次交接使用独立目录，不能按修改时间选一个当作备份。

1. 先核对运行状态。若 VoicePort 仍在运行，用已验证的 CLI 查询 `voiceport --json app status`，对照 `data.version`、`data.bundle_path`、`data.pid` 和 `data.socket` 确认实例。若要恢复，先保存结果并正常退出，确认 VoicePort、更新助手（`--apply-staged-update`）和手动安装器均已退出。助手释放安装锁后仍可能在写回执或显示弹窗。
2. 恢复前确认安装目录的 `flock` 和控制端点的启动锁均已释放，且目录中没有 `.voiceport-install.lock`。若标记仍在，按其中的 PID 核对原持有者及其退出情况。锁仍被占用、标记遗留、控制连接归属不明或无法确认进程状态时，停止操作，保留两包和记录。不要删除锁或归属不明的连接。参见 [CLI 控制端点说明](CLI.md)。
3. 对照本次 `update-result.txt` 和[安装 Trace](#用-trace-id-复查一次更新操作)。`replaced` 后仍可能发生 `rollback_restored`。回执可能缺失，Trace 也可能不完整。分别检查 `~/Applications/VoicePort.app` 和本次暂存目录中的 `VoicePort.app`，把两包的版本、构建号和签名身份与更新前的可信记录及本次候选的发布信息核对。可对每个包分别设置 `app` 为其完整路径，执行以下只读检查。

   ```sh
   plutil -p "$app/Contents/Info.plist"
   codesign --verify --deep --strict "$app" &&
     codesign -dv --verbose=4 "$app"
   ```

   核对 `CFBundleShortVersionString`、`CFBundleVersion`、`CFBundleIdentifier`、签名标识和预期证书身份。仅凭版本高低或验签通过无法认定哪个包是原来的安装。

- **安装位置仍是旧版**，且证据确认未换包或已回退时，无需重装。若旧版未运行，确认没有未决的启动请求后，从原位置打开旧版。
- **安装位置是新版，暂存的是旧版**，且已确认新版正常运行时，无需恢复。若已确认新版启动失败、助手未能回退，且两包身份、进程和锁均已核实，可按[安装到同一个位置](#安装到同一个位置)用 `scripts/install_app.py` 恢复。将已验证的旧包完整路径作为源，目标为原安装位置。保留默认签名连续性检查，安装成功后从原位置打开并复查版本。
- **无法确认**本次目录、包身份、启动结果或锁归属，或证据相互矛盾时，停止操作。保留现场，待核实后再决定。手动安装器拒绝替换时也应停止，不要用 `--allow-signing-change` 绕过检查。

## 安装到同一个位置

```sh
python3 -I scripts/install_app.py dist/release/VoicePort.app --quit-idle
open "$HOME/Applications/VoicePort.app"
"$HOME/Applications/VoicePort.app/Contents/MacOS/voiceport" --json app status
```

安装器验证 bundle 身份和完整签名，在目标目录旁暂存完整新包。默认拒绝替换仍运行的 App；`--quit-idle` 只允许正常退出 `state=idle` 且无待处理任务的实例，不强制杀进程。已完成的文字或失败录音可能仍保留在内存中；`ready`、`failed` 或未知状态均中止安装，先保存结果、处理录音，再由用户明确退出。旧包保存到同目录的 `.voiceport-backup-*/VoicePort.app`，替换失败则尝试恢复旧包。安装不会自动启动、录音、上传、清空听写或申请权限。

升级已有安装时，新包必须满足旧包的 DR；身份变化默认中止。首次从 ad-hoc 迁移到固定证书，或明确接受一次需要重新授权的本地 ad-hoc 更新时，可以显式传入 `--allow-signing-change`。它只允许这次文件替换，不授予任何系统权限，也不修改系统信任。后续正常更新应使用同一证书并省略该参数。

`--destination /Applications/VoicePort.app` 可选择系统应用目录，前提是当前用户有写权限；不使用 sudo 自动提权。选择后继续固定该目录。安装器不允许预览名称或符号链接目标，不覆盖已存在的安装锁。新版手动安装器和应用内更新都独占持有目录 `flock` 与 `.voiceport-install.lock`，从而兼容只使用其中一种的旧安装器。进程异常退出可能留下 marker；确认记录的原持有者已退出、无待处理的替换或恢复之前，不要移动它或再次安装。

最终以 Launch Services 启动后 App 的 `status.permissions` 为准，直接从终端执行诊断可能继承宿主的权限，不能代替日常 App 的实际授权证明。缺失权限时在 App 中使用权限准备入口，并由用户完成 macOS 要求的 Touch ID／密码确认。

## 参考

- [Apple TN2206：Code Designated Requirement 与自签名身份](https://developer.apple.com/library/archive/technotes/tn2206/_index.html)：身份连续性的官方规则，不代表固定路径即可保留权限。
- [VoiceInk Makefile，固定提交 b5d1be9](https://github.com/Beingpax/VoiceInk/blob/b5d1be9a7c7377dd059f37bb3e0f791b802d4001/Makefile)：支持复用本地代码签名身份，无身份时明确提示 ad-hoc 限制。
- [VoiceInk issue #829](https://github.com/Beingpax/VoiceInk/issues/829)：本地包被另一种签名的发行包替换所造成的问题报告，属于项目观察，不是系统保证。
