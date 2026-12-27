//! All catalog sources, explicit sample requests, stable row identities.
use super::{source_manager::destination::Destination, *};
use crate::local_models::{Entry, SessionSource};
use objc2::Message;

struct Row {
    entry: Entry,
    result: Retained<NSTextField>,
    test: Retained<NSButton>,
    detail: Retained<NSTextView>,
}
pub(super) struct PanelState {
    owner: Retained<Delegate>,
    window: OnceCell<Retained<NSWindow>>,
    scroll: OnceCell<Retained<NSScrollView>>,
    all: OnceCell<Retained<NSButton>>,
    cancel: OnceCell<Retained<NSButton>>,
    summary: OnceCell<Retained<NSTextField>>,
    done: OnceCell<Retained<NSButton>>,
    rows: RefCell<Vec<Row>>,
    closed: Cell<bool>,
    located_id: RefCell<Option<String>>,
}
define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = PanelState]
    pub(super) struct Panel;
    unsafe impl NSObjectProtocol for Panel {}
    unsafe impl NSWindowDelegate for Panel {
        #[unsafe(method(windowWillClose:))]
        fn will_close(&self, _notification: &NSNotification) {
            let keep_alive = self.retain();
            if keep_alive.ivars().closed.replace(true) { return; }
            let owner = &keep_alive.ivars().owner;
            owner.with_controller(|c| {
                if c.source_tests.busy() { c.cancel(); }
            });
            keep_alive.window().setDelegate(None);
            owner.ivars().source_probe_panel.borrow_mut().take();
            owner.refresh();
        }
    }
    impl Panel {
        #[unsafe(method(testProbeRow:))]
        fn test_row(&self, sender: &NSButton) {
            let id = self.ivars().rows.borrow().iter()
                .find(|row| &*row.test == sender)
                .map(|row| row.entry.id.clone());
            if let Some(id) = id { self.start(vec![id]); }
        }
        #[unsafe(method(testAllProbes:))]
        fn test_all(&self, _sender: Option<&AnyObject>) {
            let ids = self.ivars().rows.borrow().iter().filter(|row| row.entry.current().is_ok()).map(|row| row.entry.id.clone()).collect();
            self.start(ids);
        }
        #[unsafe(method(closeSourceProbes:))]
        fn close_action(&self, _sender: Option<&AnyObject>) { self.close(); }
        #[unsafe(method(cancelProbes:))]
        fn cancel(&self, _sender: Option<&AnyObject>) {
            self.ivars().owner.with_controller(|c| {
                if c.source_tests.busy() { c.cancel(); }
            });
            self.refresh();
        }
    }
);
impl Panel {
    fn window(&self) -> &NSWindow {
        self.ivars().window.get().unwrap()
    }
    pub(super) fn bring_forward(&self) {
        self.window().makeKeyAndOrderFront(None);
    }
    fn locate(&self, id: &str) {
        *self.ivars().located_id.borrow_mut() = Some(id.into());
        self.refresh();
        let rows = self.ivars().rows.borrow();
        let Some(row) = rows.iter().find(|row| row.entry.id == id) else {
            return;
        };
        let target: &NSView = if row.test.isEnabled() {
            &row.test
        } else {
            &row.detail
        };
        target.scrollRectToVisible(target.bounds());
        self.window().makeFirstResponder(Some(target));
    }
    pub(super) fn close(&self) {
        self.window().performClose(None);
    }
    fn blocked(&self, c: &Controller) -> Option<&'static str> {
        let owner = &self.ivars().owner;
        if self.ivars().closed.get() || owner.ivars().quitting.get() {
            Some("窗口或应用正在关闭。")
        } else if owner.settings_locked() {
            Some("请先关闭设置窗口。")
        } else if owner.ivars().permission_rx.borrow().is_some() {
            Some("正在检查权限。")
        } else if owner.ivars().pending_hotkey.borrow().is_some() {
            Some("正在更新快捷键。")
        } else if owner.ivars().control.borrow().preparing() {
            Some("正在准备听写。")
        } else if c.discovering() {
            Some("正在刷新来源。")
        } else if c.source_tests.busy() {
            Some("请等待来源测试和清理结束。")
        } else if c.busy() {
            Some("请等待当前操作结束。")
        } else {
            None
        }
    }
    fn start(&self, ids: Vec<String>) {
        self.ivars().owner.with_controller(|c| {
            if self.blocked(c).is_some() {
                return;
            }
            if let Err(error) = c.start_source_tests(&ids) {
                c.message = error;
            }
        });
        self.refresh();
        self.ivars().owner.refresh();
    }
    fn button(
        &self,
        view: &NSView,
        title: &str,
        action: objc2::runtime::Sel,
        frame: NSRect,
    ) -> Retained<NSButton> {
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(title),
                Some(self),
                Some(action),
                self.mtm(),
            )
        };
        button.setFrame(frame);
        view.addSubview(&button);
        button
    }
    pub(super) fn refresh(&self) {
        if self.ivars().closed.get() {
            return;
        }
        let owner = &self.ivars().owner;
        let slot = owner.ivars().controller.borrow();
        let Some(c) = slot.as_ref() else {
            return;
        };
        let blocked = self.blocked(c);
        let changed = {
            let rows = self.ivars().rows.borrow();
            rows.len() != c.catalog.entries.len()
                || rows
                    .iter()
                    .zip(&c.catalog.entries)
                    .any(|(row, entry)| row.entry != *entry)
        };
        if changed {
            let scroll = self.ivars().scroll.get().unwrap();
            let width = scroll.contentSize().width;
            let height = (c.catalog.entries.len() as f64 * 140.).max(scroll.contentSize().height);
            let view =
                NSView::initWithFrame(NSView::alloc(self.mtm()), rect(0., 0., width, height));
            let mut rows = Vec::new();
            for (index, entry) in c.catalog.entries.iter().enumerate() {
                let y = height - (index + 1) as f64 * 140.;
                let title = owner.label(
                    &view,
                    &entry.title,
                    rect(8., y + 108., width - 116., 21.),
                    13.,
                );
                title.setToolTip(Some(&NSString::from_str(&entry.id)));
                let destination = kind(entry);
                let route = owner.label(
                    &view,
                    &destination,
                    rect(8., y + 87., width - 116., 20.),
                    11.,
                );
                route.setToolTip(Some(&NSString::from_str(&destination)));
                let result =
                    owner.label(&view, "未测试", rect(8., y + 65., width - 116., 22.), 11.);
                let test = self.button(
                    &view,
                    "测试",
                    sel!(testProbeRow:),
                    rect(width - 96., y + 87., 82., 30.),
                );
                let detail_scroll = NSTextView::scrollableTextView(self.mtm());
                detail_scroll.setFrame(rect(8., y + 6., width - 22., 55.));
                detail_scroll.setBorderType(NSBorderType::BezelBorder);
                let detail = detail_scroll
                    .documentView()
                    .unwrap()
                    .downcast::<NSTextView>()
                    .unwrap();
                detail.setEditable(false);
                detail.setSelectable(true);
                detail.setRichText(false);
                detail.setAutomaticLinkDetectionEnabled(false);
                detail.setFont(Some(&NSFont::systemFontOfSize(12.)));
                detail.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
                    "voiceport.source-test.details.{}",
                    entry.id
                ))));
                detail.setAccessibilityLabel(Some(&NSString::from_str(&format!(
                    "{}（{}）的测试详情",
                    entry.title, entry.id
                ))));
                view.addSubview(&detail_scroll);
                test.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
                    "voiceport.source-test.{}",
                    entry.id
                ))));
                test.setAccessibilityLabel(Some(&NSString::from_str(&format!(
                    "使用内置样例测试{}（{}）",
                    entry.title, entry.id
                ))));
                rows.push(Row {
                    entry: entry.clone(),
                    result,
                    test,
                    detail,
                });
            }
            for old in self.ivars().rows.replace(rows) {
                old.detail.setString(ns_string!(""));
                old.result.setToolTip(None);
                old.test.setEnabled(false);
                old.result.setStringValue(ns_string!(""));
            }
            scroll.setDocumentView(Some(&view));
            // Rebuild only when catalog identities/configuration actually change.
            view.scrollPoint(NSPoint::new(0., height));
            let rows = self.ivars().rows.borrow();
            let mut keys: Vec<&NSView> = vec![
                self.ivars().all.get().unwrap(),
                self.ivars().cancel.get().unwrap(),
                self.ivars().done.get().unwrap(),
            ];
            for row in rows.iter() {
                keys.extend([&*row.test as &NSView, &*row.detail]);
            }
            for (view, next) in keys.iter().zip(keys.iter().cycle().skip(1)) {
                unsafe { view.setNextKeyView(Some(next)) };
            }
        }
        let mut any_available = false;
        let mut stale = false;
        for row in self.ivars().rows.borrow().iter() {
            let current = row.entry.current();
            let result = c.source_tests.row(&row.entry);
            any_available |= current.is_ok();
            stale |= current.is_err() && result.is_some();
            let (text, detail) = presentation(&row.entry, current, result, blocked);
            if row.result.stringValue().to_string() != text {
                row.result.setStringValue(&NSString::from_str(&text));
            }
            let help = NSString::from_str(&detail);
            row.result.setToolTip(Some(&help));
            let enabled = blocked.is_none() && current.is_ok();
            if !enabled && self.window().firstResponder().as_deref() == Some(&****row.test) {
                self.window().makeFirstResponder(Some(&row.detail));
            }
            row.test.setEnabled(enabled);
            if *row.detail.string() != *help {
                row.detail.setString(&help);
                row.detail
                    .scrollRangeToVisible(objc2_foundation::NSRange::new(0, 0));
            }
        }
        let all = self.ivars().all.get().unwrap();
        all.setEnabled(blocked.is_none() && any_available);
        let reason =
            blocked.or_else(|| (!any_available).then_some("没有可测试的来源，请查看各行详情。"));
        all.setAccessibilityHelp(reason.map(NSString::from_str).as_deref());
        self.ivars()
            .cancel
            .get()
            .unwrap()
            .setEnabled(c.source_tests.busy());
        let summary = if c.discovering() {
            "正在刷新来源…".into()
        } else if stale && !c.source_tests.busy() {
            format!(
                "部分来源当前不可用 · 历史记录：{}",
                c.source_tests.summary()
            )
        } else {
            c.source_tests.summary()
        };
        let summary = match self.ivars().located_id.borrow().as_deref() {
            Some(id) => match c.catalog.entries.iter().find(|e| e.id == id) {
                Some(entry) => format!("已定位：{}（{}） · {summary}", entry.title, entry.id),
                None => format!("定位的来源已变化 · {summary}"),
            },
            None => summary,
        };
        let field = self.ivars().summary.get().unwrap();
        let summary = NSString::from_str(&summary);
        if *field.stringValue() != *summary {
            field.setStringValue(&summary);
            field.setToolTip(Some(&summary));
        }
    }
}
fn presentation(
    entry: &Entry,
    current: Result<&SessionSource, &str>,
    result: Option<&crate::source_tests::ProbeResult>,
    blocked: Option<&str>,
) -> (String, String) {
    if let Err(error) = current {
        return ("当前不可用".into(), format!("当前不可用：{error}"));
    }
    let (text, mut detail) = match result {
        Some(result) => (result.display(), result.detail.clone()),
        None => ("未测试 · 耗时 —".into(), entry.detail.clone()),
    };
    if let Some(reason) = blocked {
        detail = format!("暂时无法测试：{reason}\n{detail}");
    }
    (text, detail)
}

