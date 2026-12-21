# README 素材

中英文 README 用 macOS 实机截图展示快捷面板和语音模型，用插图说明听写与插件接入。

## 当前素材

### 页首截图

README 页首的两张实机截图由用户提供，版本未注明。在窄屏仍并排显示，点击查看大图。

| 场景 | 展示图 | 展示与处理 | 像素尺寸 |
| --- | --- | --- | ---: |
| 快捷面板 | [快捷面板局部](voiceport-quick-panel-preview-macos.webp) | 从[上版公开截图](voiceport-quick-panel-configured-macos.png)裁取顶部，保留标题、自动输入、当前来源和快捷键，裁去下方麦克风设备行。无损 WebP，15,336 字节。 | 640 × 223 |
| 语音模型 | [语音模型窗口](voiceport-speech-models-macos.png) | 完整展示本机模型列表、筛选、导入与下载，保留原图尺寸与像素。 | 1240 × 1196 |

### 听写插图

[从语音到光标](voiceport-voice-to-cursor.webp) 用概念输入框展示录音与文字插入前后的变化。图中上下两行表示同一个输入框，示例时间出现在原光标处。

- 通过本机 Magpie 0.1.6997 的 `generate_image` 工具显式请求 `codex/gpt-image-2.5`，回执显示 `Generated with codex/gpt-image-2`。前者是请求标识，后者是工具回报的名称。底层版本由服务端决定。只提交匿名文字提示。[Magpie 图像工具说明](https://github.com/yetone/magpie/blob/9c33839deedf131e96ec810f637cb3cfd61b1e6d/site/public/docs/zh/images.html#L196)
- 原始 PNG 为 1672 × 941、376,018 字节。本地裁去透明留边、调整输入框色调并排入示例文字和光标，导出 840 × 170 的透明 WebP（quality 90，25,168 字节）。中英文 README 分别提供对应的替代文本。

### 发行版演示及相关素材

以下演示截图取自 VoicePort **v0.3.28（build 34）** 的发布源码 `d15e966f5c14d64891772d6fac9df274fb5024a7`，于 2026-12-07 在 Apple Silicon、macOS 26.2 上以浅色外观采集。AppKit 从夹具自己创建的未展示窗口渲染控件。旧快捷面板使用未配置来源的演示状态，听写结果使用合成文字和投递确认。[GitHub 发行页](https://github.com/forwaryan/voiceport/releases/tag/v0.3.28) · [离屏夹具](../NATIVE_UI_SCENARIOS.md)

| README 场景 | 当前资源 | 展示内容与来源 | 像素尺寸 | 字节 |
| --- | --- | --- | ---: | ---: |
| 菜单栏快捷面板（[上一版](voiceport-quick-panel-6980291.png)） | [新版快捷面板](voiceport-quick-panel-macos.png) | `light-empty.png` 原帧，展示添加来源、打开工作台和转写文件。 | 640 × 380 | 45,339 |
| 首次使用与自检 | [首次使用与自检](voiceport-first-run-macos.png) | `light-first-run.png`。原生自检内容视图，演示默认 ChatGPT 来源缺少登录、麦克风尚未询问、自动输入尚缺授权，以及「改为仅转写」。 | 1120 × 1000 | 124,286 |
| 转写来源 | [转写来源](voiceport-transcription-sources-macos.png) | `light-sources.png`。原生来源页中，当前来源为 ChatGPT，「查看来源」预览已配置的 Whisper Tiny，显示本机音频去向和切换按钮。 | 1208 × 868 | 57,577 |
| 正在录音 | [正在录音](voiceport-recording-overlay-macos.png) | `light-recording.png` 原帧。生产 `Panel` 显示「正在录音」，音量由合成 PCM 经生产电平计算得到，亮三格。 | 360 × 72 | 4,885 |
| 听写结果（[上一版](voiceport-dictation-result-05fe8cb.png)） | [新版听写结果页](voiceport-dictation-result-macos.png) | `light-result.png` 原帧。用更完整的合成正文展示原输入框确认、展开投递详情、编辑副本和复制原文。 | 1144 × 900 | 90,205 |
| 偏好设置（[上一版](voiceport-preferences-05fe8cb.png)） | [新版偏好设置](voiceport-preferences-macos.png) | 同标签独立副本调用原有工作台与偏好设置构建器，使用同一离屏位图入口。保留侧栏及听写、权限两组完整控件。以 Aqua 原窗口底色填充未渲染的透明区域，从底部裁去下一组的局部边缘。 | 1632 × 1012 | 180,331 |
| 插件转接（[早期插件图](voiceport-app-bridge-20261116.webp)） | [新版插件流程图](voiceport-app-bridge.svg) | 延续旧图的浅底、线描输入场景和蓝色重点，内嵌发行版 [VoicePort 图标](../../resources/AppIcon.icns)。音频和文字沿相反方向经过独立适配插件，文字从 VoicePort 写回本轮原输入框。 | 680 × 378 | 7,185 |
| [早期快捷面板](voiceport-quick-panel-20261116.webp) | [原历史链接](voiceport-quick-panel-20261116.webp) | 历史版本展示已选的 QQ 来源。 | 602 × 564 | 54,550 |
| [早期偏好设置](voiceport-preferences-20261116.webp) | [原历史链接](voiceport-preferences-20261116.webp) | 历史版本展示旧设置窗口。 | 1514 × 1032 | 51,846 |

原 README 展示过的离屏演示图可从上表查看，包括首次自检、转写来源、录音浮层、听写结果和偏好设置。新版 SVG 单独展示在「通过插件接入 App」。流程中的来源 App 需要可调用的转写能力与对应适配器。每轮使用一个来源，开启自动输入时尝试写回本轮的原输入框。[插件协议](../TRANSCRIPTION_PLUGINS.md)

### 演示局部预览

首次自检、转写来源和听写结果的局部预览按原像素裁取关键区域，用留白隔开。下表可查看局部预览和对应的完整原图。

| 局部预览 | 完整原图 | 预览内容 | 像素尺寸 |
| --- | --- | --- | ---: |
| [首次使用与自检](voiceport-first-run-preview-macos.png) | [原图](voiceport-first-run-macos.png) | 当前来源、麦克风和辅助功能状态、「改为仅转写」 | 548 × 387 |
| [转写来源](voiceport-transcription-sources-preview-macos.png) | [原图](voiceport-transcription-sources-macos.png) | 查看来源、可用性、音频去向、「用于下一轮听写」 | 548 × 421 |
| [听写结果](voiceport-dictation-result-preview-macos.png) | [原图](voiceport-dictation-result-macos.png) | 转写完成、原输入框已确认、「编辑副本」和「复制原文」 | 548 × 367 |

## 操作场景采集

- 自检、来源、浮层和更新后的结果都取自 `git archive v0.3.28` 的独立源码副本，沿用 `--quick-panel-fixture` 的 AppKit 位图路径。窗口保持离屏，进程处于禁止激活模式。自检和来源图用白色 Aqua 背景填充透明区域，来源图加了留白以保留控件边缘。两张图都保留完整内容视图。
- 自检使用合成权限及登录状态。来源页通过原生选单预览合成目录中的 Whisper Tiny，截图呈现本机模型已配置后的状态。结果页保留夹具的合成投递确认，示例文字为「请把周五的演示安排写进项目笔记，留十分钟做现场答疑。」
- 浮层用生产控件渲染，分别输入合成静音和 RMS 0.045 的双声道 PCM，用生产计算验证从零格到三格。截图展示录音状态和输入强弱。实际捕获范围为合成数据和离屏视图，现场麦克风、系统授权、外部服务和跨 App 投递另见验证记录。[离屏夹具](../NATIVE_UI_SCENARIOS.md) · [听写状态提示](../DICTATION_STATUS_OVERLAY.md) · [系统验证](../VALIDATION.md)

## 中英文 README 结构参考

2026-12-21 读取了以下 GitHub README，并在中英文说明采用其中的信息组织方法。

- 将快捷键、录音和结果串成一次能照做的操作，权限紧邻首次使用步骤。[Handy](https://github.com/cjpais/Handy/blob/da0efb5e43273ce8bd5901362079726b9843d62d/README.md)
- 在下载入口附近说明平台和包类型，把细节交给相应文档。[LosslessCut](https://github.com/mifi/lossless-cut/blob/14b89b425213b447396e3c3cddc2ef2a7d45d61f/README.md)
- 用一句话和真实界面介绍产品，让安装紧跟在截图之后，把开发入口放到后面。[Zed](https://github.com/zed-industries/zed/blob/7d0c075aec33f8adcf0dd800eaf02e3ab7d1a586/README.md)

## 本次结构参考

2026-12-07 版 README 查阅了三个项目的 GitHub README，采用各自的信息组织方法。

- 首段直接说明产品解决的问题，并配一张能指认功能的界面截图。[Joplin](https://github.com/laurent22/joplin/blob/04f53e0c698dfc7de9c88dce701ccdb46d324f78/README.md)
- 把下载、权限准备和第一次听写写成连续操作。[Handy](https://github.com/cjpais/Handy/blob/c271a64a5df1ce2c41264fc44258ff2918c8fbc8/README.md)
- 把下载集中到当前发行入口，并就近说明平台与包类型。[LosslessCut](https://github.com/mifi/lossless-cut/blob/14b89b425213b447396e3c3cddc2ef2a7d45d61f/README.md)

## 上一版截图

- [菜单栏快捷面板](voiceport-quick-panel-6980291.png) 使用 #103 验收提交 `2cc6e36` 与 `main` `6980291` 的同源 AppKit 离屏夹具，展示未配置来源的合成场景。
- [偏好设置](voiceport-preferences-05fe8cb.png) 来自 #102 的隔离 VoicePort Test 实窗，源码树对应 `main` `05fe8cb`，使用独立测试配置。
- [听写结果页](voiceport-dictation-result-05fe8cb.png) 来自 `05fe8cb` 的 AppKit 离屏合成场景。

## 2026-11-16 历史展示

| 图片 | 类型与内容 | 实际尺寸 | 格式与大小 |
| --- | --- | --- | --- |
| [菜单栏快捷面板](voiceport-quick-panel-20261116.webp) | 用户提供的 macOS 快捷面板截图；选中 QQ 来源，显示来源切换与添加入口。 | 602 × 564 | 无损 WebP，54,550 字节 |
| [偏好设置](voiceport-preferences-20261116.webp) | 用户提供的 macOS 设置截图；显示转写来源、自动输入、识别语言与快捷键。 | 1514 × 1032 | 无损 WebP，51,846 字节 |
| [插件转接机制](voiceport-app-bridge-20261116.webp) | 不同来源 App 经各自插件接入，再用于编辑器、终端与聊天输入。 | 1536 × 768 | WebP，61,466 字节 |

2026-11-16 版 README 将两张界面截图在双列表格中并排展示，宽度分别为 340px、468px。机制图的展示宽度为 880px。三张素材合计约 164 KiB。

### 页首徽章

[preview.svg](badges/preview.svg)、[rust.svg](badges/rust.svg)、[macos.svg](badges/macos.svg) 和 [license.svg](badges/license.svg) 为当时页首自绘的静态 SVG，采用深灰标签和彩色值的矩形样式。它们记录了当时的 v0.3.8 开发预览标签、workspace 的 Rust 1.95 要求、macOS 13+ / ARM64 支持范围和项目 MIT 许可。

页首的居中标题、定位、徽章与导航结构参考 [feishu-cli](https://github.com/riba2534/feishu-cli)，未复用其品牌标志或统计数字。

### 真实截图

历史双列表格中的两张界面截图均由用户提供。发布处理仅转换为无损 WebP，保留原始尺寸和像素，未裁剪、拼接或改动界面内容。

界面展示已经配置的 QQ 来源，不能据此认为 QQ 桥接可以免配置使用或已经完成所有语音验收。接入要求见 [QQ 桥接说明](../../scripts/qq_bridge/README.md)。

### 生成图

- 工具：`image-use` 0.34.6；保留 `auto` 后端，因 chrome-use 未安装，实际使用 Codex。
- 兼容处理：临时包装仅移除旧版固定发送的 `reasoning` 字段，不修改已安装 CLI。相关问题见上游 [issue #69](https://github.com/leeguooooo/image-use/issues/69)。
- 请求：`--size 1536x1024 --format png --no-style --quiet --timeout 300`，无参考图或社区风格，一次生成完成。
- 实际回报：`gpt-image-2-codex`、质量 `medium`、原始 PNG 为 1536 × 1024。后端另有内部提示词改写，下文记录实际提交文本。
- 发布处理：只裁去上下空白，范围为原图 x=0…1536、y=128…896，保留全部内容；以 Pillow quality=90、method=6 转为 WebP。

图中的通用 App 表示可扩展方向，每个来源仍需对应适配器。多条连接表示可选择的来源和输入位置，不表示同时调用多个识别 App 或同时向多个目标写入。具体依赖和兼容性以功能文档为准。

#### 提交的提示词

```text
Use the image_generation tool to render a restrained, precise software documentation figure for VoicePort. This is an explanatory schematic for a serious GitHub README, not a marketing poster. White background, ink-black modern sans-serif typography, thin cool-gray strokes, square-corner or subtly rounded rectangles, one cobalt-blue accent. No gradients, shadows, waves, giant microphones, hands, characters, plants, decorative blobs, serif typography or vendor logos. Landscape canvas 1536 by 1024, with the actual content in a wide horizontal band through the middle and generous whitespace above and below. Show the core idea with a clearly readable left-to-right path: on the left, a group titled SOURCE APPS containing three small generic application cards labeled App A, App B, App C, each with a tiny speech bubble; the middle has three corresponding small adapter cards grouped under PLUGINS, then one modest blue outlined VoicePort hub; on the right, a group titled WHERE YOU TYPE containing three simple generic target cards labeled Editor, Terminal, Chat. Connect each source app to its own plugin with a thin directional line, converge the three plugins into VoicePort, then branch VoicePort to the three targets. Above the figure place the compact exact heading Bring app speech-to-text everywhere. Below the figure place the exact short caption App capability. Plugin adapter. Any input. Use large readable labels and enough space that the route is obvious. Source applications and destination applications are independent; this is about reusing an existing app's speech recognition through an adapter, not merely switching AI models. It is an architecture concept, not a screenshot and not proof of universal compatibility. No credentials, no model metrics, no fake UI controls or download buttons.
```

## 历史素材

[原完整设置窗口截图](voiceport-settings-qq-20261116.webp) 为先前使用的 macOS 0.3.8 开发版截图，1240 × 1104、53,006 字节；在 2026-11-16 的历史版式中已由双列截图替换，文件保留供历史引用。

[voiceport-hero.png](voiceport-hero.png) 和 [voiceport-workflow.png](voiceport-workflow.png) 是早期产品方向图，已退出当前 README。它们把来源切换标为规划中，并包含尚未接入的微信语音设想，不能作为当前功能说明。文件保留供历史引用，完整生成记录可通过本文件的 Git 历史查看。

## 文档结构参考

查看日期：2026-11-16。参考以下项目的信息组织，未复制文案、图片或标志：

- [Zed](https://github.com/zed-industries/zed)：简短明确的产品定位，安装与开发入口优先。
- [Tauri](https://github.com/tauri-apps/tauri)：解释架构如何支撑产品价值，区分使用与扩展入口。
- [Home Assistant](https://github.com/home-assistant/core)：将第三方集成组织成共同的用户价值，配合真实产品界面与扩展开发入口。
