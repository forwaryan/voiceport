//! Native workbench page for recent dictations.
use super::*;
use crate::controller::recent_dictations::{ApplicationFilter, search::HistorySearch};
use objc2::{Message, rc::Weak};
use voiceport_control::HistoryDelivery;

const PAGE_SIZE: usize = 20;
const ROW_HEIGHT: f64 = 28.;
const ROW_PITCH: f64 = 29.;
const LIST_TOP_INSET: f64 = 102.;
const LIST_BOTTOM_INSET: f64 = 16.;
const LIST_DETAIL_HEIGHT: f64 = 144.;
const ALL_APPLICATIONS: &str = "所有应用";
const UNKNOWN_APPLICATION: &str = "应用未知";

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    struct RowList;

    impl RowList {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

const DELIVERY_FILTERS: [(Option<HistoryDelivery>, &str); 6] = [
    (None, "所有投递状态"),
    (Some(HistoryDelivery::Confirmed), "已确认"),
    (Some(HistoryDelivery::Failed), "明确失败"),
    (Some(HistoryDelivery::Uncertain), "未验证、未知或部分投递"),
    (Some(HistoryDelivery::NotSent), "未投递"),
    (Some(HistoryDelivery::Pending), "等待投递或确认"),
];

#[cfg(debug_assertions)]
mod fixture;
#[cfg(debug_assertions)]
pub(in crate::app) use fixture::{
    capture_pages, run as run_fixture, verify_restored_history, verify_search_recovery,
};

struct Controls {
    previous: Retained<NSButton>,
    next: Retained<NSButton>,
    position: Retained<NSTextField>,
    retention: Retained<NSTextField>,
    clear: Retained<NSButton>,
    search: Retained<NSSearchField>,
    delivery: Retained<NSPopUpButton>,
    application: Retained<NSPopUpButton>,
    empty: Retained<NSTextField>,
    list: Retained<NSScrollView>,
    list_document: Retained<RowList>,
    rows: [Retained<NSButton>; PAGE_SIZE],
    context: Retained<NSTextField>,
    detail: Retained<NSScrollView>,
    text: Retained<NSTextView>,
    copy: Retained<NSButton>,
    feedback: Retained<NSTextField>,
}

#[derive(PartialEq)]
struct PageRequest {
    revision: u64,
    page: usize,
    query: String,
    delivery: Option<HistoryDelivery>,
    application: String,
    warning: Option<&'static str>,
}

pub(in crate::app) struct Ivars {
    owner: Weak<Delegate>,
    controls: OnceCell<Controls>,
    entries: RefCell<Vec<RecentDictationMetadata>>,
    selection: RefCell<Option<String>>,
    copy_attempted: Cell<bool>,
    page: Cell<usize>,
    rendered: RefCell<Option<PageRequest>>,
    applications_revision: Cell<Option<u64>>,
    search: RefCell<Option<HistorySearch>>,
    clear_feedback: RefCell<Option<(u64, String)>>,
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    pub(in crate::app) struct HistoryPage;

    impl HistoryPage {
        #[unsafe(method(viewDidHide))]
        fn view_did_hide(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidHide] };
            if self.ivars().controls.get().is_some() {
                self.clear_display();
            }
        }

        #[unsafe(method(viewDidUnhide))]
        fn view_did_unhide(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidUnhide] };
            if self.ivars().controls.get().is_some() {
                self.refresh_from_owner();
            }
        }

        #[unsafe(method(clearWorkbenchDictations:))]
        fn clear(&self, sender: &NSButton) {
            self.clear_with(sender, NSAlert::runModal);
        }

        #[unsafe(method(filterWorkbenchDictations:))]
        fn filter(&self, sender: &NSControl) {
            let Some(owner) = self.action_owner() else { return; };
            let controls = self.controls();
            let search: &NSControl = &controls.search;
            let delivery: &NSControl = &controls.delivery;
            let application: &NSControl = &controls.application;
            if sender.isEnabled()
                && [search, delivery, application].into_iter().any(|control| std::ptr::eq(control, sender))
                && let Ok(slot) = owner.ivars().controller.try_borrow()
                && let Some(c) = slot.as_ref()
            {
                let iv = self.ivars();
                iv.page.set(0);
                if iv.search.borrow().as_ref().is_some_and(HistorySearch::failed) {
                    iv.search.borrow_mut().take();
                    iv.rendered.borrow_mut().take();
                }
                self.refresh(c);
                self.scroll_list_to_top();
            }
        }

        #[unsafe(method(turnHistoryPage:))]
        fn turn_page(&self, sender: &NSButton) {
            if !sender.isEnabled() || self.action_owner().is_none() { return; }
            let page = &self.ivars().page;
            if std::ptr::eq(sender, &*self.controls().next) {
                page.set(page.get() + 1);
            } else if std::ptr::eq(sender, &*self.controls().previous) {
                page.set(page.get().saturating_sub(1));
            } else { return; }
            self.ivars().selection.borrow_mut().take();
            self.hide_detail();
            self.refresh_from_owner();
            self.scroll_list_to_top();
            if !sender.isEnabled() && self.has_focus(sender) {
                self.focus(&self.controls().rows[0]);
            }
        }

        #[unsafe(method(selectWorkbenchDictation:))]
        fn select(&self, sender: &NSButton) {
            let Some(owner) = self.action_owner() else { return; };
            if let Ok(slot) = owner.ivars().controller.try_borrow()
                && let Some(c) = slot.as_ref()
            {
                self.select_row(c, sender);
            }
        }

        #[unsafe(method(copyWorkbenchDictation:))]
        fn copy(&self, sender: &NSButton) {
            let Some(owner) = self.action_owner() else { return; };
            owner.with_controller(|c| {
                if let Some((Some(generation), text)) = self.copy_with(c, sender, |text| {
                    !Delivery::secure_input() && owner.copy_dictation_text(text)
                }) {
                    c.record_final_copy(generation, &text);
                }
            });
        }
    }
);

