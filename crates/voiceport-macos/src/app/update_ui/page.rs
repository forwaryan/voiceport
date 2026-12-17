use super::*;
use objc2::rc::Weak;

const ACTION_LEFT: f64 = 16.;
const ACTION_WIDTH: f64 = 108.;

// VoicePort has no global Edit menu. Route only this field's selected text
// through its active AppKit editor, leaving all other shortcuts to AppKit.
define_class!(
    #[unsafe(super = NSTextField)]
    #[thread_kind = MainThreadOnly]
    struct UpdateTraceField;

    impl UpdateTraceField {
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            use NSEventModifierFlags as Flags;
            if event.r#type() == NSEventType::KeyDown
                && event.modifierFlags() & Flags::DeviceIndependentFlagsMask == Flags::Command
                && event.charactersIgnoringModifiers().as_deref() == Some(ns_string!("c"))
                && !self.isHiddenOrHasHiddenAncestor()
                && let Some(editor) = self.currentEditor()
                && let Some(window) = self.window()
                && window.firstResponder().is_some_and(|first| {
                    let responder: &NSResponder = &editor;
                    std::ptr::eq(&*first, responder)
                })
                && editor.selectedRange().length > 0
            {
                unsafe { editor.copy(None) };
                true
            } else {
                unsafe { msg_send![super(self), performKeyEquivalent: event] }
            }
        }
    }
);

pub(super) struct Page {
    root: Retained<NSView>,
    pub(super) versions: Retained<NSTextField>,
    pub(super) status: Retained<NSTextField>,
    pub(super) metrics: Retained<NSTextField>,
    pub(super) progress: Retained<NSProgressIndicator>,
    pub(super) detail: Retained<NSTextField>,
    pub(super) trace_label: Retained<NSTextField>,
    pub(super) trace: Retained<NSTextField>,
    pub(super) check: Retained<NSButton>,
    pub(super) download: Retained<NSButton>,
    pub(super) install: Retained<NSButton>,
    pub(super) cancel: Retained<NSButton>,
    pub(super) release: Retained<NSButton>,
    pub(super) auto_check: Retained<NSButton>,
    pub(super) interval: Retained<NSPopUpButton>,
    _actions: Retained<PageActions>,
    rendered: RefCell<Option<UpdateViewSnapshot>>,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Weak<Delegate>]
    struct PageActions;

    impl PageActions {
        #[unsafe(method(setAutoCheck:))]
        fn set_auto_check(&self, sender: &NSButton) {
            if let Some(owner) = self.ivars().load() {
                let enabled = sender.state() == NSControlStateValueOn;
                owner.control_update(voiceport_control::UpdateRequest::AutoCheck { enabled: Some(enabled) });
                owner.refresh_update_views();
            }
        }

        #[unsafe(method(setCheckInterval:))]
        fn set_check_interval(&self, sender: &NSPopUpButton) {
            if let Some(owner) = self.ivars().load()
                && let Ok(index) = usize::try_from(sender.indexOfSelectedItem())
                && let Some(&hours) = voiceport_control::UPDATE_CHECK_INTERVAL_HOURS.get(index)
            {
                owner.control_update(voiceport_control::UpdateRequest::AutoCheckInterval { hours });
                owner.refresh_update_views();
            }
        }

        #[unsafe(method(check:))]
        fn check(&self, _sender: &NSButton) {
            if let Some(owner) = self.ivars().load() {
                let _ = owner.request_update_check(Origin::ManualCheck);
            }
        }

        #[unsafe(method(download:))]
        fn download(&self, _sender: &NSButton) {
            if let Some(owner) = self.ivars().load() {
                owner.download_update();
            }
        }

        #[unsafe(method(install:))]
        fn install(&self, _sender: &NSButton) {
            if let Some(owner) = self.ivars().load() {
                owner.install_staged_update(false);
            }
        }

        #[unsafe(method(cancelAutoInstall:))]
        fn cancel_auto_install(&self, _sender: &NSButton) {
            if let Some(owner) = self.ivars().load() {
                owner.cancel_auto_install();
            }
        }

        #[unsafe(method(openReleasePage:))]
        fn open_release_page(&self, _sender: &NSButton) {
            if let Some(owner) = self.ivars().load()
                && owner.update_view_snapshot().phase.can_view_release()
            {
                release_page();
            }
        }
    }
);

