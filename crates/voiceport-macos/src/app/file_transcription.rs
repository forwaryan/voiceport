//! File selection and result controls. The drop pasteboard is read only during a drop.
use super::*;
use crate::{
    file_export,
    file_transcription::{self as service, ExportFormat, Input, Plan, State},
};
use block2::RcBlock;
use objc2::{Message, rc::Weak};
use objc2_foundation::{NSArray, NSURL};
use std::{collections::HashSet, ffi::CStr, os::unix::ffi::OsStrExt, path::PathBuf};
use voiceport_core::audio::MAXIMUM_LOCAL_FILES;

#[path = "file_transcription_batch.rs"]
mod batch;
#[path = "file_transcription_export.rs"]
mod export;
#[path = "file_transcription_queue.rs"]
mod queue;
use batch::Batch;
use queue::Queue;

const SINGLE_FILE: service::Error =
    service::Error::new("invalid_file_count", "请只选择一个本地音频文件。");
const FILE_HINT: &str = "拖入 WAV、M4A 或 MP3 · 每个最多 20 MB / 180 秒";
const RESULT_HINT: &str = "文字保留在此页，导出时才保存";
const PAGE_WIDTH: f64 = 572.;
const PAGE_HEIGHT: f64 = 436.;
const QUEUE_WIDTH: f64 = 232.;
const DETAIL_X: f64 = 24. + QUEUE_WIDTH + 12.;

struct Selection {
    input: Input,
    name: String,
    attempted: bool,
}

// The menu can be empty during discovery. Only a page with no explicit choice
// may inherit the global dictation source when its rows are rebuilt.
#[derive(Default)]
enum FileSourceChoice {
    #[default]
    Inherit,
    Selected(String),
    Reselect,
}

struct PageOperation {
    id: String,
    file_name: String,
    plan: Plan,
}

pub(super) struct Page {
    view: Retained<DropArea>,
    choose: Retained<NSButton>,
    file_label: Retained<NSTextField>,
    queue: Retained<Queue>,
    queue_scroll: Retained<NSScrollView>,
    source: Retained<NSPopUpButton>,
    source_choice: RefCell<FileSourceChoice>,
    source_catalog_revision: Cell<u64>,
    destination: Retained<NSTextField>,
    start: Retained<NSButton>,
    cancel: Retained<NSButton>,
    activity: Retained<NSTextField>,
    notice: Retained<NSTextField>,
    result: Retained<NSTextView>,
    result_scroll: Retained<NSScrollView>,
    result_heading: Retained<NSTextField>,
    result_caption: Retained<NSTextView>,
    result_status: Retained<NSTextField>,
    queue_heading: Retained<NSTextField>,
    save_text: Retained<NSButton>,
    save_markdown: Retained<NSButton>,
    save_srt: Retained<NSButton>,
    save_batch: Retained<NSButton>,
    panel: RefCell<Option<Retained<NSSavePanel>>>,
    selection: RefCell<Option<Selection>>,
    batch: RefCell<Option<Batch>>,
    plan: RefCell<Option<Plan>>,
    language: RefCell<String>,
    operation: RefCell<Option<PageOperation>>,
    displayed_result: RefCell<Option<String>>,
    displayed_error: Cell<Option<&'static str>>,
    #[cfg(debug_assertions)]
    fixture: RefCell<Option<FixtureChoices>>,
}

fn set_label(field: &NSTextField, value: &str) {
    let value = NSString::from_str(value);
    if *field.stringValue() != *value {
        field.setStringValue(&value);
    }
}

pub(super) fn disambiguate_source_titles(rows: &mut [(String, String)]) {
    let key = |title: &str| {
        NSString::from_str(title)
            .precomposedStringWithCanonicalMapping()
            .to_string()
    };
    let mut used = HashSet::new();
    for (id, title) in rows {
        if used.insert(key(title)) {
            continue;
        }
        let qualified = format!("{title} · {id}");
        title.clone_from(&qualified);
        let mut number = 2;
        while !used.insert(key(title)) {
            // A configured name may already include the ID and a number.
            *title = format!("{qualified} ({number})");
            number += 1;
        }
    }
}

fn path_from_url(url: &NSURL) -> Option<PathBuf> {
    if !url.isFileURL()
        || url.user().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.host().is_none_or(|host| {
            let host = host.to_string();
            host.is_empty() || host.eq_ignore_ascii_case("localhost")
        })
    {
        return None;
    }
    let mut buffer = [0; libc::PATH_MAX as usize];
    // On success NSURL writes a NUL-terminated filesystem path into this buffer.
    if !unsafe {
        url.getFileSystemRepresentation_maxLength(
            std::ptr::NonNull::from(&mut buffer[0]),
            buffer.len(),
        )
    } {
        return None;
    }
    let bytes = unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_bytes();
    let path = PathBuf::from(std::ffi::OsStr::from_bytes(bytes));
    path.is_absolute().then_some(path)
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_control() { '�' } else { c })
        .collect()
}

fn dropped_path(item: &NSPasteboardItem) -> Option<PathBuf> {
    let value = item.stringForType(unsafe { NSPasteboardTypeFileURL })?;
    let url = NSURL::URLWithString(&value)?;
    path_from_url(&url)
}

