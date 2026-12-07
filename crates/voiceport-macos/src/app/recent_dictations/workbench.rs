//! Native workbench page for the controller's process-local recent dictations.
use super::*;
use crate::controller::recent_dictations::MAX_ENTRIES;
use objc2::{Message, rc::Weak};
use voiceport_control::HistoryDelivery;

const ALL_APPLICATIONS: &str = "所有应用";
const UNKNOWN_APPLICATION: &str = "应用未知";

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
pub(in crate::app) use fixture::run as run_fixture;

struct Controls {
    keep: Retained<NSButton>,
    clear: Retained<NSButton>,
    search: Retained<NSSearchField>,
    delivery: Retained<NSPopUpButton>,
    application: Retained<NSPopUpButton>,
    empty: Retained<NSTextField>,
    rows: [Retained<NSButton>; MAX_ENTRIES],
    context: Retained<NSTextField>,
    detail: Retained<NSScrollView>,
    text: Retained<NSTextView>,
    copy: Retained<NSButton>,
    feedback: Retained<NSTextField>,
}

pub(in crate::app) struct Ivars {
    owner: Weak<Delegate>,
    controls: OnceCell<Controls>,
    entries: RefCell<Vec<RecentDictationMetadata>>,
    selection: RefCell<Option<String>>,
    copy_attempted: Cell<bool>,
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

        #[unsafe(method(keepWorkbenchDictations:))]
        fn keep(&self, sender: &NSButton) {
            let Some(owner) = self.action_owner() else { return; };
            if std::ptr::eq(&*self.controls().keep, sender) && sender.isEnabled() {
                owner.set_recent_dictations_enabled(sender.state() == NSControlStateValueOn);
                self.refresh_from_owner();
            }
        }

