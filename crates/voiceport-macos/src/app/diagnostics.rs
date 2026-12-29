//! Native viewer for retained local trace summaries. It reads the same bounded
//! journals as the offline CLI and never stores transcript or target content.
use super::*;
use objc2::{Message, rc::Weak};
use objc2_foundation::{NSDate, NSDateFormatter, NSDateFormatterStyle, NSIndexSet, NSNotification};
use std::time::{Duration, Instant};
use voiceport_control::trace::{
    self, TraceId,
    history::{self, Entry},
};

const MAX_ROWS: usize = 200;
const CELL_HORIZONTAL_INSET: f64 = 2.;
const CELL_HORIZONTAL_PADDING: f64 = CELL_HORIZONTAL_INSET * 2.;
const LABEL_FONT_SIZE: f64 = 11.;
const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

struct TableIvars {
    rows: RefCell<Vec<Entry>>,
    owner: Weak<Page>,
    replacing: Cell<bool>,
    reloads: Cell<usize>,
}

define_class!(
    #[unsafe(super = NSTableView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = TableIvars]
    struct TraceTable;
    unsafe impl NSObjectProtocol for TraceTable {}
    unsafe impl NSControlTextEditingDelegate for TraceTable {}

    unsafe impl NSTableViewDataSource for TraceTable {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _table: &NSTableView) -> isize {
            self.ivars().rows.borrow().len() as isize
        }
    }

    unsafe impl NSTableViewDelegate for TraceTable {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn view_for_row(
            &self,
            _table: &NSTableView,
            column: Option<&NSTableColumn>,
            index: isize,
        ) -> Option<Retained<NSView>> {
            let rows = self.ivars().rows.borrow();
            column.zip(rows.get(index as usize)).map(|(column, entry)| {
                let id = column.identifier().to_string();
                let (text, color, middle) = match id.as_str() {
                    "time" => (time_label(entry.started_unix_ms), None, false),
                    "trace" => (entry.trace_id.to_string(), None, true),
                    "stage" => (stage_label(entry), None, false),
                    "result" => (
                        result_label(entry),
                        entry.failed.then(NSColor::systemRedColor),
                        false,
                    ),
                    _ => (
                        entry.transcription_failure.map_or_else(
                            || target_label(entry.target),
                            |failure| {
                                use voiceport_control::trace::TranscriptionSource::*;
                                match failure.source {
                                    Chatgpt => "ChatGPT",
                                    HttpPlugin => "HTTP 插件",
                                    JsonlPlugin => "外部程序",
                                    OnDevice => "本机模型",
                                }
                                .into()
                            },
                        ),
                        None,
                        false,
                    ),
                };
                let cell = NSTableCellView::initWithFrame(
                    NSTableCellView::alloc(self.mtm()),
                    rect(0., 0., column.width(), 26.),
                );
                let title = NSString::from_str(&text);
                let label = NSTextField::labelWithString(&title, self.mtm());
                label.setFrame(rect(
                    CELL_HORIZONTAL_INSET,
                    3.,
                    column.width() - CELL_HORIZONTAL_PADDING,
                    20.,
                ));
                label.setFont(Some(&NSFont::systemFontOfSize(LABEL_FONT_SIZE)));
                label.setLineBreakMode(if middle {
                    NSLineBreakMode::ByTruncatingMiddle
                } else {
                    NSLineBreakMode::ByTruncatingTail
                });
                label.setMaximumNumberOfLines(1);
                label.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
                if let Some(color) = color {
                    label.setTextColor(Some(&color));
                }
                label.setToolTip(Some(&title));
                cell.addSubview(&label);
                unsafe { cell.setTextField(Some(&label)) };
                cell.into_super()
            })
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn selection_changed(&self, _notification: &NSNotification) {
            if !self.ivars().replacing.get()
                && let Some(owner) = self.ivars().owner.load()
            {
                owner.update_selection();
            }
        }
    }
);

impl TraceTable {
    fn new(mtm: MainThreadMarker, width: f64, owner: &Page) -> Retained<Self> {
        let table = Self::alloc(mtm).set_ivars(TableIvars {
            rows: RefCell::new(Vec::new()),
            owner: Weak::from_retained(&owner.retain()),
            replacing: Cell::new(false),
            reloads: Cell::new(0),
        });
        let table: Retained<Self> =
            unsafe { msg_send![super(table), initWithFrame: rect(0., 0., width, 0.)] };
        table.setStyle(NSTableViewStyle::Plain);
        table.setRowSizeStyle(NSTableViewRowSizeStyle::Custom);
        table.setRowHeight(26.);
        table.setIntercellSpacing(NSSize::new(0., 0.));
        table.setUsesAlternatingRowBackgroundColors(true);
        table.setAllowsEmptySelection(true);
        table.setAllowsMultipleSelection(false);
        table.setAllowsColumnReordering(false);
        table.setAllowsColumnResizing(false);
        table.setColumnAutoresizingStyle(NSTableViewColumnAutoresizingStyle::NoColumnAutoresizing);
        table.setAccessibilityIdentifier(Some(ns_string!("voiceport.diagnostics.table")));
        table.setAccessibilityLabel(Some(ns_string!("本地 Trace 记录")));
        let [time, trace, stage, result, target] = column_widths(width);
        let columns = [
            ("time", "时间", time),
            ("trace", "Trace ID", trace),
            ("stage", "类型 / 阶段", stage),
            ("result", "结果 / 原因", result),
            ("target", "目标 / 路由", target),
        ];
        for (id, title, column_width) in columns {
            let column = NSTableColumn::initWithIdentifier(
                NSTableColumn::alloc(mtm),
                &NSString::from_str(id),
            );
            column.setTitle(&NSString::from_str(title));
            column.setMinWidth(0.);
            column.setWidth(column_width);
            column.setEditable(false);
            table.addTableColumn(&column);
        }
        unsafe {
            table.setDataSource(Some(ProtocolObject::from_ref(&*table)));
            table.setDelegate(Some(ProtocolObject::from_ref(&*table)));
        }
        table
    }

    fn set_rows(&self, rows: Vec<Entry>) {
        if self.ivars().rows.borrow().as_slice() == rows.as_slice() {
            return;
        }
        let selected = self.selected_trace();
        self.ivars().replacing.set(true);
        self.ivars().rows.replace(rows);
        self.reloadData();
        if let Some(owner) = self.ivars().owner.load() {
            owner.reflow_columns();
        }
        self.ivars().reloads.set(self.ivars().reloads.get() + 1);
        let restored = selected.and_then(|trace_id| {
            self.ivars()
                .rows
                .borrow()
                .iter()
                .position(|entry| entry.trace_id == trace_id)
        });
        match restored {
            Some(index) => {
                self.selectRowIndexes_byExtendingSelection(
                    &NSIndexSet::indexSetWithIndex(index),
                    false,
                );
                self.scrollRowToVisible(index as isize);
            }
            None => unsafe { self.deselectAll(None) },
        }
        self.ivars().replacing.set(false);
        if let Some(owner) = self.ivars().owner.load() {
            owner.update_selection();
        }
    }

    fn selected_trace(&self) -> Option<TraceId> {
        let row = self.selectedRow();
        usize::try_from(row).ok().and_then(|index| {
            self.ivars()
                .rows
                .borrow()
                .get(index)
                .map(|entry| entry.trace_id)
        })
    }
}

struct ScrollIvars {
    owner: Weak<Page>,
}

define_class!(
    #[unsafe(super = NSScrollView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = ScrollIvars]
    struct TraceScroll;
    unsafe impl NSObjectProtocol for TraceScroll {}

    impl TraceScroll {
        #[unsafe(method(tile))]
        fn tile(&self) {
            let _: () = unsafe { msg_send![super(self), tile] };
            if let Some(owner) = self.ivars().owner.load() {
                owner.fit_columns_to_visible_width();
            }
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            let _: () = unsafe { msg_send![super(self), layout] };
            if let Some(owner) = self.ivars().owner.load() {
                owner.fit_columns_to_visible_width();
            }
        }
    }
);

impl TraceScroll {
    fn new(mtm: MainThreadMarker, frame: NSRect, owner: &Page) -> Retained<Self> {
        let scroll = Self::alloc(mtm).set_ivars(ScrollIvars {
            owner: Weak::from_retained(&owner.retain()),
        });
        unsafe { msg_send![super(scroll), initWithFrame: frame] }
    }

    fn reflow(&self) {
        let _: () = unsafe { msg_send![self, tile] };
    }
}

struct Controls {
    table: Retained<TraceTable>,
    scroll: Retained<TraceScroll>,
    empty: Retained<NSTextField>,
    notice: Retained<NSTextField>,
    path: Retained<NSTextField>,
    feedback: Retained<NSTextField>,
    filter: Retained<NSPopUpButton>,
    refresh: Retained<NSButton>,
    copy: Retained<NSButton>,
    open: Retained<NSButton>,
}

#[derive(Clone, Copy)]
enum FeedbackScope {
    Page,
    Selection(Option<TraceId>),
}