pub(super) struct DropTarget {
    owner: Weak<Delegate>,
    allows_batch: bool,
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = DropTarget]
    pub(super) struct DropArea;
    unsafe impl NSObjectProtocol for DropArea {}
    unsafe impl NSDraggingDestination for DropArea {
        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            if info
                .draggingSourceOperationMask()
                .contains(NSDragOperation::Copy)
            {
                NSDragOperation::Copy
            } else {
                NSDragOperation::None
            }
        }
        #[unsafe(method(performDragOperation:))]
        fn perform_drop(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            info.draggingSourceOperationMask()
                .contains(NSDragOperation::Copy)
                && self.accept_drop(info.draggingPasteboard().pasteboardItems().as_deref())
        }
    }
);

impl DropArea {
    pub(super) fn new(owner: &Delegate, frame: NSRect) -> Retained<Self> {
        Self::build(owner, frame, false)
    }

    fn build(owner: &Delegate, frame: NSRect, allows_batch: bool) -> Retained<Self> {
        let area = Self::alloc(owner.mtm()).set_ivars(DropTarget {
            owner: Weak::from_retained(&owner.retain()),
            allows_batch,
        });
        let area: Retained<Self> = unsafe { msg_send![super(area), initWithFrame: frame] };
        area.registerForDraggedTypes(&NSArray::from_slice(&[unsafe { NSPasteboardTypeFileURL }]));
        area
    }

    fn accept_drop(&self, items: Option<&NSArray<NSPasteboardItem>>) -> bool {
        let Some(owner) = self.ivars().owner.load() else {
            return false;
        };
        if owner.ivars().quitting.get() {
            return false;
        }
        let page = owner.present_file_page();
        if let Some(items) = items.filter(|items| self.ivars().allows_batch || items.count() == 1) {
            page.accept_paths(
                &owner,
                items.count(),
                items.iter().map(|item| dropped_path(&item)),
            )
        } else {
            page.accept_selection(&owner, Err(SINGLE_FILE))
        }
    }
}