        #[unsafe(method(clearWorkbenchDictations:))]
        fn clear(&self, sender: &NSButton) {
            let Some(owner) = self.action_owner() else { return; };
            if std::ptr::eq(&*self.controls().clear, sender) && sender.isEnabled() {
                owner.with_controller(|c| { c.clear_recent_dictations(); });
                self.refresh_from_owner();
            }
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
                self.refresh(c);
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
                if let Some((generation, text)) = self.copy_with(c, sender, |text| {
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
        });
        let page: Retained<Self> = unsafe { msg_send![super(page), initWithFrame: frame] };
        let width = frame.size.width;
        let height = frame.size.height;
        let top = NSAutoresizingMaskOptions::ViewMinYMargin;
        let wide = NSAutoresizingMaskOptions::ViewWidthSizable;
        page.setAutoresizingMask(wide | NSAutoresizingMaskOptions::ViewHeightSizable);
        page.setAccessibilityIdentifier(Some(ns_string!("voiceport.workbench.history")));
        let title = owner.label(
            &page,
            "最近听写",
            rect(16., height - 38., width - 32., 24.),
            17.,
        );
        title.setFont(Some(&NSFont::systemFontOfSize_weight(17., unsafe {
            NSFontWeightSemibold
        })));
        title.setAutoresizingMask(top | wide);
        owner
            .caption(
                &page,
                "本次运行最多在内存保留五条听写，退出时清空。",
                rect(16., height - 58., width - 32., 18.),
            )
            .setAutoresizingMask(top | wide);
        let keep = unsafe {
            NSButton::checkboxWithTitle_target_action(
                ns_string!("保留最近听写"),
                Some(&*page),
                Some(sel!(keepWorkbenchDictations:)),
                mtm,
            )
        };
        keep.setFrame(rect(16., height - 91., 152., 24.));
        keep.setAutoresizingMask(top);
        keep.setAccessibilityIdentifier(Some(ns_string!("voiceport.workbench.history.keep")));
        page.addSubview(&keep);
        let clear = page.button(
            "清空",
            sel!(clearWorkbenchDictations:),
            "clear",
            rect(width - 100., height - 93., 84., 28.),
        );
        clear.setAutoresizingMask(top | NSAutoresizingMaskOptions::ViewMinXMargin);
        clear.setAccessibilityLabel(Some(ns_string!("清空最近听写")));
        let search = NSSearchField::initWithFrame(
            NSSearchField::alloc(mtm),
            rect(16., height - 123., width - 398., 26.),
        );
        search.setAutoresizingMask(top | wide);
        search.setPlaceholderString(Some(ns_string!("搜索听写正文")));
        search.setAccessibilityLabel(Some(ns_string!("搜索听写正文")));
        search.setAccessibilityIdentifier(Some(ns_string!("voiceport.workbench.history.search")));
        search.setSendsWholeSearchString(false);
        search.setSendsSearchStringImmediately(true);
        let delivery = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            rect(width - 194., height - 124., 178., 28.),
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
            rect(width - 374., height - 124., 172., 28.),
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
        let empty = owner.label(&page, "", rect(16., height - 162., width - 32., 24.), 13.);
        empty.setTextColor(Some(&NSColor::secondaryLabelColor()));
        empty.setAutoresizingMask(top | wide);
        let rows = std::array::from_fn(|index| {
            let row = page.button(
                "",
                sel!(selectWorkbenchDictation:),
                &format!("row-{index}"),
                rect(16., height - 162. - 29. * index as f64, width - 32., 28.),
            );
            row.setAutoresizingMask(top | wide);
            row.setButtonType(NSButtonType::PushOnPushOff);
            row.setAlignment(NSTextAlignment::Left);
            row.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
            row.setHidden(true);
            row
        });
        let context = owner.caption(&page, "", rect(16., height - 316., width - 32., 34.));
        context.setAutoresizingMask(top | wide);
        context.setHidden(true);
        let detail_height = height - 366.;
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
            keep,
            clear,
            search,
            delivery,
            application,
            empty,
            rows,
            context,
            detail,
            text,
            copy,
            feedback,
        });
        page.refresh_from_owner();
        page
    }

    pub(in crate::app) fn key_views(&self) -> Vec<&NSView> {
        let controls = self.controls();
        let mut views: Vec<&NSView> = vec![
            &controls.keep,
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
        self.addSubview(&button);
        button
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
        let enabled = c.recent_dictations_enabled();
        let quitting = self
            .ivars()
            .owner
            .load()
            .is_none_or(|owner| owner.ivars().quitting.get());
        controls.keep.setEnabled(!quitting);
        controls.keep.setState(if enabled && !quitting {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        if quitting {
            self.clear_display();
            return;
        }
        let has_history = c.has_recent_dictations();
        if !has_history {
            self.reset_filters();
            if self.has_focus(&controls.application) || self.has_focus(&controls.delivery) {
                self.focus(&controls.keep);
            }
        }
        controls.search.setEnabled(has_history);
        controls.delivery.setEnabled(has_history);
        let query = controls.search.stringValue().to_string();
        let delivery = DELIVERY_FILTERS
            .get(controls.delivery.indexOfSelectedItem() as usize)
            .and_then(|(filter, _)| *filter);
        let history = c.list_recent_dictations(MAX_ENTRIES);
        let application = self.refresh_applications(&history);
        controls.application.setEnabled(has_history);
        let mut summaries = c.search_recent_dictations(MAX_ENTRIES, &query, delivery);
        summaries.retain(|entry| {
            application == ALL_APPLICATIONS
                || application
                    == entry
                        .application_bundle_id
                        .as_deref()
                        .unwrap_or(UNKNOWN_APPLICATION)
        });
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
                let next = summaries
                    .iter()
                    .position(|summary| &summary.id == id)
                    .map_or(&controls.keep, |index| &controls.rows[index]);
                self.focus(next);
            }
            *entries = summaries;
        }
        let can_clear = c.can_clear_recent_dictations();
        if !can_clear && self.has_focus(&controls.clear) {
            self.focus(&controls.keep);
        }
        controls.clear.setEnabled(can_clear);
        controls.empty.setHidden(!entries.is_empty());
        let empty_text = if has_history {
            ns_string!("没有符合筛选条件的听写")
        } else if enabled {
            ns_string!("本次运行暂无听写记录")
        } else {
            ns_string!("最近听写已关闭")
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
                self.focus(&controls.keep);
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
            controls.text.setString(&NSString::from_str(
                text.unwrap_or("这条听写的文字超过保留上限，仅保留条目信息。"),
            ));
            controls.detail.setHidden(false);
            controls.copy.setHidden(text.is_none());
        }
        let can_copy = !controls.copy.isHidden() && !c.busy() && !self.ivars().copy_attempted.get();
        if !can_copy && self.has_focus(&controls.copy) {
            self.focus(&controls.text);
        }
        controls.copy.setEnabled(can_copy);
    }

    fn refresh_applications(&self, history: &[RecentDictationMetadata]) -> String {
        let popup = &self.controls().application;
        let mut titles = vec![ALL_APPLICATIONS];
        for entry in history {
            let title = entry
                .application_bundle_id
                .as_deref()
                .unwrap_or(UNKNOWN_APPLICATION);
            if !titles.contains(&title) {
                titles.push(title);
            }
        }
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
        filter
    }

    fn reset_filters(&self) {
        let controls = self.controls();
        if controls.search.currentEditor().is_some() {
            controls.search.abortEditing();
            self.focus(&controls.keep);
        }
        if !controls.search.stringValue().is_empty() {
            controls.search.setStringValue(ns_string!(""));
        }
        if controls.delivery.indexOfSelectedItem() != 0 {
            controls.delivery.selectItemAtIndex(0);
        }
        self.refresh_applications(&[]);
    }

    pub(in crate::app) fn clear_display(&self) {
        self.reset_filters();
        let controls = self.controls();
        self.ivars().entries.borrow_mut().clear();
        for row in &controls.rows {
            row.setTitle(ns_string!(""));
            row.setHidden(true);
        }
        controls.clear.setEnabled(false);
        self.ivars().selection.borrow_mut().take();
        self.hide_detail();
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
        let reselect = self.ivars().selection.borrow().as_ref() == Some(id);
        self.hide_detail();
        self.ivars().copy_attempted.set(false);
        *self.ivars().selection.borrow_mut() = (!reselect).then(|| id.clone());
        self.refresh_selection(c, &entries);
    }

    fn copy_with(
        &self,
        c: &Controller,
        sender: &NSButton,
        copy: impl FnOnce(&str) -> bool,
    ) -> Option<(u64, String)> {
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
        let copied = copy(text);
        controls.copy.setEnabled(false);
        controls.feedback.setStringValue(if copied {
            ns_string!("已复制")
        } else {
            ns_string!("未复制，请重新选择后重试")
        });
        if self.has_focus(&controls.copy) {
            self.focus(&controls.text);
        }
        copied.then(|| (generation, text.to_owned()))
    }

    fn has_focus(&self, view: &NSView) -> bool {
        self.window()
            .and_then(|window| window.firstResponder())
            .as_deref()
            == Some(&**view)
    }

    fn focus(&self, view: &NSView) {
        if let Some(window) = self.window() {
            window.makeFirstResponder(Some(view));
        }
    }
}