fn kind(entry: &Entry) -> String {
    match &entry.source {
        Ok(SessionSource::ChatGpt) => Destination::ChatGpt.summary(),
        Ok(SessionSource::Local(_)) => Destination::OnDevice.summary(),
        Ok(SessionSource::Plugin(plugin)) => {
            Destination::configured(Some(&plugin.manifest), Some(&plugin.source)).summary()
        }
        Err(_) => format!("未就绪 · {}", entry.detail),
    }
}
pub(super) fn show(owner: &Delegate) {
    show_panel(owner, None);
}
pub(super) fn show_located(owner: &Delegate, id: &str) {
    show_panel(owner, Some(id));
}
fn show_panel(owner: &Delegate, id: Option<&str>) {
    let existing = owner.ivars().source_probe_panel.borrow().clone();
    if let Some(panel) = existing {
        panel.bring_forward();
        if let Some(id) = id {
            panel.locate(id);
        } else {
            panel.ivars().located_id.borrow_mut().take();
            panel.refresh();
        }
        return;
    }
    let panel = build(owner);
    *owner.ivars().source_probe_panel.borrow_mut() = Some(panel.clone());
    panel.refresh();
    panel.window().center();
    panel.bring_forward();
    if let Some(id) = id {
        panel.locate(id);
    }
}