impl Page {
    fn new(owner: &Delegate, frame: NSRect) -> Self {
        let mtm = owner.mtm();
        let actions = PageActions::alloc(mtm).set_ivars(Weak::new(owner));
        let actions: Retained<PageActions> = unsafe { msg_send![super(actions), init] };
        let root = NSView::initWithFrame(NSView::alloc(mtm), frame);
        root.setAccessibilityIdentifier(Some(ns_string!("voiceport.update.page")));
        let width = frame.size.width - 32.;
        let top = frame.size.height;
        let anchor = NSAutoresizingMaskOptions::ViewMinYMargin;
        let stretch = anchor | NSAutoresizingMaskOptions::ViewWidthSizable;
        let label = |id: &str, offset, height, size| {
            let field = owner.label(&root, "", rect(16., top - offset, width, height), size);
            field.setAutoresizingMask(stretch);
            field.setAccessibilityIdentifier(Some(&NSString::from_str(id)));
            field
        };
        let heading = owner.label(&root, "软件更新", rect(16., top - 42., 120., 30.), 22.);
        heading.setFont(Some(&NSFont::systemFontOfSize_weight(22., unsafe {
            NSFontWeightSemibold
        })));
        heading.setAutoresizingMask(anchor);
        let right = anchor | NSAutoresizingMaskOptions::ViewMinXMargin;
        let auto_check = unsafe {
            NSButton::buttonWithTitle_target_action(
                ns_string!("自动检查更新"),
                Some(&actions),
                Some(sel!(setAutoCheck:)),
                mtm,
            )
        };
        auto_check.setButtonType(NSButtonType::Switch);
        auto_check.setFrame(rect(frame.size.width - 258., top - 41., 120., 25.));
        auto_check.setAutoresizingMask(right);
        auto_check.setAccessibilityIdentifier(Some(ns_string!("voiceport.update.auto-check")));
        root.addSubview(&auto_check);
        let interval = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            rect(frame.size.width - 138., top - 43., 122., 28.),
            false,
        );
        for hours in voiceport_control::UPDATE_CHECK_INTERVAL_HOURS {
            interval.addItemWithTitle(&NSString::from_str(&format!("每 {hours} 小时")));
        }
        unsafe {
            interval.setTarget(Some(&actions));
            interval.setAction(Some(sel!(setCheckInterval:)));
        }
        interval.setAutoresizingMask(right);
        interval.setAccessibilityIdentifier(Some(ns_string!("voiceport.update.interval")));
        interval.setAccessibilityLabel(Some(ns_string!("检查更新间隔")));
        root.addSubview(&interval);
        let versions = label("voiceport.update.versions", 90., 42., 13.);
        versions.setTextColor(Some(&NSColor::secondaryLabelColor()));
        let status = label("voiceport.update.status", 120., 25., 16.);
        status.setFont(Some(&NSFont::systemFontOfSize_weight(16., unsafe {
            NSFontWeightSemibold
        })));
        let metrics = label("voiceport.update.metrics", 192., 23., 13.);
        let progress = NSProgressIndicator::initWithFrame(
            NSProgressIndicator::alloc(mtm),
            rect(16., top - 207., width, 12.),
        );
        progress.setStyle(NSProgressIndicatorStyle::Bar);
        progress.setControlSize(NSControlSize::Small);
        progress.setIndeterminate(false);
        progress.setMinValue(0.);
        progress.setMaxValue(100.);
        progress.setAutoresizingMask(stretch);
        progress.setAccessibilityLabel(Some(ns_string!("软件下载进度")));
        root.addSubview(&progress);
        let detail = label("voiceport.update.detail", 308., 92., 13.);
        detail.setTextColor(Some(&NSColor::secondaryLabelColor()));
        let trace_label = owner.label(&root, "更新 Trace ID", rect(16., top - 340., 94., 22.), 13.);
        trace_label.setAutoresizingMask(anchor);
        trace_label.setTextColor(Some(&NSColor::secondaryLabelColor()));
        let trace: Retained<UpdateTraceField> = unsafe {
            msg_send![UpdateTraceField::alloc(mtm), initWithFrame: rect(110., top - 340., width - 94., 22.)]
        };
        let trace: Retained<NSTextField> = trace.into_super();
        trace.setBordered(false);
        trace.setDrawsBackground(false);
        trace.setFont(Some(&NSFont::systemFontOfSize(13.)));
        root.addSubview(&trace);
        trace.setAutoresizingMask(stretch);
        trace.setEditable(false);
        trace.setSelectable(true);
        trace.setAccessibilityIdentifier(Some(ns_string!("voiceport.update.trace-id")));
        trace.setAccessibilityLabel(Some(ns_string!("软件更新 Trace ID")));
        trace.setToolTip(Some(ns_string!("选中编号后按 ⌘C 复制")));
        let button = |id: &str, title: &str, action, slot: u32| {
            let button = unsafe {
                NSButton::buttonWithTitle_target_action(
                    &NSString::from_str(title),
                    Some(&actions),
                    Some(action),
                    mtm,
                )
            };
            // Leave a hidden action's space empty so another action cannot receive a repeated press.
            let x = ACTION_LEFT + f64::from(slot) * ACTION_WIDTH;
            button.setFrame(rect(x, top - 158., ACTION_WIDTH, 32.));
            button.setAutoresizingMask(anchor);
            button.setAccessibilityIdentifier(Some(&NSString::from_str(id)));
            button
        };
        let check = button("voiceport.update.check", "检查更新", sel!(check:), 0);
        let download = button(
            "voiceport.update.download",
            "下载并重启",
            sel!(download:),
            1,
        );
        let install = button("voiceport.update.install", "安装并重启", sel!(install:), 2);
        let cancel = button(
            "voiceport.update.cancel-auto-install",
            "取消自动安装",
            sel!(cancelAutoInstall:),
            3,
        );
        let release = button(
            "voiceport.update.release",
            "查看发布页",
            sel!(openReleasePage:),
            4,
        );
        let page = Self {
            root,
            versions,
            status,
            metrics,
            progress,
            detail,
            trace_label,
            trace,
            check,
            download,
            install,
            cancel,
            release,
            auto_check,
            interval,
            _actions: actions,
            rendered: RefCell::new(None),
        };
        for action in page.actions() {
            page.root.addSubview(action);
        }
        page
    }

    pub(super) fn actions(&self) -> [&Retained<NSButton>; 5] {
        [
            &self.check,
            &self.download,
            &self.install,
            &self.cancel,
            &self.release,
        ]
    }

    fn render_actions(&self, snapshot: &UpdateViewSnapshot) {
        let phase = snapshot.phase;
        let actions = self.actions();
        let available = [
            phase.can_check(),
            phase.can_download() && snapshot.refresh_error != Some(UNSUPPORTED_LOCATION),
            phase.can_install() && !snapshot.auto_install,
            snapshot.auto_install,
            phase.can_view_release(),
        ];
        let focused = self.root.window().and_then(|window| {
            let responder = window.firstResponder()?;
            actions
                .iter()
                .zip(available)
                .any(|(button, available)| {
                    let view: &NSResponder = button;
                    !available && std::ptr::eq(view, &*responder)
                })
                .then_some(window)
        });
        for (button, available) in actions.into_iter().zip(available) {
            if button.isEnabled() != available {
                button.setEnabled(available);
                button.setHidden(!available);
            }
        }
        if let Some(window) = focused {
            // A key repeat must not activate a different update action.
            let sidebar = window.initialFirstResponder();
            window.makeFirstResponder(sidebar.as_deref().map(|view| -> &NSResponder { view }));
        }
    }

    pub(super) fn is_visible(&self) -> bool {
        if self.root.isHiddenOrHasHiddenAncestor() {
            return false;
        }
        if let Some(window) = self.root.window() {
            return window.isVisible() && !window.isMiniaturized();
        }
        // The debug fixture mounts the page on an offscreen host with no window.
        cfg!(debug_assertions) && unsafe { self.root.superview().is_some() }
    }

    pub(super) fn render_preferences(&self, automatic: bool, hours: u8, editable: bool) {
        self.auto_check.setState(status_overlay::checked(automatic));
        if let Some(index) = voiceport_control::UPDATE_CHECK_INTERVAL_HOURS
            .iter()
            .position(|preset| *preset == hours)
            && self.interval.indexOfSelectedItem() != index as isize
        {
            self.interval.selectItemAtIndex(index as isize);
        }
        self.auto_check.setEnabled(editable);
        self.interval.setEnabled(editable);
    }

    pub(super) fn render(&self, snapshot: &UpdateViewSnapshot) {
        use UpdateViewPhase::*;
        let mut rendered = self.rendered.borrow_mut();
        if rendered.as_ref() == Some(snapshot) {
            return;
        }
        // Refreshing progress must not interrupt selection of the same ID.
        if rendered.as_ref().map(|view| view.trace_id) != Some(snapshot.trace_id) {
            self.trace.abortEditing();
            self.trace_label.setHidden(snapshot.trace_id.is_none());
            self.trace_label
                .setStringValue(match snapshot.trace_operation {
                    Some(diagnostics::Operation::Check) => ns_string!("检查 Trace ID"),
                    Some(diagnostics::Operation::Download) => ns_string!("下载 Trace ID"),
                    Some(diagnostics::Operation::Install) => ns_string!("安装 Trace ID"),
                    None => ns_string!("更新 Trace ID"),
                });
            self.trace.setHidden(snapshot.trace_id.is_none());
            let id = snapshot
                .trace_id
                .map(|id| id.to_string())
                .unwrap_or_default();
            self.trace.setStringValue(&NSString::from_str(&id));
        }
        let phase = snapshot.phase;
        let version_text = match snapshot.latest_version.as_deref() {
            Some(latest) if snapshot.latest_version_stale => {
                cached_versions(&snapshot.current_version, latest)
            }
            Some(latest) => versions(&snapshot.current_version, Some(latest)),
            None => format!("当前 {} · 最新版本未知", snapshot.current_version),
        };
        let status = match phase {
            Idle => "尚未检查更新",
            Disabled => app_update::TEST_BUILD_UPDATES_DISABLED,
            Checking => "正在检查更新…",
            Available if snapshot.refresh_error.is_some() => "重新检查失败",
            Available => "发现新版本",
            Current => "已是最新版本",
            LocalNewer => "当前版本较新",
            Incompatible => "更新包不可用",
            CheckFailed => "无法检查更新",
            Downloading if snapshot.transfer.is_some_and(|t| t.awaiting_confirmation()) => {
                "已收齐，等待传输确认…"
            }
            Connecting | Downloading if snapshot.transfer.is_some_and(|t| t.retrying) => {
                "正在从头重新下载…"
            }
            Connecting => "正在连接下载…",
            Downloading => "下载中",
            Verifying => "正在校验并暂存…",
            DownloadFailed => "无法准备更新",
            Ready if snapshot.auto_install => "更新已校验，等待重启",
            Ready => "更新已校验，可以安装",
            Installing => "正在处理更新安装…",
            Quitting => "VoicePort 正在退出…",
        };
        let mut metrics = String::new();
        let mut percent = None;
        let mut guidance = None;
        if let Some(transfer) = snapshot.transfer {
            percent = transfer.percent;
            if phase == Connecting
                && let Some(total) = transfer.total_bytes
            {
                metrics = format!("更新包大小 {}", download_bytes(total));
            } else {
                metrics = format!("已下载 {}", download_bytes(transfer.received_bytes));
                if let Some(percent) = percent {
                    metrics.push_str(&format!(" · {percent}%"));
                } else {
                    metrics.push_str(" · 总量未知");
                }
            }
            if let Some(rate) = transfer.bytes_per_second {
                metrics.push_str(&format!(" · {}", download_speed(rate)));
            }
            if transfer.stalled {
                guidance = Some("等待新的下载数据…");
            }
        }
        let mut detail = snapshot.reason.or(guidance).unwrap_or_default().to_owned();
        let install_guidance = match phase {
            Available if snapshot.refresh_error.is_some() => {
                Some("仍可下载上次查到的版本，校验通过后将自动安装并重启。")
            }
            Available => Some("下载并校验后，VoicePort 会自动安装并重启。"),
            DownloadFailed => Some("可以重新检查更新，或打开发布页手动安装。"),
            Connecting | Downloading | Verifying if snapshot.auto_install => {
                Some("校验通过后将自动安装并重启。取消自动安装可保留本次下载。")
            }
            Ready if snapshot.auto_install => Some("处理完任务和待保留结果后，将自动安装并重启。"),
            Ready if snapshot.reason.is_some() => Some("请处理后选择「安装并重启」或重新检查。"),
            _ => None,
        };
        if let Some(guidance) = install_guidance {
            if !detail.is_empty() {
                detail.push('\n');
            }
            detail.push_str(guidance);
        }
        if let Some(reason) = snapshot.refresh_error {
            if !detail.is_empty() {
                detail.push('\n');
            }
            detail.push_str(&format!("重新检查失败：{reason}"));
        }
        let version_text = NSString::from_str(&version_text);
        self.versions.setStringValue(&version_text);
        self.versions.setToolTip(Some(&version_text));
        self.status.setStringValue(&NSString::from_str(status));
        self.metrics.setStringValue(&NSString::from_str(&metrics));
        self.progress.setHidden(percent.is_none());
        if let Some(percent) = percent {
            self.progress.setDoubleValue(percent as f64);
        }
        let detail_top = if percent.is_some() {
            216.
        } else if !metrics.is_empty() {
            196.
        } else {
            167.
        };
        let mut frame = self.detail.frame();
        frame.origin.y = self.root.bounds().size.height - detail_top - frame.size.height;
        if frame != self.detail.frame() {
            self.detail.setFrame(frame);
        }
        let detail = NSString::from_str(&detail);
        self.detail.setStringValue(&detail);
        self.detail
            .setToolTip((!detail.is_empty()).then_some(&detail));
        self.check.setTitle(if snapshot.latest_version.is_some() {
            ns_string!("重新检查")
        } else if phase == CheckFailed {
            ns_string!("重试检查")
        } else {
            ns_string!("检查更新")
        });
        self.download.setTitle(if phase == DownloadFailed {
            ns_string!("重试并重启")
        } else {
            ns_string!("下载并重启")
        });
        self.render_actions(snapshot);
        *rendered = Some(snapshot.clone());
    }
}

impl Delegate {
    /// Build once and mount in the workbench with the returned Tab order.
    pub(in crate::app) fn build_update_page(
        &self,
        frame: NSRect,
    ) -> (Retained<NSView>, [Retained<NSView>; 7]) {
        let mut update = self.ivars().update.borrow_mut();
        update.page.get_or_insert_with(|| Page::new(self, frame));
        let page = update.page.as_ref().unwrap();
        page.root.setFrame(frame);
        self.render_update_page(&update, page);
        let [check, download, install, cancel, release] = page
            .actions()
            .map(|button| button.clone().into_super().into_super());
        let key_views = [
            check,
            download,
            install,
            cancel,
            release,
            page.auto_check.clone().into_super().into_super(),
            page.interval.clone().into_super().into_super().into_super(),
        ];
        (page.root.clone(), key_views)
    }
}
