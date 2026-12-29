//! Native model catalog presentation; installation and source ownership stay in Manager.
use super::*;
use crate::{local_models::ModelKind, model_library::Progress};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ProgressDisplay {
    Hidden,
    Indeterminate(String),
    Transfer {
        message: String,
        completed: u64,
        total: u64,
    },
}

impl ProgressDisplay {
    pub(super) fn from_job(progress: Option<Progress>, cancelling: bool) -> Self {
        if cancelling {
            return Self::Indeterminate("正在取消并清理临时文件…".into());
        }
        match progress {
            None => Self::Hidden,
            Some(
                Progress::Stage(message)
                | Progress::Transfer {
                    message, total: 0, ..
                },
            ) => Self::Indeterminate(message),
            Some(Progress::Transfer {
                message,
                completed,
                total,
            }) => Self::Transfer {
                message,
                completed,
                total,
            },
        }
    }

    fn animation_change(&self, previous: &Self) -> Option<bool> {
        let indeterminate = matches!(self, Self::Indeterminate(_));
        let was_indeterminate = matches!(previous, Self::Indeterminate(_));
        (indeterminate != was_indeterminate).then_some(indeterminate)
    }
}

pub(super) fn render_progress(manager: &Manager, display: ProgressDisplay) {
    let mut previous = manager.ivars().progress_display.borrow_mut();
    if *previous == display {
        return;
    }
    let indicator = manager.ivars().progress.get().unwrap();
    let animation_change = display.animation_change(&previous);
    if animation_change == Some(false) {
        unsafe { indicator.stopAnimation(None) };
        indicator.setIndeterminate(false);
    }
    match &display {
        ProgressDisplay::Hidden => indicator.setHidden(true),
        ProgressDisplay::Indeterminate(message) => {
            manager.notice(message);
            if animation_change == Some(true) {
                indicator.setIndeterminate(true);
                indicator.setHidden(false);
                unsafe { indicator.startAnimation(None) };
            }
        }
        ProgressDisplay::Transfer {
            message,
            completed,
            total,
        } => {
            let percentage = (*completed as f64 * 100. / *total as f64).clamp(0., 100.);
            indicator.setDoubleValue(percentage);
            indicator.setHidden(false);
            manager.notice(&format!(
                "{message} · {percentage:.0}% · {:.1} / {:.1} MB",
                *completed as f64 / 1_000_000.,
                *total as f64 / 1_000_000.,
            ));
        }
    }
    *previous = display;
}

pub(super) const ROW_HEIGHT: f64 = 104.;

pub(super) fn list_frame(width: f64, height: f64) -> NSRect {
    rect(20., 76., width - 40., height - 328.)
}

pub(super) fn recommendation_frame(width: f64, height: f64) -> NSRect {
    rect(24., height - 174., width - 48., 46.)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecommendedAction {
    InstallEngine,
    Download,
    Repair,
    Use,
}

impl RecommendedAction {
    fn title(self) -> &'static str {
        match self {
            Self::InstallEngine => "安装识别引擎",
            Self::Download => "下载模型",
            Self::Repair => "更新 / 重装",
            Self::Use => "设为当前来源",
        }
    }
}

pub(super) fn recommended_action(model: &ModelView, selected: bool) -> Option<RecommendedAction> {
    match model.primary {
        PrimaryAction::Use if !selected => Some(RecommendedAction::Use),
        PrimaryAction::Download => Some(RecommendedAction::Download),
        PrimaryAction::Reinstall if model.needs_engine => Some(RecommendedAction::InstallEngine),
        PrimaryAction::Reinstall => Some(RecommendedAction::Repair),
        _ => None,
    }
}

pub(super) struct Recommendation {
    pub button: Retained<NSButton>,
    title: Retained<NSTextField>,
    detail: Retained<NSTextField>,
}

