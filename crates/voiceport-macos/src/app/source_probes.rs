//! All catalog sources, explicit sample requests, stable row identities.
use super::{source_manager::destination::Destination, *};
use crate::local_models::{Entry, SessionSource};
use objc2::Message;

struct Row {
    entry: Entry,
    result: Retained<NSTextField>,
    test: Retained<NSButton>,
    details: Retained<NSButton>,
}
pub(super) struct PanelState {
    owner: Retained<Delegate>,
    window: OnceCell<Retained<NSWindow>>,
    scroll: OnceCell<Retained<NSScrollView>>,
    all: OnceCell<Retained<NSButton>>,
    cancel: OnceCell<Retained<NSButton>>,
    summary: OnceCell<Retained<NSTextField>>,
    detail: OnceCell<Retained<NSTextView>>,
    selected: RefCell<Option<Entry>>,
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
        #[unsafe(method(showProbeDetails:))]
        fn show_details(&self, sender: &NSButton) {
            let entry = self.ivars().rows.borrow().iter()
                .find(|row| &*row.details == sender)
                .map(|row| row.entry.clone());
            if let Some(entry) = entry {
                *self.ivars().selected.borrow_mut() = Some(entry);
                self.refresh();
                self.window().makeFirstResponder(Some(self.ivars().detail.get().unwrap()));
            }
        }
        #[unsafe(method(testProbeRow:))]
        fn test_row(&self, sender: &NSButton) {
            let id = usize::try_from(sender.tag()).ok()
                .and_then(|index| self.ivars().rows.borrow().get(index).filter(|row| &*row.test == sender).map(|row| row.entry.id.clone()));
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
        row.test.scrollRectToVisible(row.test.bounds());
        let target = if row.test.isEnabled() {
            &row.test
        } else {
            &row.details
        };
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
            let height = (c.catalog.entries.len() as f64 * 82.).max(scroll.contentSize().height);
            let view =
                NSView::initWithFrame(NSView::alloc(self.mtm()), rect(0., 0., width, height));
            let mut rows = Vec::new();
            for (index, entry) in c.catalog.entries.iter().enumerate() {
                let y = height - (index + 1) as f64 * 82.;
                let title = owner.label(
                    &view,
                    &entry.title,
                    rect(8., y + 49., width - 116., 21.),
                    13.,
                );
                title.setToolTip(Some(&NSString::from_str(&entry.id)));
                let destination = kind(entry);
                let route = owner.label(
                    &view,
                    &destination,
                    rect(8., y + 28., width - 116., 20.),
                    11.,
                );
                route.setToolTip(Some(&NSString::from_str(&destination)));
                let result = owner.label(&view, "未测试", rect(8., y + 6., width - 116., 22.), 11.);
                let test = self.button(
                    &view,
                    "测试",
                    sel!(testProbeRow:),
                    rect(width - 96., y + 28., 82., 30.),
                );
                let details = self.button(
                    &view,
                    "详情",
                    sel!(showProbeDetails:),
                    rect(width - 96., y + 1., 82., 28.),
                );
                details.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
                    "voiceport.source-test.details.{}",
                    entry.id
                ))));
                details.setAccessibilityLabel(Some(&NSString::from_str(&format!(
                    "查看{}（{}）的测试详情",
                    entry.title, entry.id
                ))));
                test.setTag(index as isize);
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
                    details,
                });
            }
            *self.ivars().rows.borrow_mut() = rows;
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
                keys.extend([&*row.test as &NSView, &*row.details]);
            }
            keys.push(self.ivars().detail.get().unwrap());
            for (view, next) in keys.iter().zip(keys.iter().cycle().skip(1)) {
                unsafe { view.setNextKeyView(Some(next)) };
            }
            self.ivars().selected.borrow_mut().take();
        }
        let mut any_available = false;
        let mut selected_detail = None;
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
            row.details.setAccessibilityHelp(Some(&help));
            row.test.setEnabled(blocked.is_none() && current.is_ok());
            if self.ivars().selected.borrow().as_ref() == Some(&row.entry) {
                selected_detail =
                    Some(format!("{}（{}）\n{detail}", row.entry.title, row.entry.id));
            }
        }
        let field = self.ivars().detail.get().unwrap();
        let detail = selected_detail
            .as_deref()
            .unwrap_or("选择一行的「详情」查看测试结果或无法测试的原因。");
        if field.string().to_string() != detail {
            field.setString(&NSString::from_str(detail));
            field.scrollRangeToVisible(objc2_foundation::NSRange::new(0, 0));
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
        } else if stale {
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
        detail: OnceCell::new(),
        selected: RefCell::new(None),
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
        rect(16., 158., width - 32., height - 244.),
    );
    scroll.setHasVerticalScroller(true);
    scroll.setAutohidesScrollers(true);
    view.addSubview(&scroll);
    owner.caption(&view, "点击测试会发送内置 1 秒静音样例；本地模型在本机解码，云端或适配器可能产生用量。不会录音、切换来源或输入文字。", rect(16., 36., width - 32., 35.));
    owner.caption(&view, "显示样例总耗时（含认证、连接或模型加载），不是网络 ping。30 秒后请求取消；静音样例不验证识别质量。", rect(16., 8., width - 32., 29.));
    let detail_scroll = NSTextView::scrollableTextView(owner.mtm());
    detail_scroll.setFrame(rect(16., 78., width - 32., 74.));
    detail_scroll.setBorderType(NSBorderType::BezelBorder);
    let detail = detail_scroll
        .documentView()
        .unwrap()
        .downcast::<NSTextView>()
        .unwrap();
    detail.setEditable(false);
    detail.setSelectable(true);
    detail.setAccessibilityLabel(Some(ns_string!("来源测试详情")));
    view.addSubview(&detail_scroll);
    panel.ivars().done.set(done).ok();
    panel.ivars().detail.set(detail).ok();
    panel.ivars().all.set(all).ok();
    panel.ivars().cancel.set(cancel).ok();
    panel.ivars().summary.set(summary).ok();
    panel.ivars().scroll.set(scroll).ok();
    panel.ivars().window.set(window).ok();
    panel
}