pub(super) struct PageIvars {
    owner: Weak<Delegate>,
    feedback_scope: Cell<FeedbackScope>,
    controls: OnceCell<Controls>,
    entries: RefCell<Vec<Entry>>,
    errors_only: Cell<bool>,
    last_refresh: Cell<Option<Instant>>,
    last_error: RefCell<Option<&'static str>>,
    fitting: Cell<bool>,
    #[cfg(debug_assertions)]
    fixture_open: Cell<bool>,
    #[cfg(debug_assertions)]
    fixture_opened: RefCell<Option<std::path::PathBuf>>,
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = PageIvars]
    pub(super) struct Page;

    impl Page {
        #[unsafe(method(viewDidUnhide))]
        fn view_did_unhide(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidUnhide] };
            self.refresh(true);
        }

        #[unsafe(method(refreshDiagnostics:))]
        fn refresh_action(&self, _sender: Option<&AnyObject>) {
            self.refresh(true);
        }

        #[unsafe(method(filterDiagnostics:))]
        fn filter_action(&self, sender: &NSPopUpButton) {
            self.apply_filter(sender.indexOfSelectedItem() == 1);
        }

        #[unsafe(method(copyDiagnosticTrace:))]
        fn copy_action(&self, _sender: Option<&AnyObject>) {
            let Some(owner) = self.ivars().owner.load() else {
                return;
            };
            let selected = self.controls().table.selected_trace();
            self.ivars().feedback_scope.set(FeedbackScope::Selection(selected));
            let Some(trace_id) = selected else {
                self.set_feedback("请先选择一条 Trace 记录");
                return;
            };
            let copied = owner.copy_dictation_text(&trace_id.to_string());
            self.set_feedback(if copied {
                "已复制 Trace ID"
            } else {
                "复制失败，请手动选择 Trace ID"
            });
        }

        #[unsafe(method(openDiagnosticLogs:))]
        fn open_action(&self, _sender: Option<&AnyObject>) {
            self.ivars().feedback_scope.set(FeedbackScope::Page);
            let Some(directory) = diagnostics_directory() else {
                self.set_feedback("无法确定本地日志目录");
                return;
            };
            let target = if directory.is_dir() {
                directory
            } else if directory.parent().is_some_and(std::path::Path::is_dir) {
                directory.parent().unwrap().to_path_buf()
            } else {
                self.set_feedback("日志目录尚未创建");
                return;
            };
            #[cfg(debug_assertions)]
            if self.ivars().fixture_open.get() {
                self.ivars().fixture_opened.replace(Some(target));
                self.set_feedback("已打开日志位置");
                return;
            }
            let url = objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str(
                target.to_string_lossy().as_ref(),
            ));
            if NSWorkspace::sharedWorkspace().openURL(&url) {
                self.set_feedback("已打开日志位置");
            } else {
                self.set_feedback("无法打开日志位置");
            }
        }
    }
);

impl Page {
    pub(super) fn build(owner: &Delegate, frame: NSRect) -> Retained<Self> {
        let mtm = owner.mtm();
        let page = Self::alloc(mtm).set_ivars(PageIvars {
            owner: Weak::from_retained(&owner.retain()),
            feedback_scope: Cell::new(FeedbackScope::Page),
            controls: OnceCell::new(),
            entries: RefCell::new(Vec::new()),
            errors_only: Cell::new(false),
            last_refresh: Cell::new(None),
            last_error: RefCell::new(None),
            fitting: Cell::new(false),
            #[cfg(debug_assertions)]
            fixture_open: Cell::new(false),
            #[cfg(debug_assertions)]
            fixture_opened: RefCell::new(None),
        });
        let page: Retained<Self> = unsafe { msg_send![super(page), initWithFrame: frame] };
        let width = frame.size.width;
        let height = frame.size.height;
        let top = NSAutoresizingMaskOptions::ViewMinYMargin;
        let wide = NSAutoresizingMaskOptions::ViewWidthSizable;
        page.setAutoresizingMask(wide | NSAutoresizingMaskOptions::ViewHeightSizable);
        page.setAccessibilityIdentifier(Some(ns_string!("voiceport.workbench.diagnostics")));

        let title = owner.label(&page, "诊断记录", rect(16., height - 38., 120., 24.), 17.);
        title.setFont(Some(&NSFont::systemFontOfSize_weight(17., unsafe {
            NSFontWeightSemibold
        })));
        title.setAutoresizingMask(top);
        let filter = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            rect(width - 146., height - 40., 130., 28.),
            false,
        );
        filter.setAutoresizingMask(top | NSAutoresizingMaskOptions::ViewMinXMargin);
        filter.addItemWithTitle(ns_string!("全部记录"));
        filter.addItemWithTitle(ns_string!("仅错误"));
        unsafe {
            filter.setTarget(Some(&page));
            filter.setAction(Some(sel!(filterDiagnostics:)));
        }
        filter.setAccessibilityLabel(Some(ns_string!("筛选诊断记录")));
        filter.setAccessibilityIdentifier(Some(ns_string!("voiceport.diagnostics.filter")));
        page.addSubview(&filter);

        let path = owner.caption(&page, "", rect(16., height - 60., width - 32., 17.));
        path.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        path.setMaximumNumberOfLines(1);
        path.setAutoresizingMask(top | wide);
        path.setAccessibilityIdentifier(Some(ns_string!("voiceport.diagnostics.path")));

        let refresh = owner.button(
            &page,
            "刷新",
            sel!(refreshDiagnostics:),
            16.,
            height - 92.,
            64.,
        );
        refresh.setAccessibilityIdentifier(Some(ns_string!("voiceport.diagnostics.refresh")));
        let copy = owner.button(
            &page,
            "复制 Trace ID",
            sel!(copyDiagnosticTrace:),
            88.,
            height - 92.,
            112.,
        );
        copy.setAccessibilityIdentifier(Some(ns_string!("voiceport.diagnostics.copy")));
        let open = owner.button(
            &page,
            "打开日志位置",
            sel!(openDiagnosticLogs:),
            208.,
            height - 92.,
            112.,
        );
        open.setAccessibilityIdentifier(Some(ns_string!("voiceport.diagnostics.open")));
        // Delegate::button targets the Delegate; these selectors live on Page.
        unsafe {
            refresh.setTarget(Some(&page));
            copy.setTarget(Some(&page));
            open.setTarget(Some(&page));
        }
        let feedback = owner.caption(&page, "", rect(328., height - 86., width - 344., 17.));
        feedback.setAlignment(NSTextAlignment::Right);
        feedback.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        feedback.setMaximumNumberOfLines(1);
        feedback.setAutoresizingMask(top | wide);
        feedback.setAccessibilityIdentifier(Some(ns_string!("voiceport.diagnostics.feedback")));

        let scroll = TraceScroll::new(
            mtm,
            rect(16., 28., width - 32., (height - 124.).max(1.)),
            &page,
        );
        scroll.setAutoresizingMask(wide | NSAutoresizingMaskOptions::ViewHeightSizable);
        scroll.setHasVerticalScroller(true);
        scroll.setHasHorizontalScroller(false);
        scroll.setAutohidesScrollers(true);
        scroll.setDrawsBackground(false);
        let table = TraceTable::new(mtm, scroll.contentSize().width, &page);
        scroll.setDocumentView(Some(&table));
        scroll.setAccessibilityIdentifier(Some(ns_string!("voiceport.diagnostics.scroll")));
        page.addSubview(&scroll);

        let empty = owner.label(
            &page,
            "暂无本地 Trace 记录",
            rect(16., 28., width - 32., (height - 124.).max(1.)),
            13.,
        );
        empty.setAlignment(NSTextAlignment::Center);
        empty.setTextColor(Some(&NSColor::secondaryLabelColor()));
        empty.setAutoresizingMask(wide | NSAutoresizingMaskOptions::ViewHeightSizable);
        empty.setAccessibilityIdentifier(Some(ns_string!("voiceport.diagnostics.empty")));
        page.addSubview(&empty);

        let notice = owner.caption(&page, "", rect(16., 6., width - 32., 16.));
        notice.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        notice.setMaximumNumberOfLines(1);
        notice.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMaxYMargin | wide);
        notice.setAccessibilityIdentifier(Some(ns_string!("voiceport.diagnostics.notice")));

        let _ = page.ivars().controls.set(Controls {
            table,
            scroll,
            empty,
            notice,
            path,
            feedback,
            filter,
            refresh,
            copy,
            open,
        });
        page.fit_columns_to_visible_width();
        page.render();
        page
    }

    pub(super) fn key_views(&self) -> [&NSView; 5] {
        let controls = self.controls();
        [
            &controls.filter,
            &controls.table,
            &controls.refresh,
            &controls.copy,
            &controls.open,
        ]
    }

    pub(super) fn refresh_if_visible(&self) {
        if self.isHiddenOrHasHiddenAncestor() {
            return;
        }
        let visible = match self.window() {
            Some(window) => window.isVisible() && !window.isMiniaturized(),
            None => cfg!(debug_assertions) && unsafe { self.superview().is_some() },
        };
        if !visible {
            return;
        }
        self.refresh(false);
    }

    fn refresh(&self, force: bool) {
        let now = Instant::now();
        if !force
            && self
                .ivars()
                .last_refresh
                .get()
                .is_some_and(|last| now.duration_since(last) < REFRESH_INTERVAL)
        {
            return;
        }
        self.ivars().last_refresh.set(Some(now));
        let mut entries = Vec::new();
        let mut error = None;
        if let Some(directory) = diagnostics_directory() {
            if let Some(controls) = self.ivars().controls.get() {
                let path = directory.to_string_lossy();
                controls
                    .path
                    .setStringValue(&NSString::from_str(&format!("日志目录：{path}")));
                controls.path.setToolTip(Some(&NSString::from_str(&path)));
            }
            if !(cfg!(test) && std::env::var_os("VOICEPORT_DIAGNOSTICS_PATH").is_none()) {
                match trace::Journal::for_socket(&control_socket()).records() {
                    Ok(rows) => entries.extend(history::dictation(&rows)),
                    Err(_) => error = Some("听写日志暂不可读"),
                }
                match trace::update::Journal::for_socket(&control_socket()).records() {
                    Ok(rows) => entries.extend(history::update(&rows)),
                    Err(_) => error = Some("更新日志暂不可读"),
                }
                match trace::operations::Journal::for_socket(&control_socket()).records() {
                    Ok(rows) => entries.extend(history::operations(&rows)),
                    Err(_) => error = Some("操作日志暂不可读"),
                }
            }
        } else {
            error = Some("无法确定本地日志目录");
        }
        entries.sort_by(|a, b| {
            b.started_unix_ms
                .cmp(&a.started_unix_ms)
                .then_with(|| b.elapsed_ms.cmp(&a.elapsed_ms))
                .then_with(|| a.trace_id.cmp(&b.trace_id))
        });
        self.ivars().entries.replace(entries);
        self.ivars().last_error.replace(error);
        self.render();
    }

    fn render(&self) {
        let controls = self.controls();
        let entries = self.ivars().entries.borrow();
        let errors_only = self.ivars().errors_only.get();
        let (shown, truncated) = select_rows(&entries, errors_only);
        let empty = shown.is_empty();
        controls.table.set_rows(shown);
        controls.empty.setHidden(!empty);
        controls.empty.setStringValue(if errors_only {
            ns_string!("当前筛选没有错误记录")
        } else {
            ns_string!("暂无本地 Trace 记录")
        });
        let mut notice = String::new();
        if let Some(error) = *self.ivars().last_error.borrow() {
            notice.push_str(error);
        }
        if truncated {
            if !notice.is_empty() {
                notice.push_str(" · ");
            }
            notice.push_str(&format!("仅显示最近 {MAX_ROWS} 条，完整记录在日志目录"));
        }
        controls.notice.setStringValue(&NSString::from_str(&notice));
        controls.open.setEnabled(diagnostics_directory().is_some());
        controls
            .filter
            .selectItemAtIndex(if errors_only { 1 } else { 0 });
        self.update_selection();
    }

    fn update_selection(&self) {
        if let Some(controls) = self.ivars().controls.get() {
            let selected = controls.table.selected_trace();
            controls.copy.setEnabled(selected.is_some());
            if let FeedbackScope::Selection(previous) = self.ivars().feedback_scope.get()
                && previous != selected
            {
                self.ivars().feedback_scope.set(FeedbackScope::Page);
                self.set_feedback("");
            }
        }
    }

    fn apply_filter(&self, errors_only: bool) {
        if self.ivars().errors_only.replace(errors_only) != errors_only {
            self.render();
        }
    }

    fn set_feedback(&self, text: &str) {
        self.controls()
            .feedback
            .setStringValue(&NSString::from_str(text));
    }

    fn controls(&self) -> &Controls {
        self.ivars().controls.get().expect("diagnostics controls")
    }

    fn reflow_columns(&self) {
        if let Some(controls) = self.ivars().controls.get() {
            controls.scroll.reflow();
        }
        self.fit_columns_to_visible_width();
    }

    fn fit_columns_to_visible_width(&self) {
        let Some(controls) = self.ivars().controls.get() else {
            return;
        };
        if self.ivars().fitting.replace(true) {
            return;
        }
        let width = controls.scroll.contentSize().width.max(0.);
        let widths = column_widths(width);
        let columns = controls.table.tableColumns();
        let mut changed = (controls.table.frame().size.width - width).abs() > 0.01;
        for (column, column_width) in columns.iter().zip(widths) {
            if (column.width() - column_width).abs() > 0.01 {
                column.setWidth(column_width);
                changed = true;
            }
        }
        if changed {
            let frame = controls.table.frame();
            controls
                .table
                .setFrameSize(NSSize::new(width, frame.size.height));
        }
        self.ivars().fitting.set(false);
    }
}