impl Page {
    fn build(owner: &Delegate, bounds: NSRect) -> Self {
        let mtm = owner.mtm();
        let area = DropArea::build(owner, rect(0., 0., PAGE_WIDTH, PAGE_HEIGHT), true);
        let batch_hint = owner.caption(
            &area,
            "批量转写须先选 VoicePort 本机模型。",
            rect(150., 407., 398., 18.),
        );
        batch_hint.setAccessibilityElement(true);
        batch_hint.setAccessibilityIdentifier(Some(ns_string!("voiceport.file.batch-requirement")));
        let choose = owner.button(
            &area,
            "选择音频…",
            sel!(chooseFileTranscription:),
            18.,
            385.,
            120.,
        );
        let file_label = owner.label(&area, FILE_HINT, rect(150., 385., 398., 20.), 13.);
        file_label.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        file_label.setMaximumNumberOfLines(1);
        file_label.setAccessibilityIdentifier(Some(ns_string!("voiceport.file.selection")));
        let source_label = owner.label(&area, "来源", rect(24., 354., 74., 22.), 13.);
        let source = owner.popup(
            &area,
            &[],
            sel!(selectFileTranscriptionSource:),
            rect(95., 348., 451., 30.),
        );
        source_label.setAccessibilityIdentifier(Some(ns_string!("voiceport.file.source-label")));
        source.setAccessibilityLabel(Some(ns_string!("文件转写来源")));
        let destination = owner.label(&area, "", rect(24., 312., 524., 32.), 12.);
        destination
            .setAccessibilityIdentifier(Some(ns_string!("voiceport.file.audio-destination")));
        let start = owner.button(
            &area,
            "开始转写",
            sel!(startFileTranscription:),
            18.,
            278.,
            168.,
        );
        let cancel = owner.button(
            &area,
            "取消转写",
            sel!(cancelFileTranscription:),
            194.,
            278.,
            110.,
        );
        let activity = owner.label(&area, "", rect(317., 284., 231., 22.), 13.);
        activity.setAccessibilityIdentifier(Some(ns_string!("voiceport.file.state")));
        let notice = owner.label(&area, "", rect(24., 244., 524., 32.), 12.);
        notice.setAccessibilityIdentifier(Some(ns_string!("voiceport.file.notice")));
        let result_heading = owner.label(&area, "转写结果", rect(24., 219., 84., 22.), 14.);
        result_heading.setFont(Some(&NSFont::boldSystemFontOfSize(14.)));
        let queue_heading = owner.label(&area, "转写队列", rect(24., 219., 84., 22.), 14.);
        queue_heading.setFont(Some(&NSFont::boldSystemFontOfSize(14.)));
        queue_heading.setHidden(true);
        let queue_scroll = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            rect(24., 52., QUEUE_WIDTH, 162.),
        );
        queue_scroll.setHasVerticalScroller(true);
        queue_scroll.setBorderType(NSBorderType::BezelBorder);
        queue_scroll.setAutoresizingMask(NSAutoresizingMaskOptions::ViewHeightSizable);
        let queue = Queue::new(owner, queue_scroll.contentSize().width);
        queue_scroll.setDocumentView(Some(&queue));
        queue_scroll.setHidden(true);
        area.addSubview(&queue_scroll);
        let result_status = owner.caption(&area, RESULT_HINT, rect(112., 219., 180., 21.));
        // A selectable NSTextField label still declines keyboard focus. Keep the
        // complete name in a read-only text view and truncate only its layout.
        let result_caption =
            NSTextView::initWithFrame(NSTextView::alloc(mtm), rect(196., 219., 352., 21.));
        result_caption.setEditable(false);
        result_caption.setSelectable(true);
        result_caption.setRichText(false);
        result_caption.setDrawsBackground(false);
        result_caption.setVerticallyResizable(false);
        result_caption.setTextContainerInset(NSSize::new(0., 0.));
        result_caption.setFont(Some(&NSFont::systemFontOfSize(11.)));
        result_caption.setTextColor(Some(&NSColor::secondaryLabelColor()));
        let container = unsafe { result_caption.textContainer() }.unwrap();
        container.setLineFragmentPadding(0.);
        container.setWidthTracksTextView(true);
        container.setHeightTracksTextView(true);
        container.setMaximumNumberOfLines(1);
        container.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        area.addSubview(&result_caption);
        result_caption.setHidden(true);
        result_caption.setAccessibilityElement(false);
        result_caption.setAccessibilityRole(Some(unsafe { NSAccessibilityStaticTextRole }));
        result_caption.setAccessibilityLabel(Some(ns_string!("结果文件名")));
        result_caption
            .setAccessibilityIdentifier(Some(ns_string!("voiceport.file.result-details")));
        let scroll =
            NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(24., 52., 524., 162.));
        scroll.setHasVerticalScroller(true);
        scroll.setBorderType(NSBorderType::BezelBorder);
        let result = crate::app::manual_copy::ManualCopyText::view(
            mtm,
            owner,
            voiceport_control::trace::operations::CopyRoute::FileTranscription,
            rect(0., 0., 524., 162.),
        );
        result.setEditable(false);
        result.setSelectable(true);
        result.setRichText(false);
        result.setImportsGraphics(false);
        result.setAutomaticLinkDetectionEnabled(false);
        result.setFont(Some(&NSFont::systemFontOfSize(13.)));
        result.setTextContainerInset(NSSize::new(8., 7.));
        result.setVerticallyResizable(true);
        result.setHorizontallyResizable(false);
        result.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        if let Some(container) = unsafe { result.textContainer() } {
            container.setWidthTracksTextView(true);
        }
        result.setAccessibilityLabel(Some(ns_string!("文件转写结果")));
        result.setAccessibilityIdentifier(Some(ns_string!("voiceport.file.result")));
        scroll.setDocumentView(Some(&result));
        area.addSubview(&scroll);
        let save_text = owner.button(
            &area,
            "导出 TXT…",
            sel!(exportFileTranscriptionText:),
            18.,
            12.,
            111.,
        );
        let save_markdown = owner.button(
            &area,
            "导出 Markdown…",
            sel!(exportFileTranscriptionMarkdown:),
            137.,
            12.,
            148.,
        );
        let save_srt = owner.button(
            &area,
            "导出 SRT…",
            sel!(exportFileTranscriptionSrt:),
            293.,
            12.,
            104.,
        );
        save_srt.setAccessibilityIdentifier(Some(ns_string!("voiceport.file.export-srt")));
        save_srt.setEnabled(false);
        let save_batch = owner.button(
            &area,
            "导出成功项…",
            sel!(exportFileBatch:),
            405.,
            12.,
            126.,
        );
        save_batch.setAccessibilityElement(true);
        save_batch.setAccessibilityRole(Some(unsafe { NSAccessibilityButtonRole }));
        save_batch.setAccessibilityIdentifier(Some(ns_string!("voiceport.file.export-successes")));
        save_batch.setAccessibilityLabel(Some(ns_string!("导出成功项")));
        save_batch.setHidden(true);
        save_batch.setEnabled(false);
        let fixed_width: [&NSView; 7] = [
            &choose,
            &source_label,
            &start,
            &cancel,
            &result_heading,
            &result_status,
            &queue_heading,
        ];
        for view in fixed_width {
            view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
        }
        let flexible_width: [&NSView; 7] = [
            &batch_hint,
            &file_label,
            &source,
            &destination,
            &activity,
            &notice,
            &result_caption,
        ];
        for view in flexible_width {
            view.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewMinYMargin
                    | NSAutoresizingMaskOptions::ViewWidthSizable,
            );
        }
        scroll.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        start.setEnabled(false);
        cancel.setEnabled(false);
        source.setEnabled(false);
        save_text.setEnabled(false);
        save_markdown.setEnabled(false);
        area.setFrame(bounds);
        Self {
            view: area,
            choose,
            file_label,
            queue,
            queue_scroll,
            source,
            source_choice: RefCell::default(),
            source_catalog_revision: Cell::new(0),
            destination,
            start,
            cancel,
            activity,
            notice,
            result,
            result_scroll: scroll,
            result_heading,
            result_caption,
            result_status,
            queue_heading,
            save_text,
            save_markdown,
            save_srt,
            save_batch,
            panel: RefCell::new(None),
            selection: RefCell::new(None),
            batch: RefCell::new(None),
            plan: RefCell::new(None),
            language: RefCell::new(String::new()),
            operation: RefCell::new(None),
            displayed_result: RefCell::new(None),
            displayed_error: Cell::new(None),
            #[cfg(debug_assertions)]
            fixture: RefCell::new(None),
        }
    }

    pub(super) fn content_view(&self) -> Retained<NSView> {
        self.view.clone().into_super()
    }

    pub(super) fn key_views(&self) -> [&NSView; 11] {
        [
            &self.choose,
            &self.source,
            &self.start,
            &self.cancel,
            &self.queue,
            &self.result_caption,
            &self.result,
            &self.save_text,
            &self.save_markdown,
            &self.save_srt,
            &self.save_batch,
        ]
    }

    fn accept_selection(
        &self,
        owner: &Delegate,
        selection: Result<PathBuf, service::Error>,
    ) -> bool {
        if owner.ivars().quitting.get() || !self.choose.isEnabled() {
            return false;
        }
        let (path, input) =
            match selection.and_then(|path| Input::open(&path).map(|input| (path, input))) {
                Ok(selected) => selected,
                Err(error) => {
                    if self.batch.borrow().is_some() {
                        set_label(&self.notice, error.message);
                        return false;
                    }
                    self.selection.borrow_mut().take();
                    self.plan.borrow_mut().take();
                    set_label(&self.file_label, FILE_HINT);
                    self.file_label.setToolTip(None);
                    set_label(&self.destination, "");
                    self.destination.setToolTip(None);
                    owner.with_controller(|controller| self.refresh(controller));
                    set_label(&self.notice, error.message);
                    return false;
                }
            };
        let name = file_name(&path);
        set_label(&self.file_label, &name);
        self.file_label.setToolTip(Some(&NSString::from_str(&name)));
        self.selection.replace(Some(Selection {
            input,
            name,
            attempted: false,
        }));
        set_label(&self.notice, "");
        owner.with_controller(|controller| {
            if self.batch.borrow_mut().take().is_some() {
                self.queue.replace_files(std::iter::empty());
                controller.file_jobs.clear_page_batch();
            }
            self.prepare_sources(controller);
            self.refresh(controller);
        });
        true
    }

    fn prepare_sources(&self, controller: &Controller) {
        *self.language.borrow_mut() = controller.language.clone();
        let current_title = controller
            .catalog
            .entries
            .iter()
            .find(|entry| entry.id == controller.source_id)
            .map_or("当前听写来源", |entry| entry.title.as_str());
        let mut rows = vec![(controller.source_id.clone(), current_title.to_owned())];
        rows.extend(
            service::sources(&controller.catalog, &controller.language)
                .into_iter()
                .filter(|target| target.source != controller.source_id)
                .map(|target| (target.source, target.source_name)),
        );
        disambiguate_source_titles(&mut rows);
        picker::set_rows(&self.source, &rows);
        self.source_catalog_revision
            .set(controller.catalog_revision);
        match &*self.source_choice.borrow() {
            FileSourceChoice::Inherit => {}
            FileSourceChoice::Selected(id) => {
                picker::select_id(&self.source, id);
            }
            FileSourceChoice::Reselect => self.source.selectItem(None),
        }
        self.resolve_selected_source(controller);
    }

    fn local_plan(&self) -> Option<Plan> {
        self.plan.borrow().clone().filter(|plan| {
            plan.target.destination == service::Destination::OnDevice
                && picker::selected_id(&self.source).as_deref() == Some(plan.target.source.as_str())
        })
    }

    fn select_source(&self, owner: &Delegate) {
        if self.source.isEnabled() {
            self.source_choice.replace(
                picker::selected_id(&self.source)
                    .map_or(FileSourceChoice::Reselect, FileSourceChoice::Selected),
            );
            owner.with_controller(|controller| {
                self.resolve_selected_source(controller);
                self.refresh(controller);
            });
        }
    }

    fn require_reselection(&self) {
        self.source_choice.replace(FileSourceChoice::Reselect);
        self.source.selectItem(None);
        self.plan.borrow_mut().take();
        let message = "所选来源不可用，请重新选择。";
        set_label(&self.destination, message);
        self.destination
            .setToolTip(Some(&NSString::from_str(message)));
    }

    fn resolve_selected_source(&self, controller: &Controller) {
        let plan = picker::selected_id(&self.source)
            .ok_or("所选来源不可用，请重新选择。")
            .and_then(|id| {
                service::Plan::resolve(&controller.catalog, &id, &self.language.borrow())
                    .map_err(|error| error.message)
            });
        match plan {
            Ok(plan) => {
                let detail = plan.target.confirmation_detail();
                set_label(&self.destination, &detail);
                self.destination
                    .setToolTip(Some(&NSString::from_str(&detail)));
                *self.plan.borrow_mut() = Some(plan);
            }
            Err(_) if !matches!(*self.source_choice.borrow(), FileSourceChoice::Inherit) => {
                self.require_reselection();
            }
            Err(message) => {
                set_label(&self.destination, message);
                self.destination
                    .setToolTip(Some(&NSString::from_str(message)));
                self.plan.borrow_mut().take();
            }
        }
    }

    fn destination_alert(owner: &Delegate, detail: &str) -> Retained<NSAlert> {
        let alert = owner.workflow_alert(
            "确认文件转写的音频去向？",
            "请核对完整来源标识、去向和语言。",
            &["取消", "同意发送并转写"],
        );
        let view = NSView::initWithFrame(NSView::alloc(owner.mtm()), rect(0., 0., 410., 160.));
        owner.workflow_text(&view, detail, "文件转写来源和音频去向", 0., 160., false);
        alert.setAccessoryView(Some(&view));
        alert
    }

    fn start(&self, owner: &Delegate) {
        self.start_with_confirmation(owner, |detail| {
            Self::destination_alert(owner, detail).runModal() == NSAlertSecondButtonReturn
        });
    }

    fn start_with_confirmation(&self, owner: &Delegate, confirm: impl FnOnce(&str) -> bool) {
        if owner.ivars().quitting.get() || !self.start.isEnabled() {
            return;
        }
        if self.batch.borrow().is_some() {
            owner.with_controller(|controller| {
                if let Some(batch) = self.batch.borrow_mut().as_mut() {
                    set_label(&self.notice, "");
                    batch.start(controller);
                }
                self.refresh(controller);
            });
            return;
        }
        let Some(plan) = self.plan.borrow().clone() else {
            return;
        };
        if picker::selected_id(&self.source).as_deref() != Some(plan.target.source.as_str()) {
            // A changed selection needs its own destination prompt and consent.
            self.select_source(owner);
            return;
        }
        let Some(input) = self
            .selection
            .borrow()
            .as_ref()
            .map(|file| file.input.clone())
        else {
            return;
        };
        if plan.target.destination.requires_confirmation() {
            let size = self.destination.bounds().size;
            let clipped = self.destination.cell().is_none_or(|cell| {
                cell.cellSizeForBounds(rect(0., 0., size.width, f64::MAX))
                    .height
                    > size.height
            });
            if clipped && !confirm(&plan.target.confirmation_detail()) {
                return;
            }
        }
        // A modal run loop may have refreshed the page or replaced the selected file.
        if owner.ivars().quitting.get()
            || !self.start.isEnabled()
            || self.plan.borrow().as_ref() != Some(&plan)
            || picker::selected_id(&self.source).as_deref() != Some(plan.target.source.as_str())
            || !self
                .selection
                .borrow()
                .as_ref()
                .is_some_and(|file| file.input.same_selection(&input))
        {
            return;
        }
        owner.with_controller(|controller| {
            if !controller.busy() {
                let _ = self.start_one(controller, plan, true);
            }
        });
    }

    fn start_one(
        &self,
        controller: &mut Controller,
        plan: Plan,
        accept_upload: bool,
    ) -> Result<service::Status, service::Error> {
        let launch = {
            let mut selection = self.selection.borrow_mut();
            let selection = selection.as_mut().ok_or(SINGLE_FILE)?;
            controller
                .start_prepared_file(selection.input.clone(), plan.clone(), accept_upload)
                .inspect(|status| {
                    selection.attempted = true;
                    controller.file_jobs.keep_for_page(&status.operation);
                    self.operation.replace(Some(PageOperation {
                        id: status.operation.clone(),
                        file_name: selection.name.clone(),
                        plan,
                    }));
                    self.displayed_error.set(None);
                })
        };
        match &launch {
            Ok(_) => set_label(&self.notice, ""),
            Err(error) => {
                if error.code == "source_changed" {
                    self.selection.borrow_mut().take();
                    self.require_reselection();
                } else if error.code == "source_unavailable" {
                    self.require_reselection();
                }
                set_label(&self.notice, error.message);
            }
        }
        self.refresh(controller);
        launch
    }

    pub(super) fn gui_job_snapshot(&self, jobs: &service::Jobs) -> serde_json::Value {
        if let Some(batch) = self.batch.borrow().as_ref() {
            return batch.job_snapshot(jobs);
        }
        let operation = self.operation.borrow();
        let Some(status) = operation.as_ref().and_then(|job| jobs.status(&job.id).ok()) else {
            return serde_json::Value::Null;
        };
        serde_json::json!({"kind":"single", "status": status, "retry_possible": self.retry_plan(status).is_some()})
    }

    pub(super) fn owns_gui_job(&self, id: &str) -> bool {
        if let Some(batch) = self.batch.borrow().as_ref() {
            batch.owns_job(id)
        } else {
            self.operation
                .borrow()
                .as_ref()
                .is_some_and(|job| job.id == id)
        }
    }

    pub(super) fn retry_plan(&self, status: &service::Status) -> Option<Plan> {
        if status.state != State::Failed
            || status.error.as_ref().is_some_and(requires_new_file)
            || self.batch.borrow().is_some()
            || self.panel.borrow().is_some()
            || !self
                .selection
                .borrow()
                .as_ref()
                .is_some_and(|selection| selection.attempted)
        {
            return None;
        }
        let job = self.operation.borrow();
        let job = job.as_ref().filter(|job| job.id == status.operation)?;
        let current = self.plan.borrow();
        (current.as_ref() == Some(&job.plan)
            && job.plan.target == status.target
            && picker::selected_id(&self.source).as_deref()
                == Some(job.plan.target.source.as_str()))
        .then(|| job.plan.clone())
    }

    pub(super) fn retry_gui_job(
        &self,
        c: &mut Controller,
        plan: Plan,
        accept_upload: bool,
    ) -> Result<service::Status, service::Error> {
        self.start_one(c, plan, accept_upload)
    }

    fn set_batch_layout(&self, batch: bool) {
        let hidden = !batch;
        if self.queue_scroll.isHidden() == hidden {
            return;
        }
        self.queue_scroll.setHidden(hidden);
        self.queue_heading.setHidden(hidden);
        self.save_batch.setHidden(hidden);
        let left = if batch { DETAIL_X } else { 24. };
        let right = self.view.bounds().size.width - 24.;
        self.result_status.setHidden(batch);
        let name_x = left + if batch { 88. } else { 172. };
        for (view, x) in [
            (&*self.result_scroll as &NSView, left),
            (&*self.result_caption, name_x),
        ] {
            let mut frame = view.frame();
            frame.origin.x = x;
            frame.size.width = right - x;
            view.setFrame(frame);
        }
        let mut heading = self.result_heading.frame();
        heading.origin.x = left;
        self.result_heading.setFrame(heading);
    }

    fn refresh(&self, controller: &Controller) {
        let batch = self.batch.borrow();
        self.set_batch_layout(batch.is_some());
        if let Some(batch) = batch.as_ref() {
            set_label(&self.result_heading, "转写结果");
            self.refresh_batch(batch, controller);
            return;
        }
        self.save_batch.setEnabled(false);
        let reselect = matches!(*self.source_choice.borrow(), FileSourceChoice::Reselect);
        if (self.selection.borrow().is_none() || reselect) && self.panel.borrow().is_none() {
            if controller.discovering() && self.source.numberOfItems() != 0 {
                self.source.removeAllItems();
                self.plan.borrow_mut().take();
                set_label(&self.destination, "");
                self.destination.setToolTip(None);
            } else if !controller.discovering()
                && (self.source.numberOfItems() == 0
                    || self.source_catalog_revision.get() != controller.catalog_revision
                    || *self.language.borrow() != controller.language)
            {
                self.prepare_sources(controller);
            }
        }
        let operation = self.operation.borrow();
        let current = operation
            .as_ref()
            .and_then(|job| controller.file_jobs.result(&job.id).ok());
        let status = current.map(|(status, _)| status);
        let state = status.map(|status| status.state);
        let error = status.and_then(|status| status.error.as_ref());
        let pending = matches!(state, Some(State::Working | State::Cancelling));
        let has_result = state == Some(State::Ready);
        let needs_new_file = error.is_some_and(requires_new_file);
        let attempted = self
            .selection
            .borrow()
            .as_ref()
            .is_some_and(|file| file.attempted);
        if attempted && (has_result || needs_new_file) {
            self.selection.borrow_mut().take();
            if !has_result || self.local_plan().is_none() {
                self.plan.borrow_mut().take();
            }
        }
        let selected = self.selection.borrow().is_some();
        let new_selection = selected && !attempted;
        let can_select = !pending && self.panel.borrow().is_none();
        if can_select
            && selected
            && !controller.discovering()
            && matches!(*self.source_choice.borrow(), FileSourceChoice::Selected(_))
            && self
                .plan
                .borrow()
                .as_ref()
                .is_some_and(|p| p.verify_source(&controller.catalog).is_err())
        {
            self.require_reselection();
        }
        self.choose.setEnabled(can_select);
        self.source
            .setEnabled(can_select && !controller.discovering());
        let plan = self.plan.borrow();
        self.start
            .setEnabled(can_select && !controller.busy() && selected && plan.is_some());
        let retry =
            selected && attempted && matches!(state, Some(State::Failed | State::Cancelled));
        let external = plan
            .as_ref()
            .is_some_and(|plan| plan.target.destination.requires_confirmation());
        let start_title = match (external, retry) {
            (true, true) => ns_string!("同意发送并重试"),
            (false, true) => ns_string!("重试转写"),
            (true, false) => ns_string!("同意发送并转写"),
            (false, false) => ns_string!("开始转写"),
        };
        if *self.start.title() != *start_title {
            self.start.setTitle(start_title);
        }
        let cleanup = error.is_some_and(|error| error.code == "cleanup_pending");
        let cancel_title = if cleanup {
            ns_string!("检查退出状态")
        } else {
            ns_string!("取消转写")
        };
        if *self.cancel.title() != *cancel_title {
            self.cancel.setTitle(cancel_title);
        }
        self.cancel
            .setEnabled(cleanup || state == Some(State::Working));
        self.save_text.setEnabled(can_select && has_result);
        self.save_markdown.setEnabled(can_select && has_result);
        self.refresh_subtitle_export(
            &controller.file_jobs,
            operation.as_ref().map(|job| job.id.as_str()),
            can_select && has_result,
        );
        let activity = match state {
            _ if cleanup => "等待外部程序退出",
            Some(State::Working) => "正在转写…",
            Some(State::Cancelling) => "正在取消…",
            _ if controller.busy() => "正在处理其他任务…",
            _ if new_selection => "待转写",
            Some(State::Ready) => "转写完成",
            Some(State::Failed) => "转写失败",
            Some(State::Cancelled) => "已取消",
            None => "",
        };
        set_label(&self.activity, activity);
        let error_code = error.map(|error| error.code);
        if self.displayed_error.replace(error_code) != error_code {
            let message = if state == Some(State::Cancelled)
                && status.is_some_and(|status| status.target.destination.requires_confirmation())
            {
                "文件转写已取消。已发送的音频无法撤回。"
            } else {
                error.map_or("", |error| error.message)
            };
            set_label(&self.notice, message);
        }
        let text = current.and_then(|(_, text)| text);
        let previous = new_selection && text.is_some();
        set_label(
            &self.result_heading,
            if previous {
                "上次结果"
            } else {
                "转写结果"
            },
        );
        if let Some((job, text)) = operation.as_ref().zip(text) {
            self.show_result(Some((&job.id, &job.file_name, text)));
        } else {
            self.show_result(None);
        }
    }

    fn show_result(&self, result: Option<(&str, &str, &str)>) {
        let desired = result.map(|(id, _, _)| id);
        let mut displayed = self.displayed_result.borrow_mut();
        if displayed.as_deref() != desired {
            self.result
                .setString(&NSString::from_str(result.map_or("", |(_, _, text)| text)));
            *displayed = desired.map(str::to_owned);
            let caption = result.map_or("", |(_, name, _)| name);
            self.result_caption.setHidden(result.is_none());
            self.result_caption
                .setAccessibilityElement(result.is_some());
            let width = if result.is_some() { 80. } else { 180. };
            self.result_status.setFrameSize(NSSize::new(width, 21.));
            set_label(
                &self.result_status,
                if result.is_some() {
                    "仅在此页显示"
                } else {
                    RESULT_HINT
                },
            );
            self.result_caption.setString(&NSString::from_str(caption));
            self.result_caption
                .setToolTip(result.map(|_| NSString::from_str(caption)).as_deref());
        }
    }

    fn accept_paths(
        &self,
        owner: &Delegate,
        count: usize,
        mut paths: impl Iterator<Item = Option<PathBuf>>,
    ) -> bool {
        if owner.ivars().quitting.get() || !self.choose.isEnabled() {
            return false;
        }
        if count == 1 {
            return self.accept_selection(owner, paths.next().flatten().ok_or(SINGLE_FILE));
        }
        let Some(plan) = self.local_plan().filter(|_| count > 1) else {
            return self.accept_selection(owner, Err(SINGLE_FILE));
        };
        if count > MAXIMUM_LOCAL_FILES {
            set_label(
                &self.notice,
                &format!("每批最多选择 {MAXIMUM_LOCAL_FILES} 个本地音频文件。"),
            );
            return false;
        }
        let Some(paths) = paths.collect() else {
            set_label(&self.notice, "请选择本地音频文件。");
            return false;
        };
        self.accept_batch(owner, paths, plan);
        true
    }

    fn finish_open(&self, owner: &Delegate, urls: &NSArray<NSURL>) {
        self.accept_paths(
            owner,
            urls.count(),
            urls.iter().map(|url| path_from_url(&url)),
        );
    }

    fn finish_export(
        &self,
        owner: &Delegate,
        operation: &str,
        url: Option<&NSURL>,
        format: ExportFormat,
    ) {
        let Some(path) = url.and_then(path_from_url) else {
            set_label(&self.notice, "请选择本地保存路径。");
            return;
        };
        owner.with_controller(|controller| {
            let message = match controller.file_jobs.export(operation, &path, format) {
                Ok(()) => "已导出转写结果。",
                Err(error) => error.message,
            };
            set_label(&self.notice, message);
            self.refresh(controller);
        });
    }
}

