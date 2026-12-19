//! Native viewer for retained local trace summaries. It reads the same bounded
//! journals as the offline CLI and never stores transcript or target content.
use super::*;
use objc2::{Message, rc::Weak};
use objc2_foundation::{NSDate, NSDateFormatter, NSDateFormatterStyle};
use std::time::{Duration, Instant};
use voiceport_control::trace::{
    self, TraceId,
    history::{self, Entry},
};

const MAX_ROWS: usize = 200;
const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

struct TableIvars {
    rows: RefCell<Vec<Entry>>,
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
                    _ => (target_label(entry.target), None, false),
                };
                let cell = NSTableCellView::initWithFrame(
                    NSTableCellView::alloc(self.mtm()),
                    rect(0., 0., column.width(), 26.),
                );
                let title = NSString::from_str(&text);
                let label = NSTextField::labelWithString(&title, self.mtm());
                label.setFrame(rect(4., 3., column.width() - 8., 20.));
                label.setFont(Some(&NSFont::systemFontOfSize(11.)));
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
    }
);

impl TraceTable {
    fn new(mtm: MainThreadMarker, width: f64) -> Retained<Self> {
        let table = Self::alloc(mtm).set_ivars(TableIvars {
            rows: RefCell::new(Vec::new()),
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
        let columns = [
            ("time", "时间", 86.),
            ("trace", "Trace ID", width - 86. - 104. - 100. - 44.),
            ("stage", "类型 / 阶段", 104.),
            ("result", "结果 / 原因", 100.),
            ("target", "目标 / 路由", 44.),
        ];
        for (id, title, column_width) in columns {
            let column = NSTableColumn::initWithIdentifier(
                NSTableColumn::alloc(mtm),
                &NSString::from_str(id),
            );
            column.setTitle(&NSString::from_str(title));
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
        self.ivars().rows.replace(rows);
        self.reloadData();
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

struct Controls {
    table: Retained<TraceTable>,
    empty: Retained<NSTextField>,
    notice: Retained<NSTextField>,
    path: Retained<NSTextField>,
    feedback: Retained<NSTextField>,
    filter: Retained<NSPopUpButton>,
    refresh: Retained<NSButton>,
    copy: Retained<NSButton>,
    open: Retained<NSButton>,
}

pub(super) struct PageIvars {
    owner: Weak<Delegate>,
    controls: OnceCell<Controls>,
    entries: RefCell<Vec<Entry>>,
    errors_only: Cell<bool>,
    last_refresh: Cell<Option<Instant>>,
    last_error: RefCell<Option<&'static str>>,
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
            let errors_only = sender.indexOfSelectedItem() == 1;
            if self.ivars().errors_only.replace(errors_only) != errors_only {
                self.render();
            }
        }

        #[unsafe(method(copyDiagnosticTrace:))]
        fn copy_action(&self, _sender: Option<&AnyObject>) {
            let Some(owner) = self.ivars().owner.load() else {
                return;
            };
            let Some(trace_id) = self.controls().table.selected_trace() else {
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
            controls: OnceCell::new(),
            entries: RefCell::new(Vec::new()),
            errors_only: Cell::new(false),
            last_refresh: Cell::new(None),
            last_error: RefCell::new(None),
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
        let feedback = owner.caption(&page, "", rect(328., height - 86., width - 344., 17.));
        feedback.setAlignment(NSTextAlignment::Right);
        feedback.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        feedback.setMaximumNumberOfLines(1);
        feedback.setAutoresizingMask(top | wide);
        feedback.setAccessibilityIdentifier(Some(ns_string!("voiceport.diagnostics.feedback")));

        let table = TraceTable::new(mtm, width - 32.);
        let scroll = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            rect(16., 28., width - 32., (height - 124.).max(1.)),
        );
        scroll.setAutoresizingMask(wide | NSAutoresizingMaskOptions::ViewHeightSizable);
        scroll.setHasVerticalScroller(true);
        scroll.setHasHorizontalScroller(false);
        scroll.setAutohidesScrollers(true);
        scroll.setDrawsBackground(false);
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
            empty,
            notice,
            path,
            feedback,
            filter,
            refresh,
            copy,
            open,
        });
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
        let has_selection = controls.table.selected_trace().is_some();
        controls.copy.setEnabled(has_selection);
        controls.open.setEnabled(diagnostics_directory().is_some());
        controls
            .filter
            .selectItemAtIndex(if errors_only { 1 } else { 0 });
    }

    fn set_feedback(&self, text: &str) {
        self.controls()
            .feedback
            .setStringValue(&NSString::from_str(text));
    }

    fn controls(&self) -> &Controls {
        self.ivars().controls.get().expect("diagnostics controls")
    }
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
    Delegate::control_path()
        .unwrap_or_else(|_| std::path::PathBuf::from("/private/tmp/voiceport-control/control.sock"))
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
        "delivery_started" => "开始投递",
        "delivery" => "投递",
        "copied" => "复制",
        "capture_failure" => "采集失败",
        "capture_released" => "采集释放",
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
        _ => entry.stage,
    };
    format!("{kind} · {stage}")
}

fn result_label(entry: &Entry) -> String {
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
        other => other,
    };
    match entry.reason {
        Some(reason) => format!("{outcome} · {}", reason_label(reason)),
        None => outcome.to_owned(),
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
        Some(other) => other.into(),
        None => "—".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_content_free_and_compact() {
        assert_eq!(time_label(None), "—");
        assert_eq!(target_label(Some("web_editor")), "网页输入框");
        assert_eq!(target_label(None), "—");
        assert_eq!(reason_label("network"), "网络");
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