fn column_widths(width: f64) -> [f64; 5] {
    const TIME: f64 = 114.;
    const STAGE: f64 = 132.;
    const RESULT: f64 = 143.;
    const TARGET: f64 = 69.;
    const MIN_TRACE: f64 = 32.;
    let width = width.max(0.);
    let fixed = TIME + STAGE + RESULT + TARGET;
    let trace = (width - fixed).max(MIN_TRACE);
    let widths = [TIME, trace, STAGE, RESULT, TARGET];
    let total: f64 = widths.iter().sum();
    if total <= width {
        return widths;
    }
    // Narrow widths shrink proportionally, with the last column absorbing the
    // floating point remainder so the columns never exceed the visible width.
    let scale = width / total;
    let time = TIME * scale;
    let trace = trace * scale;
    let stage = STAGE * scale;
    let result = RESULT * scale;
    let target = (width - time - trace - stage - result).max(0.);
    [time, trace, stage, result, target]
}

fn select_rows(entries: &[Entry], errors_only: bool) -> (Vec<Entry>, bool) {
    let filtered: Vec<Entry> = entries
        .iter()
        .filter(|entry| !errors_only || entry.failed)
        .cloned()
        .collect();
    let truncated = filtered.len() > MAX_ROWS;
    (filtered.into_iter().take(MAX_ROWS).collect(), truncated)
}

fn control_socket() -> std::path::PathBuf {
    Delegate::control_path().unwrap_or_else(|_| voiceport_control::transport::default_path())
}

fn diagnostics_directory() -> Option<std::path::PathBuf> {
    let socket = Delegate::control_path().ok()?;
    Some(
        trace::Journal::for_socket(&socket)
            .directory()
            .to_path_buf(),
    )
}

fn time_label(unix_ms: Option<u64>) -> String {
    let Some(ms) = unix_ms else {
        return "—".into();
    };
    let date = NSDate::dateWithTimeIntervalSince1970(ms as f64 / 1_000.);
    NSDateFormatter::localizedStringFromDate_dateStyle_timeStyle(
        &date,
        NSDateFormatterStyle::ShortStyle,
        NSDateFormatterStyle::ShortStyle,
    )
    .to_string()
}

fn stage_label(entry: &Entry) -> String {
    let kind = match entry.kind {
        "update" => match entry.operation {
            "check" => "更新检查",
            "download" => "更新下载",
            "install" => "更新安装",
            _ => "更新",
        },
        "operations" => match entry.operation {
            "file_transcription" => "文件转写",
            "source_test" => "来源测试",
            "microphone_test" => "电平测试",
            "manual_copy" => "手工复制",
            "windows_dictation" => "Windows 听写",
            _ => "操作",
        },
        _ => "听写",
    };
    let stage = match entry.stage {
        "triggered" => "已触发",
        "stop_requested" => "请求停止",
        "cancel_requested" => "请求取消",
        "capture_started" => "开始采集",
        "capture_sealed" => "采集结束",
        "transcription_started" => "开始转写",
        "transcription" => "转写",
        "result_ready" => "结果就绪",
        "text_processing" => "文字整理",
        "delivery_started" => "开始投递",
        "delivery" => "投递",
        "copied" => "复制",
        "capture_failure" => "采集失败",
        "capture_released" => "采集释放",
        "connection_retry" => "连接超时 · 原来源重试",
        "retry_requested" => "重试",
        "recovery_available" => "保留片段",
        "started" => "开始",
        "checked" => "检查完成",
        "download_started" => "开始下载",
        "install_started" => "开始安装",
        "transfer" => "传输",
        "verification_started" => "开始校验",
        "digest_verified" => "摘要校验",
        "ready" => "已就绪",
        "waiting_for_install" => "等待安装",
        "auto_install_cancelled" => "取消自动安装",
        "install_deferred" => "稍后安装",
        "install_blocked" => "安装受阻",
        "handoff" => "交接",
        "helper_started" => "助手启动",
        "shutdown" => "退出确认",
        "old_process_exited" => "旧进程退出",
        "replaced" => "已替换",
        "launch_requested" => "请求启动",
        "launch_uncertain" => "启动未确认",
        "restart_confirmed" => "重启确认",
        "restart_unconfirmed" => "重启未确认",
        "rollback_restored" => "已回滚",
        "failed" => "失败",
        "preparing" => "准备",
        "working" => "处理中",
        "exporting" => "导出中",
        "exported" => "已导出",
        "recording" => "录音中",
        "transcribing" => "转写中",
        "opening" => "打开麦克风",
        "admitting" => "接入麦克风",
        "checking_input" => "检查输入",
        "revalidated" => "输入已复核",
        "queued" => "队列中",
        "probing" => "测试中",
        "probed" => "测试结果",
        "cleanup_pending" => "等待清理确认",
        "cancelling" => "取消中",
        "recovering" => "恢复中",
        "recovered" => "已恢复",
        "retrying" => "重试中",
        "closed" => "已关闭",
        "finished" => "结束",
        _ => entry.stage,
    };
    if let Some(failure) = entry.transcription_failure {
        use voiceport_control::trace::TranscriptionStage::*;
        let phase = match failure.stage {
            Dispatch => "派发",
            Preparation => "准备",
            Authentication => "认证",
            Connect => "连接",
            Request => "请求",
            Response => "响应",
            Recognition => "识别",
            Plugin => "插件",
            Cleanup => "清理",
        };
        return format!("听写 · 转写{phase}");
    }
    if entry.failed && matches!(entry.stage, "delivery" | "text_processing") {
        use voiceport_control::trace::Outcome;
        match entry.copy {
            Some((_, Outcome::Completed)) => return format!("{stage} · 已复制"),
            Some((_, Outcome::Failed)) => return format!("{stage} · 复制失败"),
            _ => {}
        }
    }
    format!("{kind} · {stage}")
}