fn requires_new_file(error: &service::Error) -> bool {
    matches!(
        error.code,
        "invalid_audio" | "file_changed" | "file_read_error"
    )
}

impl Delegate {
    fn file_page(&self) -> &Page {
        self.ivars().file_page.get().expect("mounted file page")
    }

    pub(super) fn file_page_with_bounds(&self, bounds: NSRect) -> &Page {
        self.ivars()
            .file_page
            .get_or_init(|| Page::build(self, bounds))
    }

    fn present_file_page(&self) -> &Page {
        #[cfg(debug_assertions)]
        if let Some(page) = self.ivars().file_page.get()
            && page.fixture.borrow().is_some()
        {
            self.with_controller(|controller| page.refresh(controller));
            return page;
        }
        self.show_workbench_page(workbench::Page::Files);
        self.refresh_file_page();
        self.file_page()
    }

    pub(super) fn show_file_transcription(&self) {
        if !self.ivars().quitting.get() {
            self.present_file_page();
        }
    }

    pub(super) fn choose_file_transcription(&self) {
        if self.ivars().quitting.get() {
            return;
        }
        let page = self.present_file_page();
        if !page.choose.isEnabled() {
            return;
        }
        #[cfg(debug_assertions)]
        if let Some(fixture) = page.fixture.borrow_mut().as_mut() {
            if let Some(choice) = fixture.open.take() {
                page.finish_open(self, &choice);
            }
            return;
        }
        let Some(window) = page.view.window() else {
            return;
        };
        let panel = NSOpenPanel::openPanel(self.mtm());
        panel.setCanChooseFiles(true);
        panel.setCanChooseDirectories(false);
        let local = page.local_plan().is_some();
        panel.setAllowsMultipleSelection(local);
        panel.setResolvesAliases(false);
        panel.setTreatsFilePackagesAsDirectories(false);
        let message = if local {
            format!("最多 {MAXIMUM_LOCAL_FILES} 个 WAV、M4A 或 MP3，每个最多 20 MB / 180 秒。")
        } else {
            "WAV、M4A 或 MP3，最多 20 MB / 180 秒。选择 VoicePort 本机模型后可多选。".into()
        };
        panel.setMessage(Some(&NSString::from_str(&message)));
        #[allow(deprecated)]
        panel.setAllowedFileTypes(Some(&NSArray::from_slice(&[
            ns_string!("wav"),
            ns_string!("m4a"),
            ns_string!("mp3"),
        ])));
        *page.panel.borrow_mut() = Some(panel.clone().into_super());
        self.refresh_file_page();
        let owner = self.retain();
        let selected_panel = panel.clone();
        self.suspend_space_stop();
        panel.beginSheetModalForWindow_completionHandler(
            &window,
            &RcBlock::new(move |response| {
                let page = owner.file_page();
                page.panel.borrow_mut().take();
                owner.with_controller(|controller| page.refresh(controller));
                if response == NSModalResponseOK {
                    page.finish_open(&owner, &selected_panel.URLs());
                }
            }),
        );
    }