impl Recommendation {
    fn build(manager: &Manager, owner: &Delegate, view: &NSView, frame: NSRect) -> Self {
        let container = NSView::initWithFrame(NSView::alloc(owner.mtm()), frame);
        view.addSubview(&container);
        surface(
            owner,
            &container,
            rect(0., 0., frame.size.width, frame.size.height),
        );
        let width = frame.size.width - 162.;
        let title = owner.label(&container, "", rect(12., 23., width, 18.), 12.);
        title.setAccessibilityIdentifier(Some(ns_string!("voiceport.models.recommendation")));
        let detail = owner.caption(&container, "", rect(12., 5., width, 16.));
        detail
            .setAccessibilityIdentifier(Some(ns_string!("voiceport.models.recommendation.detail")));
        let button = manager.button(
            &container,
            "下载模型",
            sel!(modelRecommended:),
            rect(frame.size.width - 142., 7., 132., 32.),
        );
        button
            .setAccessibilityIdentifier(Some(ns_string!("voiceport.models.recommendation.action")));
        button.setEnabled(false);
        Self {
            title,
            detail,
            button,
        }
    }

    pub(super) fn render(&self, view: &LocalView, can_write: bool) {
        let language =
            voiceport_core::language::LANGUAGES[voiceport_core::language::index(&view.language)].1;
        let preview = |mode| match mode {
            ModelPreview::Any => "全部预览方式",
            ModelPreview::Live => "实时预览",
            ModelPreview::AfterStop => "停止后出字",
        };
        let mut action = None;
        let (title, detail) =
            match crate::model_library::recommend(&view.language, view.browse.preview) {
                Some(model) => {
                    let index = MODELS.iter().position(|d| d.id == model.id).unwrap();
                    let row = &view.rows[index];
                    let selected = view.source_id == model.id;
                    let status = row.recommendation_status(selected);
                    action = recommended_action(row, selected);
                    (
                        format!("本地推荐 · {} · {status}", model.name),
                        format!(
                            "{language} · {} · 兼容模型中下载量最小（{}）",
                            preview(model.preview()),
                            model_size(model.bytes())
                        ),
                    )
                }
                None => (
                    "本地推荐 · 无兼容模型".into(),
                    format!("听写语言：{language} · {}", preview(view.browse.preview)),
                ),
            };
        self.button.setHidden(action.is_none());
        self.button.setEnabled(
            view.ready && action.is_some_and(|a| can_write || a == RecommendedAction::Use),
        );
        if let Some(action) = action {
            self.button.setTitle(&NSString::from_str(action.title()));
        }
        self.title.setStringValue(&NSString::from_str(&title));
        self.title.setToolTip(Some(&NSString::from_str(&title)));
        self.detail.setStringValue(&NSString::from_str(&detail));
        self.detail.setToolTip(Some(&NSString::from_str(&detail)));
    }
}

pub(super) fn surface(owner: &Delegate, view: &NSView, frame: NSRect) -> Retained<NSBox> {
    let panel = NSBox::initWithFrame(NSBox::alloc(owner.mtm()), frame);
    panel.setBoxType(NSBoxType::Custom);
    panel.setTitlePosition(NSTitlePosition::NoTitle);
    panel.setCornerRadius(9.);
    panel.setBorderWidth(0.5);
    panel.setBorderColor(&NSColor::separatorColor());
    panel.setFillColor(&NSColor::controlBackgroundColor());
    view.addSubview(&panel);
    panel
}

fn divider(owner: &Delegate, view: &NSView, frame: NSRect) {
    let line = surface(owner, view, frame);
    line.setCornerRadius(0.);
    line.setBorderWidth(0.);
    line.setFillColor(&NSColor::separatorColor());
}

fn action_identifier(d: &Definition, action: &str) -> String {
    let key = if d.kind.gguf() { d.id } else { d.directory };
    format!("voiceport.model.{key}.{action}")
}