fn result_label(entry: &Entry) -> String {
    if let Some(failure) = entry.transcription_failure {
        use voiceport_control::trace::TranscriptionReason::*;
        let reason = match failure.reason {
            Connection => "网络连接失败",
            Timeout => "超时",
            Transport => "通信中断",
            Http => "服务错误",
            Authentication => "认证或权限失败",
            InvalidResponse => "响应无效",
            Local => "本机处理失败",
            Unknown => "原因未明",
        };
        return match failure.http_status {
            Some(status) => format!("{reason} · HTTP {status}"),
            None => reason.into(),
        };
    }
    if let Some(status) = entry.text_processing_http_status {
        return format!("失败 · HTTP {status}");
    }
    let outcome = match entry.outcome {
        "completed" => "完成",
        "failed" => "失败",
        "cancelled" => "已取消",
        "retained" => "已保留",
        "started" => "已开始",
        "recording" => "录音中",
        "transcribing" => "转写中",
        "delivering" => "投递中",
        "confirmed" => "已确认",
        "submitted" => "已提交",
        "partially_sent" => "部分投递",
        "uncertain" => "结果不明",
        "stopped" => "已停止",
        "not_sent" => "未投递",
        "waiting" => "等待中",
        "awaiting_confirmation" => "等待确认",
        "update_available" => "有可用更新",
        "up_to_date" => "已是最新",
        "local_newer" => "本地较新",
        "incompatible" => "不兼容",
        "unsupported_installation" => "安装位置不支持",
        "worker_unavailable" => "后台不可用",
        "interrupted" => "已中断",
        "lookup_failed" => "查询失败",
        "received" => "已接收",
        "timed_out" => "超时",
        "connection" => "连接失败",
        "deadline" => "超过时限",
        "restricted" => "受限",
        "rate_limited" => "限流",
        "response" => "响应异常",
        "invalid_asset" => "资源无效",
        "cli_failure" => "CLI 失败",
        "attempt_started" => "开始尝试",
        "response_received" => "收到响应",
        "cli_started" => "CLI 启动",
        "first_body" => "开始接收",
        "progress" => "传输中",
        "stalled" => "停滞",
        "resumed" => "恢复",
        "body_complete" => "接收完成",
        "cli_exited" => "CLI 退出",
        "cli_exit_failed" => "CLI 退出失败",
        "attempt_finished" => "尝试结束",
        "ready" => "已就绪",
        "verified" => "已校验",
        "verifying" => "校验中",
        "blocked" => "受阻",
        "deferred" => "稍后",
        "handoff" => "交接中",
        "helper_started" => "助手已启动",
        "acknowledged" => "已确认",
        "unacknowledged" => "未确认",
        "exited" => "已退出",
        "replaced" => "已替换",
        "requested" => "已请求",
        "unconfirmed" => "未确认",
        "rolled_back" => "已回滚",
        "final" => "最终",
        "incomplete" => "不完整",
        "retry" => "重试",
        "raw" => "原文",
        "empty" => "空结果",
        "pending" => "等待中",
        "not_started" => "未开始",
        "stopping" => "停止中",
        "retrying" => "重试中",
        "released" => "已释放",
        "timeout" => "超时",
        "denied" => "未授权",
        "unknown" => "未知",
        "preparing" => "准备中",
        "working" => "处理中",
        "exporting" => "导出中",
        "opening" => "打开麦克风",
        "admitting" => "接入麦克风",
        "checking_input" => "检查输入",
        "revalidated" => "输入已复核",
        "queued" => "队列中",
        "probing" => "测试中",
        "cleanup_pending" => "等待清理",
        "cancelling" => "取消中",
        "recovering" => "恢复中",
        "recovered" => "已恢复",
        "closed" => "已关闭",
        other => other,
    };
    match entry.reason {
        Some(reason) if entry.failed => format!("{outcome} · {}", reason_label(reason)),
        _ => outcome.to_owned(),
    }
}

fn reason_label(reason: &str) -> &str {
    match reason {
        "network" => "网络",
        "timeout" => "超时",
        "http_status" => "HTTP 状态",
        "parse" => "解析失败",
        "cli" => "CLI 失败",
        "unknown" => "未知原因",
        "transport" => "通信中断",
        "refused" => "服务拒绝",
        "invalid_response" => "响应无效",
        "credentials" => "密钥不可用",
        "input_limit" => "输入超限",
        "capture_unconfirmed" => "录音未确认",
        "local" => "本机处理",
        "worker_unavailable" => "后台不可用",
        "interrupted" => "已中断",
        "preparation" => "准备失败",
        "transfer" => "传输失败",
        "length" => "长度不符",
        "verification" => "摘要校验失败",
        "staging" => "暂存失败",
        "extraction" => "解包失败",
        "package_preflight" => "包预检失败",
        "installation_identity" => "安装身份复核失败",
        "handoff" => "交接失败",
        "installation" => "安装失败",
        "manual_recovery" => "需手动恢复",
        "permission" => "权限",
        "opening" => "打开",
        "input_node" => "输入节点",
        "starting" => "启动",
        "first_frame" => "首帧",
        "recording" => "录音阶段",
        "checking_input" => "接入检查",
        "recovering" => "恢复",
        "stopping" => "停止",
        "releasing" => "释放中",
        "released" => "已释放",
        "panel_only" => "仅面板",
        "retry_panel_only" => "仅重试面板",
        "interrupted_panel_only" => "仅中断面板",
        "start_rejected" => "启动被拒",
        "source_unavailable" => "来源不可用",
        "unsupported_language" => "语言不支持",
        "microphone_denied" => "麦克风未授权",
        "capture_failed" => "采集失败",
        "transcription_failed" => "转写失败",
        "empty_transcript" => "空结果",
        "cancelled" => "已取消",
        "main_thread" => "主线程",
        "accessibility" => "辅助功能",
        "secure_input" => "安全输入",
        "application" => "应用不可用",
        "focus_unknown" => "焦点未知",
        "focus_read" => "读取焦点",
        "focus_read_cannot_complete" => "焦点读取未完成",
        "focus_application_changed" => "焦点应用改变",
        "menu_restore_expired" => "菜单恢复超时",
        "focus_element_changed" => "原控件改变",
        "acceptance_target" => "验收目标",
        "acceptance_empty" => "验收空框",
        "role" => "控件角色",
        "sensitive" => "敏感输入",
        "disabled" => "不可用",
        "writable" => "不可写",
        "content" => "内容不匹配",
        "selection" => "选区不匹配",
        "ownership" => "输入框所有权",
        "readback" => "读回未确认",
        "write" => "写入失败",
        "monitor" => "监听失败",
        "user_input" => "用户输入",
        "revision" => "版本变化",
        "event" => "事件失败",
        "menu" => "菜单",
        "clipboard" => "剪贴板",
        "clipboard_changed" => "剪贴板已变",
        "modifiers" => "修饰键",
        "paste_request" => "粘贴请求",
        "ended" => "已结束",
        "target_capture" => "目标捕获",
        "menu_focus_restore" => "菜单焦点恢复",
        "pre_write" => "写前检查",
        "readiness" => "就绪检查",
        "submission" => "提交检查",
        "final" => "最终",
        "incomplete" => "不完整",
        "raw" => "原文",
        "attempt_started" => "开始尝试",
        "response_received" => "收到响应",
        "cli_started" => "CLI 启动",
        "first_body" => "开始接收",
        "progress" => "传输中",
        "stalled" => "停滞",
        "resumed" => "恢复",
        "body_complete" => "接收完成",
        "cli_exited" => "CLI 退出",
        "cli_exit_failed" => "CLI 退出失败",
        "attempt_finished" => "尝试结束",
        "busy" => "忙碌",
        "not_found" => "未找到",
        "invalid_audio" => "音频无效",
        "invalid_file" => "文件无效",
        "audio_too_large" => "音频过大",
        "file_changed" => "文件已变化",
        "file_read_error" => "读取失败",
        "transcription_error" => "转写失败",
        "cleanup_pending" => "清理未确认",
        "confirmation_required" => "需确认",
        "source_changed" => "来源已变化",
        "unsupported_source" => "来源不支持",
        "transcript_too_large" => "结果过大",
        "invalid_state" => "状态无效",
        "no_speech" => "未检测到语音",
        "invalid_config" => "配置无效",
        "unsupported_format" => "格式不支持",
        "export_error" => "导出失败",
        "missing_timestamps" => "缺少时间戳",
        "probe_failed" => "测试失败",
        "source_missing" => "来源缺失",
        "source_pin_failed" => "来源固定失败",
        "thread_start_failed" => "线程启动失败",
        "thread_panicked" => "线程异常",
        "permission_denied" => "麦克风未授权",
        "disconnected" => "设备断开",
        "reconfigured" => "输入已重配置",
        "engine_stopped" => "引擎已停止",
        "format_changed" => "格式已变化",
        "input_unverified" => "输入未确认",
        "input_unavailable" => "输入不可用",
        "worker_ended" => "工作线程结束",
        "start_failed" => "启动失败",
        "clipboard_unavailable" => "剪贴板不可用",
        "capture_busy" => "采集忙",
        "capture_start" => "采集启动失败",
        "capture_unavailable" => "采集不可用",
        "capture_exhausted" => "采集耗尽",
        "capture_closed" => "采集已关闭",
        "capture_open" => "采集打开失败",
        "capture_format" => "采集格式错误",
        "capture_prepare" => "采集准备失败",
        "capture_read" => "采集读取失败",
        "capture_invalid_event" => "采集事件无效",
        "capture_overflow" => "采集溢出",
        "capture_write" => "采集写入失败",
        "capture_empty" => "采集为空",
        "capture_stop" => "采集停止失败",
        "capture_reset" => "采集重置失败",
        "capture_unprepare" => "采集释放失败",
        "capture_close" => "采集关闭失败",
        "capture_finalize" => "采集收尾失败",
        "capture_cleanup" => "采集清理失败",
        "capture_recovery_required" => "需恢复采集",
        "capture_interrupted" => "采集被中断",
        "refused_busy" => "听写忙",
        "refused_closed" => "听写已关闭",
        "refused_exhausted" => "听写额度耗尽",
        "refused_not_retryable" => "不可重试",
        "result_too_large" => "结果过大",
        "user_cancelled" => "用户取消",
        "shutdown" => "退出",
        "ignored" => "已忽略",
        other => other,
    }
}

fn target_label(target: Option<&str>) -> String {
    match target {
        Some("terminal") => "终端".into(),
        Some("web_editor") => "网页输入框".into(),
        Some("app_editor") => "应用编辑区".into(),
        Some("ambiguous_web_field") => "同名空框".into(),
        Some("release") => "发布页".into(),
        Some("asset_api") => "资源 API".into(),
        Some("github_cli") => "GitHub CLI".into(),
        Some("on_device") => "本机模型".into(),
        Some("chatgpt") => "ChatGPT".into(),
        Some("http_loopback") => "本机 HTTP".into(),
        Some("http_remote") => "远程 HTTP".into(),
        Some("external_program") => "外部程序".into(),
        Some("local_source") => "本地来源".into(),
        Some("plugin_http") => "插件 HTTP".into(),
        Some("plugin_jsonl") => "插件 JSONL".into(),
        Some("missing_source") => "缺失来源".into(),
        Some("windows_desktop") => "Windows 桌面".into(),
        Some("dictation_page") => "听写页".into(),
        Some("recent_dictation") => "最近听写".into(),
        Some("file_transcription") => "文件转写".into(),
        Some("quick_panel") => "快捷面板".into(),
        Some("quick_history") => "快捷历史".into(),
        Some("quick_recovery") => "快捷恢复".into(),
        Some("diagnostics") => "诊断记录".into(),
        Some("windows_tray") => "Windows 托盘".into(),
        Some(other) => other.into(),
        None => "—".into(),
    }
}