fn build(owner: &Delegate) -> Retained<Panel> {
    let panel = Panel::alloc(owner.mtm()).set_ivars(PanelState {
        owner: owner.retain(),
        window: OnceCell::new(),
        scroll: OnceCell::new(),
        all: OnceCell::new(),
        cancel: OnceCell::new(),
        summary: OnceCell::new(),
        done: OnceCell::new(),
        rows: RefCell::new(Vec::new()),
        closed: Cell::new(false),
        located_id: RefCell::new(None),
    });
    let panel: Retained<Panel> = unsafe { msg_send![super(panel), init] };
    let screen = NSScreen::mainScreen(owner.mtm()).map(|s| s.visibleFrame().size);
    let width = screen.map_or(700., |s| 700f64.min((s.width - 32.).max(400.)));
    let height = screen.map_or(480., |s| 480f64.min((s.height - 72.).max(300.)));
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(owner.mtm()),
            rect(0., 0., width, height),
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe {
        window.setReleasedWhenClosed(false);
    }
    window.setAutorecalculatesKeyViewLoop(false);
    window.setTitle(ns_string!("转写来源测试"));
    window.setDelegate(Some(ProtocolObject::from_ref(&*panel)));
    let view = window.contentView().unwrap();
    let all = panel.button(
        &view,
        "测试可用来源",
        sel!(testAllProbes:),
        rect(16., height - 48., 128., 30.),
    );
    all.setAccessibilityIdentifier(Some(ns_string!("voiceport.source-tests.all")));
    let cancel = panel.button(
        &view,
        "取消 / 检查清理",
        sel!(cancelProbes:),
        rect(152., height - 48., 144., 30.),
    );
    cancel.setAccessibilityIdentifier(Some(ns_string!("voiceport.source-tests.cancel")));
    let done = panel.button(
        &view,
        "关闭",
        sel!(closeSourceProbes:),
        rect(width - 96., height - 48., 80., 30.),
    );
    done.setKeyEquivalent(ns_string!("\u{1b}"));
    let summary = owner.label(
        &view,
        "未开始测试",
        rect(16., height - 82., width - 32., 30.),
        11.,
    );
    let scroll = NSScrollView::initWithFrame(
        NSScrollView::alloc(owner.mtm()),
        rect(16., 78., width - 32., height - 164.),
    );
    scroll.setHasVerticalScroller(true);
    scroll.setAutohidesScrollers(true);
    view.addSubview(&scroll);
    owner.caption(&view, "点击测试会发送内置 1 秒静音样例；本地模型在本机解码，云端或适配器可能产生用量。不会录音、切换来源或输入文字。", rect(16., 36., width - 32., 35.));
    owner.caption(&view, "显示样例总耗时（含认证、连接或模型加载），不是网络 ping。30 秒后请求取消；静音样例不验证识别质量。", rect(16., 8., width - 32., 29.));
    panel.ivars().done.set(done).ok();
    panel.ivars().all.set(all).ok();
    panel.ivars().cancel.set(cancel).ok();
    panel.ivars().summary.set(summary).ok();
    panel.ivars().scroll.set(scroll).ok();
    panel.ivars().window.set(window).ok();
    panel
}