fn description(kind: ModelKind) -> &'static str {
    match kind {
        ModelKind::GgufSenseVoice | ModelKind::GgufWhisper => "只读使用 Orca 原件，无需下载。",
        ModelKind::SenseVoice => "自动识别中日韩英粤，停止后转写。",
        ModelKind::WhisperTurbo => "覆盖多种语言，支持粤语。",
        ModelKind::Whisper => "长录音后台识别，停止后出字。",
        ModelKind::Paraformer => "中英双语，边说边显示文字。",
        ModelKind::ParakeetTdtV3 => "欧洲多语言识别，录音结束后转写。",
        ModelKind::ParakeetTdtV2 => "英语识别，录音结束后转写。",
        ModelKind::ParakeetUnified => "英语流式识别，边说边显示文字。",
        ModelKind::Nemotron => "多语言流式识别，边说边显示文字。",
    }
}

fn languages(d: &Definition) -> String {
    match d.kind {
        ModelKind::SenseVoice | ModelKind::GgufSenseVoice => "5 种语言".into(),
        ModelKind::Paraformer => "中文 / 英语".into(),
        ModelKind::ParakeetTdtV3 => format!(
            "{} 种语言",
            crate::local_models::PARAKEET_V3_LANGUAGES.len()
        ),
        ModelKind::Nemotron => format!("{} 种语言", crate::local_models::NEMOTRON_LANGUAGES.len()),
        _ => d
            .languages
            .split('·')
            .next()
            .unwrap_or(d.languages)
            .trim()
            .into(),
    }
}

fn row(
    manager: &Manager,
    owner: &Delegate,
    list: &NSView,
    d: &'static Definition,
    index: usize,
    frame: NSRect,
) -> Row {
    let width = frame.size.width;
    let view = NSView::initWithFrame(NSView::alloc(owner.mtm()), frame);
    list.addSubview(&view);
    let panel = surface(owner, &view, rect(2., 4., width - 4., ROW_HEIGHT - 8.));
    let tile = surface(owner, &view, rect(18., 48., 36., 36.));
    tile.setBorderWidth(0.);
    tile.setFillColor(&NSColor::controlAccentColor().colorWithAlphaComponent(0.08));
    let icon = owner.icon(
        &view,
        if d.kind.streaming() {
            "waveform"
        } else {
            "cpu"
        },
        rect(25., 55., 22., 22.),
    );
    icon.setContentTintColor(Some(&NSColor::controlAccentColor()));
    let name = owner.label(&view, d.name, rect(60., 68., width - 252., 23.), 15.);
    name.setFont(Some(&NSFont::systemFontOfSize_weight(15., unsafe {
        NSFontWeightMedium
    })));
    name.setToolTip(Some(&NSString::from_str(&format!(
        "{}\n{}",
        d.name, d.description
    ))));
    owner.caption(
        &view,
        description(d.kind),
        rect(60., 43., width - 244., 21.),
    );
    let metadata = owner.caption(
        &view,
        &format!(
            "{} · {} · {}",
            languages(d),
            if d.kind.streaming() {
                "实时预览"
            } else {
                "停止后出字"
            },
            model_size(d.bytes())
        ),
        rect(18., 17., width - 246., 20.),
    );
    metadata.setToolTip(Some(&NSString::from_str(&format!(
        "{}\n{}\n模型大小：{}",
        d.description,
        d.languages,
        model_size(d.bytes())
    ))));
    let status = owner.caption(&view, "正在检查…", rect(width - 182., 69., 108., 21.));
    status.setAlignment(NSTextAlignment::Right);
    let compatibility = owner.caption(&view, "", rect(width - 178., 44., 160., 19.));
    compatibility.setAlignment(NSTextAlignment::Right);
    let details = manager.button(
        &view,
        "详情",
        sel!(modelDetails:),
        rect(width - 66., 65., 48., 26.),
    );
    details.setBordered(false);
    let update = manager.button(
        &view,
        "更新",
        sel!(modelUpdate:),
        rect(width - 222., 14., 58., 28.),
    );
    let import = manager.button(
        &view,
        "导入…",
        sel!(modelImport:),
        rect(width - 160., 14., 74., 28.),
    );
    let remove = manager.button(
        &view,
        "删除",
        sel!(modelRemove:),
        rect(width - 160., 14., 74., 28.),
    );
    let primary = manager.button(
        &view,
        "下载",
        sel!(modelPrimary:),
        rect(width - 82., 14., 76., 28.),
    );
    primary.setBezelColor(Some(&NSColor::controlAccentColor()));
    for (button, action, label) in [
        (&primary, "primary", "下载或在转写来源中查看"),
        (&import, "import", "导入模型文件夹"),
        (&update, "update", "更新或重新安装"),
        (&details, "details", "查看固定版本、文件与许可"),
        (&remove, "remove", "删除 VoicePort 副本"),
    ] {
        button.setFont(Some(&NSFont::systemFontOfSize(12.)));
        button.setTag(index as isize);
        button.setAccessibilityIdentifier(Some(&NSString::from_str(&action_identifier(d, action))));
        button.setAccessibilityLabel(Some(&NSString::from_str(&format!("{}：{label}", d.name))));
    }
    Row {
        index,
        definition: d,
        view,
        surface: panel,
        status,
        compatibility,
        primary,
        import,
        update,
        details,
        remove,
    }
}