    pub(super) fn select_file_transcription_source(&self) {
        self.file_page().select_source(self);
    }

    pub(super) fn select_file_batch_result(&self) {
        let page = self.file_page();
        set_label(&page.notice, "");
        self.with_controller(|controller| page.refresh(controller));
    }

    pub(super) fn start_file_transcription(&self) {
        self.file_page().start(self);
    }

    pub(super) fn cancel_file_transcription(&self) {
        let page = self.file_page();
        if !page.cancel.isEnabled() {
            return;
        }
        self.with_controller(|controller| {
            if let Some(batch) = page.batch.borrow_mut().as_mut() {
                batch.cancel(&mut controller.file_jobs);
            } else if let Some(operation) = page.operation.borrow().as_ref() {
                let _ = controller.file_jobs.cancel(&operation.id);
            }
            page.refresh(controller);
        });
    }

    pub(super) fn export_file_transcription(&self, format: ExportFormat) {
        let page = self.file_page();
        let button = match format {
            ExportFormat::Text => &page.save_text,
            ExportFormat::Markdown => &page.save_markdown,
            ExportFormat::Srt => &page.save_srt,
        };
        if self.ivars().quitting.get() || !button.isEnabled() {
            return;
        }
        let Some(operation) = page.export_operation() else {
            return;
        };
        #[cfg(debug_assertions)]
        if let Some(fixture) = page.fixture.borrow_mut().as_mut() {
            if let Some(choice) = fixture.save.take() {
                page.finish_export(self, &operation, Some(&choice), format);
            }
            return;
        }
        let Some(window) = page.view.window() else {
            return;
        };
        let panel = NSSavePanel::savePanel(self.mtm());
        panel.setCanCreateDirectories(true);
        let extension = NSString::from_str(format.extension());
        panel.setNameFieldStringValue(&NSString::from_str(&format!(
            "{}.{}",
            file_export::DEFAULT_NAME,
            format.extension()
        )));
        panel.setMessage(Some(ns_string!("请使用新文件名。")));
        #[allow(deprecated)]
        panel.setAllowedFileTypes(Some(&NSArray::from_slice(&[&*extension])));
        *page.panel.borrow_mut() = Some(panel.clone());
        self.refresh_file_page();
        let owner = self.retain();
        let selected_panel = panel.clone();
        panel.beginSheetModalForWindow_completionHandler(
            &window,
            &RcBlock::new(move |response| {
                let page = owner.file_page();
                page.panel.borrow_mut().take();
                if response == NSModalResponseOK && !owner.ivars().quitting.get() {
                    page.finish_export(&owner, &operation, selected_panel.URL().as_deref(), format);
                }
                owner.with_controller(|controller| page.refresh(controller));
            }),
        );
    }