#[cfg(debug_assertions)]
fn assert_table_layout(controls: &Controls, context: &str) {
    let columns = controls.table.tableColumns();
    let total: f64 = columns.iter().map(|column| column.width()).sum();
    let visible = controls.scroll.contentSize().width;
    let table_width = controls.table.frame().size.width;
    let clip_width = controls.scroll.contentView().frame().size.width;
    assert!(
        (total - visible).abs() < 0.05,
        "{context}: column total {total} must match visible content width {visible}"
    );
    assert!(
        (table_width - visible).abs() < 0.05,
        "{context}: table width {table_width} must match visible content width {visible}"
    );
    assert!(
        (clip_width - visible).abs() < 0.05,
        "{context}: clip width {clip_width} must match visible content width {visible}"
    );
    assert!(
        total <= visible + 0.05,
        "{context}: column total {total} overflows visible content width {visible}"
    );
    let visible_rect = controls.scroll.documentVisibleRect();
    assert!(
        visible_rect.origin.x.abs() < 0.05,
        "{context}: unexpected horizontal offset {}",
        visible_rect.origin.x
    );
    assert!(
        visible_rect.size.width <= visible + 0.05,
        "{context}: visible rect width {} exceeds content width {visible}",
        visible_rect.size.width
    );
}

#[cfg(debug_assertions)]
fn tile_scroll(scroll: &TraceScroll) {
    scroll.reflow();
}

#[cfg(debug_assertions)]
fn native_label_cell_width(mtm: MainThreadMarker, text: &str) -> f64 {
    let label = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    label.setFont(Some(&NSFont::systemFontOfSize(LABEL_FONT_SIZE)));
    label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    label.setMaximumNumberOfLines(1);
    label.cell().expect("native label cell").cellSize().width
}

#[cfg(debug_assertions)]
fn assert_native_labels_fit_cells(mtm: MainThreadMarker, controls: &Controls, context: &str) {
    let widths = column_widths(controls.scroll.contentSize().width.max(0.));
    let samples: [(usize, &[&str]); 4] = [
        (
            0,
            &[
                "2026/10/30 22:49",
                "10/30/26, 10:49 AM",
                "12/19/26, 10:00 AM",
                "12/19/26, 10:14 PM",
            ],
        ),
        (2, &["更新检查 · 取消自动安装", "更新下载 · 取消自动安装"]),
        (
            3,
            &[
                "结果不明 · 焦点读取未完成",
                "部分投递 · 焦点读取未完成",
                "失败 · 安装身份复核失败",
            ],
        ),
        (4, &["GitHub CLI", "网页输入框", "应用编辑区"]),
    ];
    for (column, texts) in samples {
        let frame = widths[column] - CELL_HORIZONTAL_PADDING;
        for text in texts {
            let cell = native_label_cell_width(mtm, text);
            assert!(
                cell <= frame,
                "{context}: {text:?} native cell width {cell} exceeds label frame {frame} in column {column}"
            );
        }
    }
}

#[cfg(debug_assertions)]
fn assert_table_layout_in_scroller_styles(controls: &Controls, context: &str) {
    let original = controls.scroll.scrollerStyle();
    for style in [NSScrollerStyle::Overlay, NSScrollerStyle::Legacy] {
        controls.scroll.setScrollerStyle(style);
        tile_scroll(&controls.scroll);
        assert_table_layout(controls, &format!("{context} scrollerStyle={style:?}"));
    }
    controls.scroll.setScrollerStyle(original);
    tile_scroll(&controls.scroll);
    assert_table_layout(controls, &format!("{context} restored scrollerStyle"));
}

#[cfg(debug_assertions)]
pub(in crate::app) fn fixture_verify(owner: &Delegate, socket: &std::path::Path) {
    assert!(
        owner.ivars().latest_output_fixture.get().is_some(),
        "diagnostics fixture copy must not touch the real clipboard"
    );
    let page = owner
        .ivars()
        .diagnostics_page
        .get()
        .expect("diagnostics page mounted");
    assert_eq!(control_socket(), socket);
    let journal = trace::Journal::for_socket(socket);
    assert_eq!(
        diagnostics_directory().as_deref(),
        Some(journal.directory())
    );

    let controls = page.controls();
    let page_ptr = &**page as *const Page as *const AnyObject;
    for (button, action) in [
        (&controls.refresh, sel!(refreshDiagnostics:)),
        (&controls.copy, sel!(copyDiagnosticTrace:)),
        (&controls.open, sel!(openDiagnosticLogs:)),
    ] {
        assert_eq!(button.action(), Some(action));
        assert!(page.respondsToSelector(action));
        assert!(!owner.respondsToSelector(action));
        assert!(
            button
                .target()
                .as_deref()
                .is_some_and(|target| std::ptr::eq(target, page_ptr)),
            "diagnostics button target must be Page"
        );
    }
    assert_table_layout(controls, "fixture initial");
    assert!(controls.table.frame().size.width <= page.bounds().size.width - 32.);

    // A hidden workbench window must skip the periodic refresh.
    page.ivars().last_refresh.set(None);
    page.refresh_if_visible();
    assert!(page.ivars().last_refresh.get().is_none());

    let seed = |unix_ms: u64, failed: bool| -> TraceId {
        let trace = trace::Trace::new(1, Some(journal.clone()));
        trace.record(trace::Event::Triggered {
            origin: trace::Origin::Shortcut,
            automatic: true,
            unix_ms: Some(unix_ms),
        });
        if failed {
            trace.capture(
                5,
                trace::CaptureRecord {
                    event: trace::CaptureEvent::Failure,
                    origin: trace::Origin::Shortcut,
                    stage: trace::CaptureStage::FirstFrame,
                    lane_held: true,
                    outcome: trace::CaptureFailure::Timeout,
                    startup: None,
                    system_error: None,
                },
            );
        }
        assert!(
            !trace.write_failed(),
            "fixture diagnostics journal is writable"
        );
        trace.id()
    };
    let a = seed(5_000, false);
    let b = seed(5_001, true);
    let c = seed(5_002, false);
    let update_journal = trace::update::Journal::for_socket(socket);
    let update_trace = trace::update::Trace::start(
        Some(update_journal),
        trace::update::Origin::ManualCheck,
        "1.0.0",
    );
    update_trace.record(trace::update::Event::Checked {
        outcome: trace::update::CheckResult::LookupFailed,
        latest_version: None,
        reason: Some(trace::update::LookupFailure::Network),
    });
    assert!(
        !update_trace.write_failed(),
        "fixture update journal is writable"
    );
    let u = update_trace.id();
    let operation_journal = trace::operations::Journal::for_socket(socket);
    let operation_trace = trace::operations::Trace::start(
        Some(operation_journal),
        trace::operations::Operation::FileTranscription,
        Some(trace::operations::Route::OnDevice),
        Some(1),
    );
    operation_trace.stage(trace::operations::Stage::Working, None, None);
    operation_trace.finished(
        trace::operations::Outcome::Completed,
        Some(trace::operations::Stage::Ready),
        None,
        None,
    );
    assert!(
        !operation_trace.write_failed(),
        "fixture operations journal is writable"
    );
    let op = operation_trace.id();

    page.refresh(true);
    let rows = || controls.table.ivars().rows.borrow().clone();
    let row_of = |id: TraceId| -> usize {
        controls
            .table
            .ivars()
            .rows
            .borrow()
            .iter()
            .position(|entry| entry.trace_id == id)
            .unwrap_or_else(|| panic!("trace {id} is not visible"))
    };
    let selected = || controls.table.selected_trace();
    let copy_enabled = || controls.copy.isEnabled();
    let feedback = || controls.feedback.stringValue().to_string();
    let reloads = || controls.table.ivars().reloads.get();

    let initial = rows();
    assert!(initial.len() >= 4);
    assert!(row_of(c) < row_of(b) && row_of(b) < row_of(a));
    let b_entry = initial.iter().find(|entry| entry.trace_id == b).unwrap();
    assert!(b_entry.failed);
    assert_eq!(b_entry.stage, "capture_failure");
    assert_eq!(b_entry.reason, Some("first_frame"));
    assert_eq!(result_label(b_entry), "超时 · 首帧");
    let u_entry = initial.iter().find(|entry| entry.trace_id == u).unwrap();
    assert_eq!(u_entry.kind, "update");
    assert!(u_entry.failed);
    assert_eq!(u_entry.reason, Some("network"));
    assert_eq!(result_label(u_entry), "查询失败 · 网络");
    assert_eq!(stage_label(u_entry), "更新检查 · 检查完成");
    let op_entry = initial.iter().find(|entry| entry.trace_id == op).unwrap();
    assert_eq!(op_entry.kind, "operations");
    assert_eq!(op_entry.operation, "file_transcription");
    assert!(!op_entry.failed);
    assert_eq!(stage_label(op_entry), "文件转写 · 已就绪");
    assert_eq!(result_label(op_entry), "完成");
    assert_eq!(target_label(op_entry.target), "本机模型");

    assert_eq!(selected(), None);
    assert!(!copy_enabled());
    let before_reloads = reloads();
    page.refresh(true);
    assert_eq!(reloads(), before_reloads, "identical rows must not reload");

    controls
        .table
        .selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(row_of(b)), false);
    assert_eq!(selected(), Some(b));
    assert!(copy_enabled());
    unsafe { controls.copy.performClick(None) };
    assert_eq!(feedback(), "已复制 Trace ID");

    // A new record inserted above keeps selection on the same Trace ID.
    let d = seed(6_000, false);
    unsafe { controls.refresh.performClick(None) };
    assert_eq!(reloads(), before_reloads + 1);
    assert_eq!(row_of(d) + 1, row_of(c));
    assert_eq!(selected(), Some(b));
    assert_eq!(controls.table.selectedRow(), row_of(b) as isize);
    assert!(copy_enabled());
    assert_eq!(feedback(), "已复制 Trace ID");

    // Errors-only filter keeps a surviving selection and drops removed ones.
    controls.filter.selectItemAtIndex(1);
    page.apply_filter(true);
    assert_eq!(controls.table.numberOfRows(), 2);
    assert_eq!(selected(), Some(b));
    assert!(copy_enabled());
    controls.filter.selectItemAtIndex(0);
    page.apply_filter(false);
    assert_eq!(selected(), Some(b));

    controls
        .table
        .selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(row_of(d)), false);
    assert_eq!(selected(), Some(d));
    assert_eq!(feedback(), "");
    unsafe { controls.copy.performClick(None) };
    assert_eq!(feedback(), "已复制 Trace ID");
    controls.filter.selectItemAtIndex(1);
    page.apply_filter(true);
    assert_eq!(controls.table.numberOfRows(), 2);
    assert_eq!(selected(), None);
    assert_eq!(controls.table.selectedRow(), -1);
    assert!(!copy_enabled());
    assert_eq!(feedback(), "");
    let app = NSApplication::sharedApplication(page.mtm());
    assert!(unsafe {
        app.sendAction_to_from(
            sel!(copyDiagnosticTrace:),
            Some(&*page_ptr),
            Some(&*controls.copy),
        )
    });
    assert_eq!(feedback(), "请先选择一条 Trace 记录");
    controls.filter.selectItemAtIndex(0);
    page.apply_filter(false);
    controls
        .table
        .selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(row_of(b)), false);
    assert_eq!(selected(), Some(b));
    assert_eq!(feedback(), "");

    // Open directory resolves the same instance directory without launching Finder.
    assert!(controls.open.isEnabled());
    page.ivars().fixture_open.set(true);
    unsafe { controls.open.performClick(None) };
    assert_eq!(
        page.ivars().fixture_opened.borrow().as_deref(),
        Some(journal.directory())
    );
    assert_eq!(feedback(), "已打开日志位置");

    // More than MAX_ROWS entries truncate to the newest 200 and note it.
    for index in 0..MAX_ROWS {
        seed(1_000 + index as u64, false);
    }
    page.refresh(true);
    assert!(page.ivars().entries.borrow().len() > MAX_ROWS);
    assert_eq!(controls.table.numberOfRows(), MAX_ROWS as isize);
    assert_eq!(selected(), Some(b));
    assert!(copy_enabled());
    let notice = controls.notice.stringValue().to_string();
    assert!(
        notice.contains(&format!("仅显示最近 {MAX_ROWS} 条")),
        "{notice}"
    );
    assert!(controls.empty.isHidden());
    assert_table_layout(controls, "fixture MAX_ROWS rows");
    assert_table_layout_in_scroller_styles(controls, "fixture MAX_ROWS rows");
    println!(
        "PASS diagnostics page: Page button targets, hidden-window refresh skip, {MAX_ROWS}-row truncation, scroller-style layout fit, errors filter, Trace ID selection restore, copy and open directory"
    );
}