pub(super) fn build(manager: &Manager, owner: &Delegate) {
    let size = source_manager::content_size(owner, NSSize::new(620., 566.));
    let (width, available_height) = (size.width, size.height);
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(owner.mtm()),
            rect(0., 0., width, available_height),
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe {
        window.setReleasedWhenClosed(false);
    }
    window.setTitle(ns_string!("语音模型"));
    window.setBackgroundColor(Some(&NSColor::windowBackgroundColor()));
    window.setDelegate(Some(ProtocolObject::from_ref(manager)));
    let content = window.contentView().unwrap();
    let height = page_height(available_height);
    let view = if available_height < height {
        let scroll = NSScrollView::initWithFrame(
            NSScrollView::alloc(owner.mtm()),
            rect(0., 0., width, available_height),
        );
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        content.addSubview(&scroll);
        let canvas = NSView::initWithFrame(NSView::alloc(owner.mtm()), rect(0., 0., width, height));
        scroll.setDocumentView(Some(&canvas));
        canvas.scrollPoint(NSPoint::new(0., height));
        canvas
    } else {
        content
    };

    let icon = owner.icon(&view, "waveform", rect(24., height - 47., 24., 24.));
    icon.setContentTintColor(Some(&NSColor::controlAccentColor()));
    let title = owner.label(
        &view,
        "语音模型",
        rect(60., height - 48., width - 412., 28.),
        20.,
    );
    title.setFont(Some(&NSFont::systemFontOfSize_weight(20., unsafe {
        NSFontWeightSemibold
    })));
    let caption = owner.label(
        &view,
        "本机识别，音频留在这台电脑。",
        rect(24., height - 76., width - 48., 23.),
        12.,
    );
    caption.setTextColor(Some(&NSColor::secondaryLabelColor()));
    let references = manager.button(
        &view,
        "推荐模型 · 仅供参考…",
        sel!(modelReferences:),
        rect(width - 344., height - 50., 164., 32.),
    );
    references.setAccessibilityIdentifier(Some(ns_string!("voiceport.models.references")));
    let sources = manager.button(
        &view,
        "管理转写来源…",
        sel!(modelOpenSources:),
        rect(width - 172., height - 50., 148., 32.),
    );
    sources.setAccessibilityIdentifier(Some(ns_string!("voiceport.models.open-sources")));
    #[cfg(debug_assertions)]
    if owner.ivars().source_defaults_fixture.get().is_some() {
        assert_eq!(references.action(), Some(sel!(modelReferences:)));
        assert!(references.frame().size.width >= references.intrinsicContentSize().width);
        assert!(title.frame().origin.x + title.frame().size.width <= references.frame().origin.x);
        assert!(
            references.frame().origin.x + references.frame().size.width <= sources.frame().origin.x
        );
    }
    manager.ivars().open_sources.set(sources).ok();
    owner.icon(
        &view,
        "arrow.triangle.branch",
        rect(24., height - 105., 15., 15.),
    );
    let current = owner.label(
        &view,
        "正在检查当前来源…",
        rect(46., height - 108., width - 248., 23.),
        12.,
    );
    let engine = manager.button(
        &view,
        "安装识别引擎",
        sel!(modelEngine:),
        rect(width - 178., height - 110., 154., 26.),
    );
    engine.setBordered(false);
    engine.setFont(Some(&NSFont::systemFontOfSize(11.)));
    engine.setAccessibilityIdentifier(Some(ns_string!("voiceport.models.engine")));
    engine.setToolTip(Some(&NSString::from_str(&format!(
        "下载 ONNX 时安装共享引擎（{}），GGUF 引擎已内置。",
        model_size(crate::model_library::runtime_bytes())
    ))));
    manager.ivars().engine.set(engine).ok();
    divider(owner, &view, rect(24., height - 120., width - 48., 0.5));

    let recommendation =
        Recommendation::build(manager, owner, &view, recommendation_frame(width, height));
    manager.ivars().recommendation.set(recommendation).ok();

    let tabs = NSSegmentedControl::initWithFrame(
        NSSegmentedControl::alloc(owner.mtm()),
        rect(24., height - 212., 172., 28.),
    );
    tabs.setSegmentCount(2);
    tabs.setLabel_forSegment(ns_string!("全部模型"), 0);
    tabs.setLabel_forSegment(ns_string!("已安装"), 1);
    tabs.setSelectedSegment(0);
    tabs.setAccessibilityLabel(Some(ns_string!("模型列表筛选")));
    tabs.setAccessibilityIdentifier(Some(ns_string!("voiceport.models.filter")));
    unsafe {
        tabs.setTarget(Some(manager));
        tabs.setAction(Some(sel!(modelFilter:)));
    }
    view.addSubview(&tabs);
    let summary = owner.caption(&view, "", rect(206., height - 207., width - 456., 22.));
    manager.ivars().summary.set(summary).ok();
    owner.caption(
        &view,
        "听写语言",
        rect(width - 250., height - 206., 58., 22.),
    );
    let language = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(owner.mtm()),
        rect(width - 190., height - 212., 166., 28.),
        false,
    );
    for (_, title) in voiceport_core::language::LANGUAGES {
        language.addItemWithTitle(&NSString::from_str(title));
    }
    unsafe {
        language.setTarget(Some(manager));
        language.setAction(Some(sel!(modelLanguage:)));
    }
    language.menu().unwrap().setAutoenablesItems(false);
    language.setFont(Some(&NSFont::systemFontOfSize(12.)));
    language.setAccessibilityLabel(Some(ns_string!("模型识别语言")));
    language.setAccessibilityIdentifier(Some(ns_string!("voiceport.models.language")));
    view.addSubview(&language);

    let browse_bar = NSView::initWithFrame(
        NSView::alloc(owner.mtm()),
        rect(24., height - 248., width - 48., 28.),
    );
    view.addSubview(&browse_bar);
    let popup = |frame, label: &str, identifier: &str| {
        let control =
            NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(owner.mtm()), frame, false);
        unsafe {
            control.setTarget(Some(manager));
            control.setAction(Some(sel!(modelFilter:)));
        }
        control.setFont(Some(&NSFont::systemFontOfSize(12.)));
        control.setAccessibilityLabel(Some(&NSString::from_str(label)));
        control.setAccessibilityIdentifier(Some(&NSString::from_str(identifier)));
        browse_bar.addSubview(&control);
        control
    };
    let column = (width - 48.) / 3.;
    let filter = popup(
        rect(0., 0., column - 6., 28.),
        "按支持的语言筛选",
        "voiceport.models.browse-language",
    );
    filter.addItemWithTitle(ns_string!("所有语言"));
    for (_, title) in &voiceport_core::language::LANGUAGES[1..] {
        filter.addItemWithTitle(&NSString::from_str(title));
    }
    let preview = popup(
        rect(column, 0., column - 6., 28.),
        "按实时预览筛选",
        "voiceport.models.browse-preview",
    );
    for title in ["全部预览方式", "支持实时预览", "停止后出字"] {
        preview.addItemWithTitle(&NSString::from_str(title));
    }
    let order = popup(
        rect(column * 2., 0., column, 28.),
        "列表排序",
        "voiceport.models.browse-order",
    );
    for title in ["默认顺序", "模型大小：从小到大", "模型大小：从大到小"] {
        order.addItemWithTitle(&NSString::from_str(title));
    }
    manager.ivars().browse_bar.set(browse_bar).ok();
    manager.ivars().browse_language.set(filter).ok();
    manager.ivars().browse_preview.set(preview).ok();
    manager.ivars().browse_order.set(order).ok();

    let frame = list_frame(width, height);
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(owner.mtm()), frame);
    scroll.setHasVerticalScroller(true);
    scroll.setAutohidesScrollers(true);
    scroll.setDrawsBackground(false);
    view.addSubview(&scroll);
    let list_height = (MODELS.len() as f64 * ROW_HEIGHT).max(scroll.contentSize().height);
    let list = NSView::initWithFrame(
        NSView::alloc(owner.mtm()),
        rect(0., 0., scroll.contentSize().width, list_height),
    );
    // Attaching the tall document may reveal a legacy scroller and narrow its clip view.
    // Size rows only after AppKit has reserved that gutter.
    scroll.setDocumentView(Some(&list));
    let row_width = scroll.contentSize().width - 12.; // Keep overlay scrollers off the actions.
    list.setFrameSize(NSSize::new(row_width, list_height));
    let rows = MODELS
        .iter()
        .enumerate()
        .map(|(index, d)| {
            row(
                manager,
                owner,
                &list,
                d,
                index,
                rect(
                    0.,
                    list_height - (index + 1) as f64 * ROW_HEIGHT,
                    row_width,
                    ROW_HEIGHT,
                ),
            )
        })
        .collect();
    let empty = owner.label(
        &list,
        "没有符合条件的模型。请修改筛选，或切换到「全部模型」。",
        rect(28., list_height - 104., row_width - 56., 66.),
        14.,
    );
    empty.setHidden(true);
    list.scrollPoint(NSPoint::new(0., list_height));
    divider(owner, &view, rect(28., 68., width - 56., 0.5));
    let progress = NSProgressIndicator::initWithFrame(
        NSProgressIndicator::alloc(owner.mtm()),
        rect(28., 64., width - 56., 12.),
    );
    progress.setStyle(NSProgressIndicatorStyle::Bar);
    progress.setControlSize(NSControlSize::Small);
    progress.setIndeterminate(false);
    progress.setMinValue(0.);
    progress.setMaxValue(100.);
    progress.setHidden(true);
    progress.setAccessibilityLabel(Some(ns_string!("模型安装进度")));
    view.addSubview(&progress);
    let notice = owner.caption(
        &view,
        "安装后可在「转写来源」确认切换。",
        rect(28., 34., width - 174., 23.),
    );
    let cancel = manager.button(
        &view,
        "取消任务",
        sel!(modelCancel:),
        rect(width - 124., 29., 96., 28.),
    );
    let footer = owner.caption(
        &view,
        "模型来源与许可见详情；更新失败保留旧副本。识别质量与性能尚未测量。",
        rect(28., 12., width - 56., 19.),
    );
    footer.setFont(Some(&NSFont::systemFontOfSize(10.)));
    manager.ivars().tabs.set(tabs).ok();
    manager.ivars().scroll.set(scroll).ok();
    manager.ivars().list.set(list).ok();
    manager.ivars().empty.set(empty).ok();
    manager.ivars().current.set(current).ok();
    manager.ivars().progress.set(progress).ok();
    manager.ivars().rows.replace(rows);
    manager.ivars().notice.set(notice).ok();
    manager.ivars().cancel.set(cancel).ok();
    manager.ivars().language.set(language).ok();
    manager.ivars().window.set(window).ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recommendation_actions_follow_installation_and_selection() {
        let mut row = ModelView {
            installation: Installation::Missing,
            primary: PrimaryAction::Download,
            reason: "".into(),
            needs_engine: false,
        };
        assert_eq!(
            recommended_action(&row, false),
            Some(RecommendedAction::Download)
        );
        row.primary = PrimaryAction::Reinstall;
        assert_eq!(
            recommended_action(&row, false),
            Some(RecommendedAction::Repair)
        );
        row.needs_engine = true;
        assert_eq!(
            recommended_action(&row, false),
            Some(RecommendedAction::InstallEngine)
        );
        row.primary = PrimaryAction::AwaitCatalog;
        assert_eq!(recommended_action(&row, false), None);
        row.primary = PrimaryAction::Use;
        assert_eq!(
            recommended_action(&row, false),
            Some(RecommendedAction::Use)
        );
        assert_eq!(recommended_action(&row, true), None);
    }

    #[test]
    fn whisper_tiny_describes_background_recognition_without_live_preview() {
        assert_eq!(
            description(ModelKind::Whisper),
            "长录音后台识别，停止后出字。"
        );
        assert_eq!(
            description(ModelKind::GgufWhisper),
            "只读使用 Orca 原件，无需下载。"
        );
        assert_eq!(
            description(ModelKind::WhisperTurbo),
            "覆盖多种语言，支持粤语。"
        );
        assert!(!ModelKind::Whisper.streaming());
        assert!(ModelKind::Paraformer.streaming());
        let tiny = MODELS
            .iter()
            .find(|d| d.kind == ModelKind::Whisper)
            .unwrap();
        assert!(tiny.description.contains("后台识别"));
        assert!(tiny.description.contains("停止后出字"));
    }

    #[test]
    fn gguf_model_actions_have_unique_stable_identifiers() {
        let mut ids = std::collections::HashMap::new();
        for d in MODELS {
            for action in ["primary", "import", "update", "details", "remove"] {
                let key = action_identifier(d, action);
                assert_eq!(ids.insert(key, d.id), None);
            }
        }
        assert_eq!(ids.len(), 50);
        assert_eq!(
            ids["voiceport.model.whisper-tiny.primary"],
            crate::local_models::WHISPER
        );
        assert_eq!(
            ids["voiceport.model.orca:gguf-whisper-tiny.primary"],
            crate::local_models::GGUF_WHISPER
        );
    }

    #[test]
    fn progress_modes_follow_bytes_stages_cancellation_and_exit() {
        let stage = |message: &str| Some(Progress::Stage(message.into()));
        let transfer = |message: &str, completed, total| {
            Some(Progress::Transfer {
                message: message.into(),
                completed,
                total,
            })
        };
        let render = ProgressDisplay::from_job;
        for message in [
            "正在准备识别引擎…",
            "正在解包并校验识别引擎…",
            "正在发布模型副本…",
        ] {
            assert_eq!(
                render(stage(message), false),
                ProgressDisplay::Indeterminate(message.into())
            );
        }
        assert_eq!(
            render(transfer("未知", 3, 0), false),
            ProgressDisplay::Indeterminate("未知".into())
        );
        assert_eq!(
            render(transfer("正在下载识别引擎", 6, 6), false),
            ProgressDisplay::Transfer {
                message: "正在下载识别引擎".into(),
                completed: 6,
                total: 6,
            }
        );
        assert_eq!(
            render(transfer("正在下载模型", 2, 8), false),
            ProgressDisplay::Transfer {
                message: "正在下载模型".into(),
                completed: 2,
                total: 8,
            }
        );
        assert_eq!(
            render(transfer("正在下载模型", 2, 8), true),
            ProgressDisplay::Indeterminate("正在取消并清理临时文件…".into())
        );
        assert_eq!(render(None, false), ProgressDisplay::Hidden);
        let mut last = ProgressDisplay::Hidden;
        for (next, animation) in [
            (render(stage("准备引擎"), false), Some(true)),
            (render(transfer("传输引擎", 6, 6), false), Some(false)),
            (render(stage("解包引擎"), false), Some(true)),
            (render(stage("准备模型"), false), None),
            (render(transfer("传输模型", 2, 8), false), Some(false)),
            (render(None, true), Some(true)),
            (render(None, false), Some(false)),
        ] {
            assert_eq!(next.animation_change(&last), animation);
            last = next;
        }
    }
}