#[cfg(debug_assertions)]
pub(super) fn verify_offscreen(mtm: MainThreadMarker) {
    let owner = Delegate::new(mtm);
    let mut controller = Controller::new();
    let model = crate::local_runtime::gguf::fixture::Fixture::new();
    let entry = model.entry();
    let mut missing = entry.clone();
    missing.id = "fixture-disabled".into();
    missing.source = Err("合成来源未配置。".into());
    controller.catalog.entries = vec![entry.clone(), missing];
    *owner.ivars().controller.borrow_mut() = Some(controller);
    let panel = build(&owner);
    let window = panel.window();
    panel.refresh();
    let rows = panel.ivars().rows.borrow();
    let first = &rows[0];
    let second = &rows[1];
    assert!(first.test.isEnabled() && !second.test.isEnabled());
    assert!(first.detail.isSelectable() && !first.detail.isEditable());
    assert!(
        second
            .detail
            .string()
            .to_string()
            .contains("合成来源未配置。")
    );
    let first_view: &NSView = &first.detail;
    let second_view: &NSView = &second.detail;
    assert_eq!(
        unsafe { first_view.nextValidKeyView() }.as_deref(),
        Some(second_view)
    );
    assert!(window.makeFirstResponder(Some(first_view)));
    window.selectNextKeyView(None);
    let responder: &NSResponder = second_view;
    assert_eq!(window.firstResponder().as_deref(), Some(responder));
    let old = first.detail.clone();
    drop(rows);
    owner.ivars().managing_sources.set(true);
    panel.refresh();
    assert!(old.string().to_string().contains("请先关闭设置窗口"));
    owner.ivars().managing_sources.set(false);
    model.replace();
    let reason = entry.current().unwrap_err();
    panel.locate(&entry.id);
    assert!(old.string().to_string().contains(reason));
    assert_eq!(window.firstResponder().as_deref(), Some(&****old));
    assert!(!panel.ivars().all.get().unwrap().isEnabled());
    owner.with_controller(|c| {
        assert_eq!(c.source_tests.generation(), 0);
        assert!(!c.source_tests.busy());
        c.catalog.entries[0].source = Err("新配置不可用。".into());
    });
    panel.refresh();
    assert_eq!(old.string().length(), 0);
    assert!(
        panel.ivars().rows.borrow()[0]
            .detail
            .string()
            .to_string()
            .contains("新配置不可用。")
    );
    assert!(!window.isVisible());
    window.setDelegate(None);
    window.close();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source_tests::{SourceTests, Status};
    use std::time::{Duration, Instant};

    fn completed_probe(entry: &Entry, outcome: Result<(), &'static str>) -> SourceTests {
        let mut tests = SourceTests::with_executor(Duration::from_secs(5), move |_, _, _, _| {
            outcome.map_err(crate::plugin_process::Failure::from)
        });
        tests.start(vec![entry.clone()], String::new()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while tests.busy() && Instant::now() < deadline {
            tests.poll();
            std::thread::yield_now();
        }
        assert!(!tests.busy());
        tests
    }

    #[test]
    fn current_gguf_error_overrides_success_without_rediscovery() {
        let model = crate::local_runtime::gguf::fixture::Fixture::new();
        let entry = model.entry();
        let tests = completed_probe(&entry, Ok(()));
        let result = tests.row(&entry).unwrap();
        assert_eq!(result.status, Status::Success);
        assert!(
            presentation(&entry, entry.current(), Some(result), None)
                .0
                .contains("测试通过")
        );
        model.replace();
        let reason = entry.current().unwrap_err();
        let (text, detail) = presentation(&entry, entry.current(), Some(result), None);
        assert_eq!(text, "当前不可用");
        assert!(detail.contains(reason));
        assert_eq!(tests.generation(), 1);
    }

    #[test]
    fn failed_probe_detail_is_readable_until_configuration_changes() {
        let model = crate::local_runtime::gguf::fixture::Fixture::new();
        let mut entry = model.entry();
        let tests = completed_probe(&entry, Err("合成连接失败，请检查服务配置。"));
        let result = tests.row(&entry).unwrap();
        assert_eq!(result.status, Status::Failed);
        let (text, detail) = presentation(&entry, entry.current(), Some(result), None);
        assert!(text.contains("测试失败"));
        assert_eq!(detail, result.detail);
        entry.detail = "新配置".into();
        assert!(tests.row(&entry).is_none());
        assert_eq!(
            presentation(&entry, entry.current(), tests.row(&entry), None).1,
            "新配置"
        );
    }
}