impl HistoryPage {
    pub(in crate::app) fn build(owner: &Delegate, frame: NSRect) -> Retained<Self> {
        let mtm = owner.mtm();
        let page = Self::alloc(mtm).set_ivars(Ivars {
            owner: Weak::from_retained(&owner.retain()),
            controls: OnceCell::new(),
            entries: RefCell::new(Vec::new()),
            selection: RefCell::new(None),
            copy_attempted: Cell::new(false),
            page: Cell::new(0),
            rendered: RefCell::new(None),
            applications_revision: Cell::new(None),
            search: RefCell::new(None),
            clear_feedback: RefCell::new(None),
        });
        let page: Retained<Self> = unsafe { msg_send![super(page), initWithFrame: frame] };
        let width = frame.size.width;
        let height = frame.size.height;
        let top = NSAutoresizingMaskOptions::ViewMinYMargin;
        let wide = NSAutoresizingMaskOptions::ViewWidthSizable;
        page.setAutoresizingMask(wide | NSAutoresizingMaskOptions::ViewHeightSizable);
        page.setAccessibilityIdentifier(Some(ns_string!("voiceport.workbench.history")));
        let title = owner.label(&page, "最近听写", rect(16., height - 38., 92., 24.), 17.);
        title.setFont(Some(&NSFont::systemFontOfSize_weight(17., unsafe {
            NSFontWeightSemibold
        })));
        title.setAutoresizingMask(top);
        let previous = page.button(
            "上一页",
            sel!(turnHistoryPage:),
            "previous",
            rect(width - 174., height - 39., 76., 28.),
        );
        let next = page.button(
            "下一页",
            sel!(turnHistoryPage:),
            "next",
            rect(width - 92., height - 39., 76., 28.),
        );
        for button in [&previous, &next] {
            button.setAutoresizingMask(top | NSAutoresizingMaskOptions::ViewMinXMargin);
            button.setEnabled(false);
        }
        let position = owner.label(&page, "", rect(106., height - 36., width - 284., 21.), 12.);
        position.setAlignment(NSTextAlignment::Right);
        position.setAutoresizingMask(top | wide);
        position
            .setAccessibilityIdentifier(Some(ns_string!("voiceport.workbench.history.position")));
        let retention = owner.caption(&page, "", rect(16., height - 58., width - 168., 18.));
        retention.setAutoresizingMask(top | wide);
        let clear = page.button(
            "清空全部历史",
            sel!(clearWorkbenchDictations:),
            "clear",
            rect(width - 144., height - 65., 128., 26.),
        );
        clear.setAutoresizingMask(top | NSAutoresizingMaskOptions::ViewMinXMargin);
        let search = NSSearchField::initWithFrame(
            NSSearchField::alloc(mtm),
            rect(16., height - 91., width - 398., 26.),
        );
        search.setAutoresizingMask(top | wide);
        search.setPlaceholderString(Some(ns_string!("搜索听写正文")));
        search.setAccessibilityLabel(Some(ns_string!("搜索听写正文")));
        search.setAccessibilityIdentifier(Some(ns_string!("voiceport.workbench.history.search")));
        search.setSendsWholeSearchString(false);
        search.setSendsSearchStringImmediately(true);
        let delivery = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            rect(width - 194., height - 92., 178., 28.),
            false,
        );
        delivery.setAutoresizingMask(top | NSAutoresizingMaskOptions::ViewMinXMargin);
        delivery.setAccessibilityLabel(Some(ns_string!("筛选投递状态")));
        delivery
            .setAccessibilityIdentifier(Some(ns_string!("voiceport.workbench.history.delivery")));
        for (_, label) in DELIVERY_FILTERS {
            delivery.addItemWithTitle(&NSString::from_str(label));
        }
        let application = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            rect(width - 374., height - 92., 172., 28.),
            false,
        );
        application.setAutoresizingMask(top | NSAutoresizingMaskOptions::ViewMinXMargin);
        application.setAccessibilityLabel(Some(ns_string!("筛选应用")));
        application.setAccessibilityIdentifier(Some(ns_string!(
            "voiceport.workbench.history.application"
        )));
        application.addItemWithTitle(&NSString::from_str(ALL_APPLICATIONS));
        unsafe {
            search.setTarget(Some(&*page));
            search.setAction(Some(sel!(filterWorkbenchDictations:)));
            delivery.setTarget(Some(&*page));
            delivery.setAction(Some(sel!(filterWorkbenchDictations:)));
            application.setTarget(Some(&*page));
            application.setAction(Some(sel!(filterWorkbenchDictations:)));
        }
        page.addSubview(&search);
        page.addSubview(&application);
        page.addSubview(&delivery);
        let list = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            rect(
                16.,
                LIST_BOTTOM_INSET,
                width - 32.,
                height - LIST_TOP_INSET - LIST_BOTTOM_INSET,
            ),
        );
        list.setDrawsBackground(false);
        list.setHasVerticalScroller(true);
        list.setAutohidesScrollers(true);
        list.setBorderType(NSBorderType::NoBorder);
        list.setAutoresizingMask(top | wide);
        let list_document: Retained<RowList> = unsafe {
            msg_send![
                RowList::alloc(mtm),
                initWithFrame: rect(
                    0.,
                    0.,
                    width - 32.,
                    height - LIST_TOP_INSET - LIST_BOTTOM_INSET,
                )
            ]
        };
        list.setDocumentView(Some(&list_document));
        page.addSubview(&list);
        let empty = owner.label(&page, "", rect(16., height - 130., width - 32., 24.), 13.);
        empty.setTextColor(Some(&NSColor::secondaryLabelColor()));
        empty.setAutoresizingMask(top | wide);
        let rows = std::array::from_fn(|index| {
            let row = page.button_in(
                &list_document,
                "",
                sel!(selectWorkbenchDictation:),
                &format!("row-{index}"),
                rect(0., index as f64 * ROW_PITCH, width - 32., ROW_HEIGHT),
            );
            row.setButtonType(NSButtonType::PushOnPushOff);
            row.setAlignment(NSTextAlignment::Left);
            row.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
            row.setHidden(true);
            row
        });
        let context = owner.caption(&page, "", rect(16., height - 284., width - 32., 34.));
        context.setAutoresizingMask(top | wide);
        context.setHidden(true);
        let detail_height = height - 334.;
        let detail = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            rect(16., 48., width - 32., detail_height),
        );
        detail.setAutoresizingMask(wide | NSAutoresizingMaskOptions::ViewHeightSizable);
        detail.setHasVerticalScroller(true);
        detail.setAutohidesScrollers(true);
        detail.setBorderType(NSBorderType::BezelBorder);
        let text = NSTextView::initWithFrame(
            NSTextView::alloc(mtm),
            rect(0., 0., detail.contentSize().width, detail_height),
        );
        text.setAutoresizingMask(wide);
        text.setEditable(false);
        text.setSelectable(true);
        text.setRichText(false);
        text.setVerticallyResizable(true);
        text.setHorizontallyResizable(false);
        if let Some(container) = unsafe { text.textContainer() } {
            container.setWidthTracksTextView(true);
        }
        text.setFont(Some(&NSFont::systemFontOfSize(13.)));
        text.setTextColor(Some(&NSColor::textColor()));
        text.setAccessibilityLabel(Some(ns_string!("这条听写的正文")));
        detail.setDocumentView(Some(&text));
        page.addSubview(&detail);
        detail.setHidden(true);
        let copy = page.button(
            "复制",
            sel!(copyWorkbenchDictation:),
            "copy",
            rect(16., 12., 84., 28.),
        );
        copy.setAccessibilityLabel(Some(ns_string!("复制这条听写")));
        copy.setHidden(true);
        let feedback = owner.caption(&page, "", rect(112., 17., width - 128., 18.));
        feedback.setAutoresizingMask(wide);
        let _ = page.ivars().controls.set(Controls {
            previous,
            next,
            position,
            retention,
            clear,
            search,
            delivery,
            application,
            empty,
            list,
            list_document,
            rows,
            context,
            detail,
            text,
            copy,
            feedback,
        });
        page.layout_rows();
        page.refresh_from_owner();
        page
    }

    pub(in crate::app) fn key_views(&self) -> Vec<&NSView> {
        let controls = self.controls();
        let mut views: Vec<&NSView> = vec![
            &controls.previous,
            &controls.next,
            &controls.clear,
            &controls.search,
            &controls.application,
            &controls.delivery,
        ];
        views.extend(controls.rows.iter().map(|row| &****row));
        views.extend([&*controls.text as &NSView, &controls.copy]);
        views
    }

    fn button(
        &self,
        title: &str,
        action: objc2::runtime::Sel,
        id: &str,
        frame: NSRect,
    ) -> Retained<NSButton> {
        self.button_in(self, title, action, id, frame)
    }

    fn button_in(
        &self,
        parent: &NSView,
        title: &str,
        action: objc2::runtime::Sel,
        id: &str,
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
        button.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
            "voiceport.workbench.history.{id}"
        ))));
        parent.addSubview(&button);
        button
    }

    fn layout_rows(&self) {
        let controls = self.controls();
        let bounds = self.bounds().size;
        let height = if controls.detail.isHidden() {
            bounds.height - LIST_TOP_INSET - LIST_BOTTOM_INSET
        } else {
            LIST_DETAIL_HEIGHT
        };
        let frame = rect(
            16.,
            bounds.height - LIST_TOP_INSET - height,
            bounds.width - 32.,
            height,
        );
        if controls.list.frame() != frame {
            controls.list.setFrame(frame);
        }
        let count = controls.rows.iter().filter(|row| !row.isHidden()).count();
        let width = controls.list.contentSize().width;
        let document = rect(0., 0., width, (count as f64 * ROW_PITCH).max(height));
        if controls.list_document.frame() != document {
            controls.list_document.setFrame(document);
        }
        for (index, row) in controls.rows.iter().enumerate() {
            let frame = rect(0., index as f64 * ROW_PITCH, width, ROW_HEIGHT);
            if row.frame() != frame {
                row.setFrame(frame);
            }
        }
        let max_y = (document.size.height - height).max(0.);
        let clip = controls.list.contentView();
        let origin = clip.bounds().origin;
        if origin.y > max_y {
            clip.scrollToPoint(NSPoint::new(origin.x, max_y));
            controls.list.reflectScrolledClipView(&clip);
        }
    }

    fn scroll_list_to_top(&self) {
        let controls = self.controls();
        let clip = controls.list.contentView();
        clip.scrollToPoint(NSPoint::ZERO);
        controls.list.reflectScrolledClipView(&clip);
    }

    fn controls(&self) -> &Controls {
        self.ivars().controls.get().expect("built history page")
    }

    fn action_owner(&self) -> Option<Retained<Delegate>> {
        let owner = self.ivars().owner.load()?;
        (!owner.ivars().quitting.get()
            && !self.isHiddenOrHasHiddenAncestor()
            && self.window().is_some())
        .then_some(owner)
    }

    fn clear_with(&self, sender: &NSButton, confirm: impl FnOnce(&NSAlert) -> NSModalResponse) {
        if !std::ptr::eq(&*self.controls().clear, sender)
            || !sender.isEnabled()
            || self.action_owner().is_none()
        {
            return;
        }
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(ns_string!("清空全部历史？"));
        alert.setInformativeText(ns_string!(
            "这会删除本机所有页的听写历史，包括当前筛选条件以外的记录。删除后无法恢复。"
        ));
        let cancel = alert.addButtonWithTitle(ns_string!("取消"));
        cancel.setKeyEquivalent(ns_string!("\u{1b}"));
        let clear = alert.addButtonWithTitle(ns_string!("清空全部历史"));
        clear.setKeyEquivalent(ns_string!(""));
        if confirm(&alert) != NSAlertSecondButtonReturn {
            return;
        }
        let Some(owner) = self.action_owner() else {
            return;
        };
        owner.with_controller(|c| {
            let feedback = match c.clear_recent_dictations() {
                Ok(removed) => format!("已删除 {removed} 条历史记录"),
                Err(_) => "清空失败，请重试".to_owned(),
            };
            self.controls()
                .retention
                .setStringValue(&NSString::from_str(&feedback));
            self.ivars()
                .clear_feedback
                .replace(Some((c.history_revision(), feedback)));
        });
        self.refresh_from_owner();
    }

    fn refresh_from_owner(&self) {
        let Some(owner) = self.ivars().owner.load() else {
            return;
        };
        if let Ok(slot) = owner.ivars().controller.try_borrow()
            && let Some(c) = slot.as_ref()
        {
            self.refresh(c);
        }
    }

    pub(in crate::app) fn refresh(&self, c: &Controller) {
        if self.isHiddenOrHasHiddenAncestor() {
            return;
        }
        let controls = self.controls();
        let quitting = self
            .ivars()
            .owner
            .load()
            .is_none_or(|owner| owner.ivars().quitting.get());
        if quitting {
            self.clear_display();
            return;
        }
        let has_history = c.has_recent_dictations();
        controls.search.setEnabled(has_history);
        if !has_history {
            self.reset_filters();
            if self.has_focus(&controls.application) || self.has_focus(&controls.delivery) {
                self.focus_search_or_window();
            }
        }
        let can_clear = c.can_clear_recent_dictations();
        if !can_clear && self.has_focus(&controls.clear) {
            self.focus_search_or_window();
        }
        controls.clear.setEnabled(can_clear);
        controls.delivery.setEnabled(has_history);
        let query = controls.search.stringValue().to_string();
        let delivery = DELIVERY_FILTERS
            .get(controls.delivery.indexOfSelectedItem() as usize)
            .and_then(|(filter, _)| *filter);
        let iv = self.ivars();
        if iv.applications_revision.get() != Some(c.history_revision()) {
            self.refresh_applications(&c.history_applications());
            iv.applications_revision.set(Some(c.history_revision()));
        }
        controls.application.setEnabled(has_history);
        let application = controls
            .application
            .titleOfSelectedItem()
            .map_or_else(|| ALL_APPLICATIONS.to_owned(), |title| title.to_string());
        let request = PageRequest {
            revision: c.history_revision(),
            page: iv.page.get(),
            query,
            delivery,
            application,
            warning: c.history_storage_warning(),
        };
        // AppKit also refreshes while idle. Avoid rescanning filtered metadata
        // on every tick, but still track busy/copy state and pending searches.
        if iv.rendered.borrow().as_ref() == Some(&request) {
            self.refresh_selection(c, &iv.entries.borrow());
            return;
        }
        let query = request.query.as_str();
        let filter = match request.application.as_str() {
            ALL_APPLICATIONS => ApplicationFilter::Any,
            UNKNOWN_APPLICATION => ApplicationFilter::Unknown,
            id => ApplicationFilter::Bundle(id),
        };
        let mut search = iv.search.borrow_mut();
        if query.trim().is_empty() {
            search.take();
        } else if search.as_ref().is_none_or(|s| !s.current(c, query)) {
            *search = Some(HistorySearch::new(c, query));
        }
        let mut notice = None;
        let ids = match search.as_mut().map(HistorySearch::poll) {
            None => None,
            Some(Some(Ok(ids))) => Some(ids),
            Some(None) => {
                notice = Some(ns_string!("正在搜索听写…"));
                None
            }
            Some(Some(Err(_))) => {
                notice = Some(ns_string!("无法读取历史，请重试"));
                None
            }
        };
        let fetch = |page| c.history_page(page * PAGE_SIZE, PAGE_SIZE, ids, delivery, filter);
        let (total, mut summaries) = if notice.is_some() {
            (0, Vec::new())
        } else {
            fetch(iv.page.get())
        };
        let pages = total.div_ceil(PAGE_SIZE);
        if iv.page.get() >= pages && notice.is_none() {
            iv.page.set(pages.saturating_sub(1));
            if pages > 0 {
                summaries = fetch(iv.page.get()).1;
            }
        }
        let page = iv.page.get();
        let completed = notice.is_none() || search.as_ref().is_some_and(HistorySearch::failed);
        iv.rendered.replace(completed.then_some(request));
        controls.previous.setEnabled(notice.is_none() && page > 0);
        controls.next.setEnabled(page + 1 < pages);
        let position = if notice.is_some() {
            String::new()
        } else if total == 0 {
            "共 0 条".to_owned()
        } else {
            format!("第 {} / {pages} 页  ·  共 {total} 条", page + 1)
        };
        if controls.position.stringValue().to_string() != position {
            controls
                .position
                .setStringValue(&NSString::from_str(&position));
        }
        let clear_feedback = iv.clear_feedback.borrow();
        let retention = clear_feedback
            .as_ref()
            .filter(|(revision, _)| *revision == c.history_revision())
            .map(|(_, feedback)| feedback.as_str())
            .or_else(|| c.history_storage_warning())
            .unwrap_or("符合条件的听写保存在本机，直到手动清空。");
        if controls.retention.stringValue().to_string() != retention {
            controls
                .retention
                .setStringValue(&NSString::from_str(retention));
        }
        let mut entries = self.ivars().entries.borrow_mut();
        if *entries != summaries {
            let focused_id = entries
                .iter()
                .zip(&controls.rows)
                .find_map(|(entry, row)| self.has_focus(row).then_some(&entry.id));
            for (index, row) in controls.rows.iter().enumerate() {
                let summary = summaries.get(index);
                if summary != entries.get(index) {
                    if let Some(summary) = summary {
                        let (date, status) = row_presentation(summary);
                        let status = match (summary.delivery_filter(), summary.delivery.state) {
                            (HistoryDelivery::Failed, _) => "明确失败",
                            (HistoryDelivery::NotSent, DeliveryState::Waiting) => "投递已停止",
                            (
                                HistoryDelivery::Uncertain,
                                DeliveryState::Submitted | DeliveryState::PartiallySent,
                            ) => status,
                            (HistoryDelivery::Uncertain, _) => "结果不明",
                            _ => status,
                        };
                        row.setTitle(&NSString::from_str(&format!("{date} · {status}")));
                    } else {
                        row.setTitle(ns_string!(""));
                    }
                }
                row.setHidden(summary.is_none());
            }
            if let Some(id) = focused_id {
                if let Some(index) = summaries.iter().position(|summary| &summary.id == id) {
                    self.focus(&controls.rows[index]);
                } else {
                    self.focus_search_or_window();
                }
            }
            *entries = summaries;
            self.layout_rows();
        }
        controls.empty.setHidden(!entries.is_empty());
        let empty_text = if let Some(notice) = notice {
            notice
        } else if has_history {
            ns_string!("没有符合筛选条件的听写")
        } else {
            ns_string!("暂无听写记录")
        };
        if *controls.empty.stringValue() != *empty_text {
            controls.empty.setStringValue(empty_text);
        }
        self.refresh_selection(c, &entries);
    }

    fn refresh_selection(&self, c: &Controller, entries: &[RecentDictationMetadata]) {
        let mut selection = self.ivars().selection.borrow_mut();
        let controls = self.controls();
        let index = selection
            .as_ref()
            .and_then(|id| entries.iter().position(|summary| &summary.id == id));
        for (position, row) in controls.rows.iter().enumerate().take(entries.len()) {
            let selected = index == Some(position);
            let state = if selected {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            };
            if row.state() != state {
                row.setState(state);
            }
            if row.isAccessibilityExpanded() != selected {
                row.setAccessibilityExpanded(selected);
            }
        }
        let Some(index) = index else {
            if self.has_focus(&controls.text) || self.has_focus(&controls.copy) {
                self.focus_search_or_window();
            }
            selection.take();
            self.hide_detail();
            return;
        };
        // A receipt-only update leaves the visible text, selection and copy feedback intact.
        if controls.detail.isHidden() {
            let entry = &entries[index];
            let application = entry.application_bundle_id.as_deref().map_or_else(
                || UNKNOWN_APPLICATION.to_owned(),
                |id| format!("应用：{id}"),
            );
            let source = entry.source.as_deref().unwrap_or("来源未知");
            let context = NSString::from_str(&format!("{application}\n实际来源：{source}"));
            controls.context.setStringValue(&context);
            controls.context.setToolTip(Some(&context));
            controls.context.setHidden(false);
            let text = c.read_recent_dictation(&entry.id);
            controls
                .text
                .setString(&NSString::from_str(text.as_deref().unwrap_or(
                    if entry.text_available {
                        "无法读取正文，请重新选择后重试。"
                    } else {
                        "旧版未保留这条听写的正文。"
                    },
                )));
            controls.detail.setHidden(false);
            controls.copy.setHidden(text.is_none());
            self.layout_rows();
        }
        let can_copy = !controls.copy.isHidden() && !c.busy() && !self.ivars().copy_attempted.get();
        if !can_copy && self.has_focus(&controls.copy) {
            self.focus(&controls.text);
        }
        controls.copy.setEnabled(can_copy);
    }

    fn refresh_applications(&self, applications: &[Option<&str>]) {
        let popup = &self.controls().application;
        let mut titles = vec![ALL_APPLICATIONS];
        titles.extend(
            applications
                .iter()
                .map(|title| title.unwrap_or(UNKNOWN_APPLICATION)),
        );
        let selected = popup.titleOfSelectedItem().map(|title| title.to_string());
        let current = popup.itemTitles();
        let filter = selected
            .filter(|title| titles.contains(&title.as_str()))
            .unwrap_or_else(|| ALL_APPLICATIONS.to_owned());
        if current.len() != titles.len()
            || !current
                .iter()
                .zip(&titles)
                .all(|(item, title)| item.to_string() == *title)
        {
            popup.removeAllItems();
            for title in &titles {
                popup.addItemWithTitle(&NSString::from_str(title));
            }
            popup.selectItemWithTitle(&NSString::from_str(&filter));
        }
    }

    fn reset_filters(&self) {
        self.ivars().page.set(0);
        self.ivars().search.borrow_mut().take();
        self.ivars().rendered.borrow_mut().take();
        self.ivars().applications_revision.set(None);
        let controls = self.controls();
        if controls.search.currentEditor().is_some() {
            controls.search.abortEditing();
            if let Some(window) = self.window() {
                window.makeFirstResponder(None);
            }
        }
        if !controls.search.stringValue().is_empty() {
            controls.search.setStringValue(ns_string!(""));
        }
        if controls.delivery.indexOfSelectedItem() != 0 {
            controls.delivery.selectItemAtIndex(0);
        }
        self.refresh_applications(&[]);
        self.scroll_list_to_top();
    }

    pub(in crate::app) fn clear_display(&self) {
        self.reset_filters();
        let controls = self.controls();
        self.ivars().clear_feedback.borrow_mut().take();
        self.ivars().entries.borrow_mut().clear();
        for row in &controls.rows {
            row.setTitle(ns_string!(""));
            row.setHidden(true);
        }
        controls.clear.setEnabled(false);
        controls.previous.setEnabled(false);
        controls.next.setEnabled(false);
        controls.position.setStringValue(ns_string!(""));
        self.ivars().selection.borrow_mut().take();
        self.hide_detail();
        self.layout_rows();
    }

    fn hide_detail(&self) {
        let controls = self.controls();
        if controls.detail.isHidden() {
            return;
        }
        controls.text.setString(ns_string!(""));
        controls.context.setStringValue(ns_string!(""));
        controls.context.setToolTip(None);
        controls.context.setHidden(true);
        controls.detail.setHidden(true);
        controls.copy.setHidden(true);
        controls.feedback.setStringValue(ns_string!(""));
        self.layout_rows();
    }

    fn select_row(&self, c: &Controller, sender: &NSButton) {
        let controls = self.controls();
        let entries = self.ivars().entries.borrow();
        let id = controls
            .rows
            .iter()
            .zip(entries.iter())
            .find_map(|(row, summary)| {
                (std::ptr::eq(&**row, sender) && !row.isHidden()).then_some(&summary.id)
            });
        let Some(id) = id.filter(|id| c.recent_dictation_metadata(id).is_some()) else {
            return;
        };
        let index = entries.iter().position(|summary| &summary.id == id);
        let reselect = self.ivars().selection.borrow().as_ref() == Some(id);
        self.hide_detail();
        self.ivars().copy_attempted.set(false);
        *self.ivars().selection.borrow_mut() = (!reselect).then(|| id.clone());
        self.refresh_selection(c, &entries);
        if let Some(index) = index {
            let row = &controls.rows[index];
            row.scrollRectToVisible(row.bounds());
        }
    }

    fn copy_with(
        &self,
        c: &Controller,
        sender: &NSButton,
        copy: impl FnOnce(&str) -> bool,
    ) -> Option<(Option<u64>, String)> {
        let controls = self.controls();
        if c.busy()
            || !std::ptr::eq(&*controls.copy, sender)
            || sender.isHidden()
            || !sender.isEnabled()
        {
            return None;
        }
        let selection = self.ivars().selection.borrow();
        let (generation, text) = c.recent_dictation_for_copy(selection.as_deref()?)?;
        if self.ivars().copy_attempted.replace(true) {
            return None;
        }
        let copied = copy(&text);
        controls.copy.setEnabled(false);
        controls.feedback.setStringValue(if copied {
            ns_string!("已复制")
        } else {
            ns_string!("未复制，请重新选择后重试")
        });
        if self.has_focus(&controls.copy) {
            self.focus(&controls.text);
        }
        copied.then_some((generation, text))
    }

    fn has_focus(&self, view: &NSView) -> bool {
        self.window()
            .and_then(|window| window.firstResponder())
            .as_deref()
            == Some(&**view)
    }

    fn focus_search_or_window(&self) {
        if let Some(window) = self.window() {
            let search = &self.controls().search;
            window.makeFirstResponder(search.isEnabled().then_some(&***search));
        }
    }

    fn focus(&self, view: &NSView) {
        if let Some(window) = self.window() {
            window.makeFirstResponder(Some(view));
            view.scrollRectToVisible(view.bounds());
        }
    }
}