#[cfg(debug_assertions)]
pub(in crate::app) fn isolated_regression(mtm: MainThreadMarker) {
    let _application = NSApplication::sharedApplication(mtm);
    let owner = crate::app::Delegate::new(mtm);
    let copy_succeeds = std::rc::Rc::new(Cell::new(true));
    let result = copy_succeeds.clone();
    let copied = std::rc::Rc::new(RefCell::new(Vec::new()));
    let writes = copied.clone();
    assert!(
        owner
            .ivars()
            .latest_output_fixture
            .set(latest_output::Fixture {
                copy: Box::new(move |text| {
                    writes.borrow_mut().push(text.to_owned());
                    result.get()
                }),
                capture: Box::new(|_, _| unreachable!()),
            })
            .is_ok()
    );
    let bounds = rect(0., 0., 540., 392.);
    let page = Page::build(&owner, bounds);
    let page_ptr = &*page as *const Page as *const AnyObject;
    for (button, action) in [
        (&page.controls().refresh, sel!(refreshDiagnostics:)),
        (&page.controls().copy, sel!(copyDiagnosticTrace:)),
        (&page.controls().open, sel!(openDiagnosticLogs:)),
    ] {
        assert_eq!(button.action(), Some(action));
        assert!(page.respondsToSelector(action));
        assert!(!owner.respondsToSelector(action));
        assert!(
            button
                .target()
                .as_deref()
                .is_some_and(|target| std::ptr::eq(target, page_ptr)),
            "diagnostics button target must be Page"
        );
    }
    let initial_style = page.controls().scroll.scrollerStyle();
    let original_scroll_frame = page.controls().scroll.frame();
    assert_table_layout(page.controls(), "isolated initial");
    assert!(page.controls().table.frame().size.width <= bounds.size.width - 32.);
    page.ivars().last_refresh.set(None);
    page.refresh_if_visible();
    assert!(page.ivars().last_refresh.get().is_none());
    let entry = |index: u128, started: u64, failed: bool| Entry {
        trace_id: TraceId::from_u128(index),
        kind: "dictation",
        operation: "dictation",
        started_unix_ms: Some(started),
        elapsed_ms: started,
        stage: "capture_failure",
        outcome: if failed { "timeout" } else { "completed" },
        failed,
        reason: failed.then_some("first_frame"),
        target: None,
        transcription_failure: None,
        copy: None,
        text_processing_http_status: None,
    };
    let (a, b, c, d) = (
        entry(1, 300, false),
        entry(2, 200, true),
        entry(3, 100, false),
        entry(4, 400, false),
    );
    let set_entries = |entries: Vec<Entry>| {
        page.ivars().entries.replace(entries);
        page.ivars().last_error.replace(None);
        page.render();
    };
    let table = &page.controls().table;
    let reloads = || table.ivars().reloads.get();
    let feedback = || page.controls().feedback.stringValue().to_string();
    let copy = || unsafe { page.controls().copy.performClick(None) };

    set_entries(vec![a.clone(), b.clone(), c.clone()]);
    assert_eq!(table.numberOfRows(), 3);
    assert_eq!(reloads(), 1);
    assert!(!page.controls().copy.isEnabled());
    assert_eq!(table.selected_trace(), None);

    table.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(1), false);
    assert_eq!(table.selectedRow(), 1);
    assert_eq!(table.selected_trace(), Some(b.trace_id));
    assert!(page.controls().copy.isEnabled());

    copy();
    assert_eq!(feedback(), "已复制 Trace ID");

    // A periodic refresh with identical rows must not reload or clear selection.
    page.render();
    assert_eq!(feedback(), "已复制 Trace ID");
    assert_eq!(reloads(), 1);
    assert_eq!(table.selectedRow(), 1);
    assert_eq!(table.selected_trace(), Some(b.trace_id));
    assert!(page.controls().copy.isEnabled());

    // A new record inserted above keeps selection on the same Trace ID.
    set_entries(vec![d.clone(), a.clone(), b.clone(), c.clone()]);
    assert_eq!(reloads(), 2);
    assert_eq!(table.selectedRow(), 2);
    assert_eq!(table.selected_trace(), Some(b.trace_id));
    assert!(page.controls().copy.isEnabled());
    assert_eq!(feedback(), "已复制 Trace ID");

    // Switching to errors only keeps a surviving selection and drops removed ones.
    page.controls().filter.selectItemAtIndex(1);
    page.apply_filter(true);
    assert_eq!(table.numberOfRows(), 1);
    assert_eq!(table.selectedRow(), 0);
    assert_eq!(table.selected_trace(), Some(b.trace_id));
    assert!(page.controls().copy.isEnabled());
    page.controls().filter.selectItemAtIndex(0);
    page.apply_filter(false);
    assert_eq!(table.selectedRow(), 2);
    assert_eq!(table.selected_trace(), Some(b.trace_id));
    assert_eq!(feedback(), "已复制 Trace ID");

    table.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(0), false);
    assert_eq!(table.selected_trace(), Some(d.trace_id));
    assert!(page.controls().copy.isEnabled());
    assert_eq!(feedback(), "");
    copy();
    assert_eq!(feedback(), "已复制 Trace ID");
    page.controls().filter.selectItemAtIndex(1);
    page.apply_filter(true);
    assert_eq!(table.numberOfRows(), 1);
    assert_eq!(table.selectedRow(), -1);
    assert!(!page.controls().copy.isEnabled());
    assert_eq!(
        &*copied.borrow(),
        &[b.trace_id.to_string(), d.trace_id.to_string()]
    );
    assert_eq!(feedback(), "");

    page.controls().filter.selectItemAtIndex(0);
    page.apply_filter(false);
    table.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(0), false);
    assert_eq!(feedback(), "");
    copy();
    assert_eq!(feedback(), "已复制 Trace ID");
    copy_succeeds.set(false);
    copy();
    assert_eq!(feedback(), "复制失败，请手动选择 Trace ID");
    unsafe { table.deselectAll(None) };
    assert_eq!(table.selected_trace(), None);
    assert_eq!(feedback(), "");
    assert!(!page.controls().copy.isEnabled());
    // Many rows show the vertical scroller; the columns must follow every
    // visible-content width change, including scroller style switches.
    let many: Vec<Entry> = (0..120)
        .map(|index| entry(1_000 + index as u128, 1_000 + index as u64, index % 9 == 0))
        .collect();
    set_entries(many.clone());
    assert_eq!(table.numberOfRows(), 120);
    assert_table_layout(page.controls(), "isolated 120 rows");
    assert_native_labels_fit_cells(mtm, page.controls(), "isolated 120 rows");
    assert_table_layout_in_scroller_styles(page.controls(), "isolated 120 rows");
    for style in [NSScrollerStyle::Overlay, NSScrollerStyle::Legacy] {
        page.controls().scroll.setScrollerStyle(style);
        tile_scroll(&page.controls().scroll);
        assert_table_layout(
            page.controls(),
            &format!("isolated 120 rows style={style:?}"),
        );
        assert_native_labels_fit_cells(
            mtm,
            page.controls(),
            &format!("isolated 120 rows style={style:?}"),
        );
        table.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(80), false);
        table.scrollRowToVisible(80);
        assert_eq!(
            page.controls().scroll.documentVisibleRect().origin.x,
            0.,
            "scrolling a row must not shift horizontally with style={style:?}"
        );
        table.scrollRowToVisible(0);
        assert_eq!(page.controls().scroll.documentVisibleRect().origin.x, 0.);
        assert_table_layout(
            page.controls(),
            &format!("isolated 120 rows scrolled style={style:?}"),
        );
    }
    page.controls().scroll.setScrollerStyle(initial_style);
    tile_scroll(&page.controls().scroll);
    set_entries(vec![a.clone(), b.clone(), c.clone()]);
    assert_eq!(table.numberOfRows(), 3);
    assert_table_layout(page.controls(), "isolated rows hidden scroller");
    assert_table_layout_in_scroller_styles(page.controls(), "isolated rows hidden scroller");
    set_entries(many);
    assert_eq!(table.numberOfRows(), 120);
    assert_table_layout(page.controls(), "isolated rows shown again");
    assert_native_labels_fit_cells(mtm, page.controls(), "isolated rows shown again");

    // Extremely narrow scroll views must still converge without hitting the
    // default 10pt NSTableColumn minimum width.
    page.controls()
        .scroll
        .setScrollerStyle(NSScrollerStyle::Overlay);
    page.controls()
        .scroll
        .setFrameSize(NSSize::new(100., original_scroll_frame.size.height));
    tile_scroll(&page.controls().scroll);
    assert_table_layout(page.controls(), "isolated narrow 100pt");
    let narrow_widths: Vec<f64> = page
        .controls()
        .table
        .tableColumns()
        .iter()
        .map(|column| column.width())
        .collect();
    assert!(
        narrow_widths.iter().any(|width| *width < 10.),
        "narrow view exercises the disabled column minimum: {narrow_widths:?}"
    );
    tile_scroll(&page.controls().scroll);
    let repeated_widths: Vec<f64> = page
        .controls()
        .table
        .tableColumns()
        .iter()
        .map(|column| column.width())
        .collect();
    for (before, after) in narrow_widths.iter().zip(&repeated_widths) {
        assert!(
            (before - after).abs() < 0.01,
            "narrow column widths must converge: {narrow_widths:?} vs {repeated_widths:?}"
        );
    }
    page.controls()
        .scroll
        .setFrameSize(original_scroll_frame.size);
    page.controls().scroll.setScrollerStyle(initial_style);
    tile_scroll(&page.controls().scroll);
    assert_table_layout(page.controls(), "isolated restored after narrow");
    println!(
        "diagnostics_native: same-Trace-ID selection, selection delegate, filter, change-only reload, scroller-style layout fit, native cell widths and narrow-width convergence passed offscreen"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{NSFontAttributeName, NSStringDrawing};
    use objc2_foundation::NSDictionary;

    #[test]
    fn labels_are_content_free_and_compact() {
        assert_eq!(time_label(None), "—");
        assert_eq!(target_label(Some("web_editor")), "网页输入框");
        assert_eq!(target_label(None), "—");
        assert_eq!(reason_label("network"), "网络");
        assert_eq!(reason_label("permission_denied"), "麦克风未授权");
        assert_eq!(reason_label("file_changed"), "文件已变化");
        assert_eq!(target_label(Some("on_device")), "本机模型");
        assert_eq!(target_label(Some("dictation_page")), "听写页");
        let mut operation = entry(9, false);
        operation.kind = "operations";
        operation.operation = "source_test";
        operation.stage = "probed";
        operation.outcome = "failed";
        operation.failed = true;
        operation.reason = Some("probe_failed");
        operation.target = Some("chatgpt");
        assert_eq!(stage_label(&operation), "来源测试 · 测试结果");
        assert_eq!(result_label(&operation), "失败 · 测试失败");
        assert_eq!(target_label(operation.target), "ChatGPT");
    }

    fn entry(index: usize, failed: bool) -> Entry {
        Entry {
            trace_id: TraceId::from_u128(index as u128 + 1),
            kind: "update",
            operation: "check",
            started_unix_ms: Some(index as u64),
            elapsed_ms: index as u64,
            stage: "checked",
            outcome: if failed {
                "lookup_failed"
            } else {
                "up_to_date"
            },
            failed,
            reason: failed.then_some("network"),
            target: None,
            transcription_failure: None,
            copy: None,
            text_processing_http_status: None,
        }
    }

    #[test]
    fn retained_transcription_failure_displays_the_observation() {
        use voiceport_control::trace::{
            TranscriptionFailure, TranscriptionReason, TranscriptionSource, TranscriptionStage,
        };
        let mut row = sample_entry(
            "dictation",
            "dictation",
            "recovery_available",
            "retained",
            true,
            None,
        );
        row.transcription_failure = Some(TranscriptionFailure {
            source: TranscriptionSource::HttpPlugin,
            stage: TranscriptionStage::Response,
            reason: TranscriptionReason::Authentication,
            http_status: Some(403),
        });
        assert_eq!(stage_label(&row), "听写 · 转写响应");
        assert_eq!(result_label(&row), "认证或权限失败 · HTTP 403");
    }

    #[cfg(debug_assertions)]
    #[test]
    fn history_reopens_the_same_trace_with_delivery_error_and_latest_copy() {
        use crate::controller::recent_dictations::fixture::{
            SyntheticDictations, open_private_history,
        };
        use std::os::unix::fs::PermissionsExt;
        use voiceport_control::{
            DeliveryState,
            trace::{CopyKind, Journal, Outcome, history},
        };
        let profile = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/private/tmp")
            .unwrap();
        let sources = profile.path().join("sources.json");
        let socket = profile.path().join("control.sock");
        let root = profile.path().join("diagnostics");
        let journal = Journal::for_socket_in(&socket, &root).with_app_build(Some(73));
        let mut rig = SyntheticDictations::new();
        open_private_history(&mut rig.controller, &sources);
        rig.set_focus_safe(true);
        let generation = rig.settle_synthetic_delivery(journal.clone(), DeliveryState::Uncertain);
        let c = &mut rig.controller;
        let id = c.trace_id(generation).unwrap();
        let receipt = c.gui_dictation_receipt().unwrap().delivery;
        assert_eq!(
            (receipt.submitted_operations, receipt.confirmed_operations),
            (2, 1)
        );
        let check_filter = |journal: &Journal, copy, label: &str| {
            let entries = history::dictation(&journal.records().unwrap());
            let (errors, _) = select_rows(&entries, true);
            assert_eq!(errors.len(), 1);
            let row = &errors[0];
            assert_eq!(row.trace_id, id);
            assert_eq!(row.stage, "delivery");
            assert_eq!(row.outcome, "uncertain");
            assert_eq!(row.reason, Some("focus_element_changed"));
            assert_eq!(row.copy, copy);
            assert_eq!(stage_label(row), label);
            assert_eq!(result_label(row), "结果不明 · 原控件改变");
        };
        check_filter(&journal, None, "听写 · 投递");
        assert_eq!(
            c.copy_latest_with(|_| false).error.unwrap().code,
            "clipboard_error"
        );
        check_filter(
            &journal,
            Some((CopyKind::Final, Outcome::Failed)),
            "投递 · 复制失败",
        );
        assert!(
            c.copy_latest_with(|text| text == "合成终稿")
                .error
                .is_none()
        );
        assert_eq!(c.gui_dictation_receipt().unwrap().delivery, receipt);
        let copied = Some((CopyKind::Final, Outcome::Completed));
        check_filter(&journal, copied, "投递 · 已复制");
        assert!(c.finish_recent_dictation_saves());
        drop(rig);
        let mut reopened = crate::controller::Controller::new();
        open_private_history(&mut reopened, &sources);
        let entries = reopened.list_recent_dictations(10);
        assert_eq!(entries.len(), 1);
        let saved = &entries[0];
        assert_eq!(saved.attempt.trace_id, Some(id));
        assert_eq!(saved.attempt.generation, Some(generation));
        assert_eq!(saved.delivery, receipt);
        let journal = Journal::for_socket_in(&socket, &root);
        let events = journal
            .query(saved.attempt.trace_id.unwrap())
            .unwrap()
            .events;
        assert!(events.iter().all(|row| row.generation == generation));
        assert!(!serde_json::to_string(&events).unwrap().contains("合成终稿"));
        check_filter(&journal, copied, "投递 · 已复制");
    }

    #[test]
    fn copied_delivery_errors_remain_visible_in_the_errors_filter() {
        let mut rows = Vec::new();
        for (outcome, reason) in [
            ("partially_sent", "user_input"),
            ("uncertain", "readback"),
            ("stopped", "focus_element_changed"),
        ] {
            let mut row = sample_entry(
                "dictation",
                "dictation",
                "delivery",
                outcome,
                true,
                Some(reason),
            );
            use voiceport_control::trace::{CopyKind, Outcome};
            row.copy = Some((CopyKind::Final, Outcome::Failed));
            assert_eq!(stage_label(&row), "投递 · 复制失败");
            assert_eq!(select_rows(std::slice::from_ref(&row), true).0.len(), 1);
            row.copy = Some((CopyKind::Final, Outcome::Completed));
            assert_eq!(stage_label(&row), "投递 · 已复制");
            assert!(result_label(&row).contains(reason_label(reason)));
            rows.push(row);
        }
        rows.push(sample_entry(
            "dictation",
            "dictation",
            "copied",
            "completed",
            false,
            Some("final"),
        ));
        assert_eq!(select_rows(&rows, false).0.len(), 4);
        assert_eq!(select_rows(&rows, true).0, rows[..3]);
    }

    #[test]
    fn text_processing_errors_are_filterable_after_copy() {
        let mut entries = Vec::new();
        for (reason, status, expected) in [
            ("http", Some(503), "失败 · HTTP 503"),
            ("timeout", None, "失败 · 超时"),
            ("refused", None, "失败 · 服务拒绝"),
        ] {
            let mut row = sample_entry(
                "dictation",
                "dictation",
                "text_processing",
                "failed",
                true,
                Some(reason),
            );
            row.text_processing_http_status = status;
            assert_eq!(stage_label(&row), "听写 · 文字整理");
            assert_eq!(result_label(&row), expected);
            use voiceport_control::trace::{CopyKind, Outcome};
            row.copy = Some((CopyKind::Final, Outcome::Failed));
            assert_eq!(stage_label(&row), "文字整理 · 复制失败");
            assert_eq!(select_rows(std::slice::from_ref(&row), true).0.len(), 1);
            row.copy = Some((CopyKind::Final, Outcome::Completed));
            assert_eq!(stage_label(&row), "文字整理 · 已复制");
            assert_eq!(result_label(&row), expected);
            entries.push(row);
        }
        entries.push(sample_entry(
            "dictation",
            "dictation",
            "result_ready",
            "final",
            false,
            None,
        ));
        assert_eq!(select_rows(&entries, true).0, entries[..3]);
    }

    #[test]
    fn result_labels_hide_success_reasons_and_localize_failure_reasons() {
        let mut success = entry(0, false);
        success.outcome = "ready";
        success.reason = Some("attempt_finished");
        assert_eq!(result_label(&success), "已就绪");
        let mut failure = entry(0, true);
        failure.outcome = "failed";
        failure.stage = "failed";
        failure.reason = Some("verification");
        assert_eq!(result_label(&failure), "失败 · 摘要校验失败");
        let mut progress = entry(0, false);
        progress.stage = "transfer";
        progress.outcome = "attempt_finished";
        assert_eq!(result_label(&progress), "尝试结束");
        assert_eq!(reason_label("first_frame"), "首帧");
        assert_eq!(reason_label("readback"), "读回未确认");
    }

    // NSTextField labels need 4pt beyond the string width for their cell
    // padding; the native regression below also measures the real cell below.
    const LABEL_CELL_PADDING: f64 = 4.;

    fn label_text_width(text: &str) -> f64 {
        let font = NSFont::systemFontOfSize(LABEL_FONT_SIZE);
        let attrs = NSDictionary::<NSString, AnyObject>::from_slices(
            &[unsafe { NSFontAttributeName }],
            &[&*font],
        );
        unsafe { NSString::from_str(text).sizeWithAttributes(Some(&attrs)) }.width
            + LABEL_CELL_PADDING
    }

    fn sample_entry(
        kind: &'static str,
        operation: &'static str,
        stage: &'static str,
        outcome: &'static str,
        failed: bool,
        reason: Option<&'static str>,
    ) -> Entry {
        Entry {
            trace_id: TraceId::from_u128(1),
            kind,
            operation,
            started_unix_ms: None,
            elapsed_ms: 0,
            stage,
            outcome,
            failed,
            reason,
            target: None,
            transcription_failure: None,
            copy: None,
            text_processing_http_status: None,
        }
    }

    fn widest_stage_label_width() -> f64 {
        const STAGES: &[&str] = &[
            "triggered",
            "stop_requested",
            "cancel_requested",
            "capture_started",
            "capture_sealed",
            "transcription_started",
            "transcription",
            "result_ready",
            "text_processing",
            "delivery_started",
            "delivery",
            "copied",
            "capture_failure",
            "capture_released",
            "retry_requested",
            "recovery_available",
            "started",
            "checked",
            "download_started",
            "install_started",
            "transfer",
            "verification_started",
            "digest_verified",
            "ready",
            "waiting_for_install",
            "auto_install_cancelled",
            "install_deferred",
            "install_blocked",
            "handoff",
            "helper_started",
            "shutdown",
            "old_process_exited",
            "replaced",
            "launch_requested",
            "launch_uncertain",
            "restart_confirmed",
            "restart_unconfirmed",
            "rollback_restored",
            "failed",
        ];
        let mut widest = 0f64;
        for (kind, operation) in [
            ("dictation", "dictation"),
            ("update", "check"),
            ("update", "download"),
            ("update", "install"),
            ("update", "other"),
        ] {
            for stage in STAGES {
                let entry = sample_entry(kind, operation, stage, "completed", false, None);
                widest = widest.max(label_text_width(&stage_label(&entry)));
            }
        }
        widest
    }

    fn widest_reachable_result_label_width() -> f64 {
        let samples = [
            sample_entry(
                "update",
                "install",
                "failed",
                "failed",
                true,
                Some("installation_identity"),
            ),
            sample_entry(
                "update",
                "check",
                "checked",
                "lookup_failed",
                true,
                Some("unknown"),
            ),
            sample_entry(
                "update",
                "check",
                "checked",
                "lookup_failed",
                true,
                Some("http_status"),
            ),
            sample_entry(
                "update",
                "install",
                "failed",
                "failed",
                true,
                Some("installation"),
            ),
            sample_entry(
                "dictation",
                "dictation",
                "delivery",
                "uncertain",
                true,
                Some("focus_read_cannot_complete"),
            ),
            sample_entry(
                "dictation",
                "dictation",
                "delivery",
                "partially_sent",
                true,
                Some("focus_read_cannot_complete"),
            ),
            sample_entry(
                "dictation",
                "dictation",
                "delivery",
                "partially_sent",
                true,
                Some("ownership"),
            ),
            sample_entry(
                "dictation",
                "dictation",
                "delivery",
                "awaiting_confirmation",
                true,
                Some("menu_restore_expired"),
            ),
            sample_entry(
                "dictation",
                "dictation",
                "delivery",
                "stopped",
                true,
                Some("clipboard_changed"),
            ),
            sample_entry(
                "dictation",
                "dictation",
                "delivery",
                "not_sent",
                true,
                Some("interrupted_panel_only"),
            ),
            sample_entry(
                "dictation",
                "dictation",
                "transcription",
                "failed",
                true,
                Some("transcription_failed"),
            ),
            sample_entry(
                "dictation",
                "dictation",
                "copied",
                "failed",
                true,
                Some("raw"),
            ),
            sample_entry(
                "dictation",
                "dictation",
                "capture_failure",
                "timeout",
                true,
                Some("first_frame"),
            ),
        ];
        samples
            .iter()
            .map(|entry| label_text_width(&result_label(entry)))
            .fold(0f64, f64::max)
    }

    #[test]
    fn columns_fit_measured_localized_labels_without_truncation() {
        let time = [
            "2026/12/19 04:00",
            "2026/10/30 22:49",
            "12/19/26, 10:00 AM",
            "12/19/26, 10:14 PM",
            "10/30/26, 10:49 AM",
        ]
        .into_iter()
        .map(label_text_width)
        .fold(0f64, f64::max);
        let stage = widest_stage_label_width();
        let result = widest_reachable_result_label_width();
        let target = [
            "终端",
            "网页输入框",
            "应用编辑区",
            "同名空框",
            "发布页",
            "资源 API",
            "GitHub CLI",
            "—",
        ]
        .into_iter()
        .map(label_text_width)
        .fold(0f64, f64::max);
        assert!(time > 50., "time label must be measurable: {time}");
        assert!(stage > 50., "stage label must be measurable: {stage}");
        assert!(result > 50., "result label must be measurable: {result}");
        assert!(target > 30., "route label must be measurable: {target}");
        for width in [491., 508., 523., 540., 572.] {
            let widths = column_widths(width);
            let usable = widths[0] - CELL_HORIZONTAL_PADDING;
            assert!(
                usable >= time,
                "time label frame {usable} fits cell width {time} at clip width {width}"
            );
            assert!(
                widths[2] - CELL_HORIZONTAL_PADDING >= stage,
                "stage label frame {} fits cell width {stage} at clip width {width}",
                widths[2] - CELL_HORIZONTAL_PADDING
            );
            assert!(
                widths[3] - CELL_HORIZONTAL_PADDING >= result,
                "result label frame {} fits cell width {result} at clip width {width}",
                widths[3] - CELL_HORIZONTAL_PADDING
            );
            assert!(
                widths[4] - CELL_HORIZONTAL_PADDING >= target,
                "target label frame {} fits cell width {target} at clip width {width}",
                widths[4] - CELL_HORIZONTAL_PADDING
            );
            assert!(
                widths[1] >= 30.,
                "Trace ID keeps its middle elision at {width}"
            );
            if width >= 523. {
                assert!(
                    widths[1] >= 60.,
                    "Trace ID column keeps its header readable at {width}"
                );
            }
        }
    }

    #[test]
    fn column_widths_always_sum_to_visible_width_including_narrow_clips() {
        for width in [
            0., 1., 80., 100., 123., 200., 400., 461., 462., 485., 486., 488., 490., 491., 508.,
            523., 540., 800.,
        ] {
            let widths = column_widths(width);
            let total: f64 = widths.iter().sum();
            assert!(widths.iter().all(|width| *width >= 0. && width.is_finite()));
            assert!(
                (total - width).abs() < 1e-9,
                "columns {widths:?} sum {total} must equal visible width {width}"
            );
        }
    }

    #[test]
    fn rows_filter_errors_and_truncate_to_limit() {
        let entries: Vec<Entry> = (0..MAX_ROWS * 2 + 3)
            .map(|index| entry(index, index % 2 == 0))
            .collect();
        let (all, truncated) = select_rows(&entries, false);
        assert!(truncated);
        assert_eq!(all.len(), MAX_ROWS);
        assert_eq!(all[0].trace_id, entries[0].trace_id);
        let (errors, truncated) = select_rows(&entries, true);
        assert!(truncated);
        assert!(errors.iter().all(|entry| entry.failed));
        assert_eq!(errors.len(), MAX_ROWS);
        let (empty, truncated) = select_rows(&[], true);
        assert!(empty.is_empty());
        assert!(!truncated);
    }
}