    pub(super) fn export_file_batch(&self) {
        let page = self.file_page();
        if self.ivars().quitting.get() || !page.save_batch.isEnabled() {
            return;
        }
        #[cfg(debug_assertions)]
        if let Some(fixture) = page.fixture.borrow_mut().as_mut() {
            if let Some((directory, format)) = fixture.batch_save.take() {
                page.finish_batch_export(self, Some(&directory), format);
            }
            return;
        }
        let Some(window) = page.view.window() else {
            return;
        };
        let mtm = self.mtm();
        let accessory = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., 238., 38.));
        self.label(&accessory, "格式", rect(14., 8., 54., 22.), 13.);
        let formats = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            rect(70., 5., 152., 28.),
            false,
        );
        let choices = page.batch_export_formats(self);
        for (_, title) in &choices {
            formats.addItemWithTitle(title);
        }
        formats.setAccessibilityLabel(Some(ns_string!("导出格式")));
        accessory.addSubview(&formats);

        let panel = NSOpenPanel::openPanel(mtm);
        panel.setCanChooseFiles(false);
        panel.setCanChooseDirectories(true);
        panel.setCanCreateDirectories(true);
        panel.setAllowsMultipleSelection(false);
        panel.setResolvesAliases(false);
        panel.setTreatsFilePackagesAsDirectories(false);
        panel.setPrompt(Some(ns_string!("导出")));
        panel.setMessage(Some(ns_string!("请选择保存目录和导出格式。")));
        #[allow(deprecated)]
        panel.setAllowedFileTypes(None);
        panel.setAccessoryView(Some(&accessory));
        panel.setAccessoryViewDisclosed(true);
        *page.panel.borrow_mut() = Some(panel.clone().into_super());
        self.refresh_file_page();
        let owner = self.retain();
        let selected_panel = panel.clone();
        panel.beginSheetModalForWindow_completionHandler(
            &window,
            &RcBlock::new(move |response| {
                let page = owner.file_page();
                page.panel.borrow_mut().take();
                if response == NSModalResponseOK
                    && !owner.ivars().quitting.get()
                    && let Some(&(format, _)) = choices.get(formats.indexOfSelectedItem() as usize)
                {
                    page.finish_batch_export(&owner, selected_panel.URL().as_deref(), format);
                }
                selected_panel.setAccessoryView(None);
                selected_panel.setPrompt(None);
                owner.with_controller(|controller| page.refresh(controller));
            }),
        );
    }

    pub(super) fn refresh_file_page(&self) {
        if let Some(page) = self.ivars().file_page.get() {
            self.with_controller(|controller| {
                if !self.ivars().quitting.get()
                    && let Some(batch) = page.batch.borrow_mut().as_mut()
                {
                    batch.advance(controller);
                }
                page.refresh(controller);
            });
        }
    }

    pub(super) fn file_sheet_open(&self) -> bool {
        self.ivars()
            .file_page
            .get()
            .is_some_and(|page| page.panel.borrow().is_some())
    }

    pub(super) fn close_file_sheet(&self) {
        if let Some(page) = self.ivars().file_page.get() {
            let panel = page.panel.borrow().clone();
            if let Some(panel) = panel {
                unsafe {
                    panel.cancel(None);
                }
            }
        }
    }
}

#[cfg(debug_assertions)]
#[derive(Default)]
struct FixtureChoices {
    open: Option<Retained<NSArray<NSURL>>>,
    save: Option<Retained<NSURL>>,
    batch_save: Option<(Retained<NSURL>, ExportFormat)>,
}

#[cfg(debug_assertions)]
#[path = "file_transcription_fixture.rs"]
mod fixture;
#[cfg(debug_assertions)]
#[doc(hidden)]
pub use fixture::isolated_file_transcription_regression;
