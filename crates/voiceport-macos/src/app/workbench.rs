//! Native workbench navigation and page hosting. Controllers belong to the mounted pages.
use super::{material, rect, symbol_image};
use objc2::{
    DefinedClass, MainThreadOnly, Message, define_class, msg_send, rc::Retained,
    runtime::ProtocolObject,
};
use objc2_app_kit::*;
use objc2_foundation::{
    MainThreadMarker, NSIndexSet, NSLocale, NSNotification, NSObject, NSObjectProtocol, NSRect,
    NSSize, NSString, ns_string,
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::BTreeMap,
};

const SIDEBAR_WIDTH: f64 = 196.;
const WIDTH: f64 = 816.;
const HEIGHT: f64 = 520.;
const PAGE_WIDTH: f64 = 572.;
const PAGE_HEIGHT: f64 = 408.;
const MIN_WIDTH: f64 = SIDEBAR_WIDTH + PAGE_WIDTH + 20.;
const MIN_HEIGHT: f64 = PAGE_HEIGHT + 32.;
const ROW_HEIGHT: f64 = 30.;

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Page {
    #[default]
    Result,
    History,
    Overview,
    Files,
    Sources,
    Device,
    Updates,
    Diagnostics,
    Settings,
}

#[derive(Clone, Copy)]
pub(super) enum Language {
    Chinese,
    English,
}

impl Language {
    pub(super) fn preferred() -> Self {
        if NSLocale::preferredLanguages()
            .firstObject()
            .is_some_and(|language| language.to_string().starts_with("zh"))
        {
            Self::Chinese
        } else {
            Self::English
        }
    }

    pub(super) fn text(self, chinese: &'static str, english: &'static str) -> &'static str {
        match self {
            Self::Chinese => chinese,
            Self::English => english,
        }
    }
}

impl Page {
    pub(super) fn title(self, language: Language) -> &'static str {
        match self {
            Self::Result => language.text("听写结果", "Dictation Result"),
            Self::History => language.text("最近听写", "Recent Dictations"),
            Self::Overview => language.text("听写回顾", "Dictation Review"),
            Self::Files => language.text("转写文件", "Transcribe Files"),
            Self::Sources => language.text("转写来源", "Transcription Sources"),
            Self::Device => language.text("输入设备", "Input Device"),
            Self::Updates => language.text("软件更新", "Software Update"),
            Self::Diagnostics => language.text("诊断记录", "Diagnostics"),
            Self::Settings => language.text("偏好设置", "Preferences"),
        }
    }

    fn identifier(self) -> &'static str {
        match self {
            Self::Result => "result",
            Self::History => "history",
            Self::Overview => "overview",
            Self::Files => "files",
            Self::Sources => "sources",
            Self::Device => "device",
            Self::Updates => "updates",
            Self::Diagnostics => "diagnostics",
            Self::Settings => "settings",
        }
    }

    fn symbol(self) -> &'static str {
        match self {
            Self::Result => "waveform",
            Self::History => "clock.arrow.circlepath",
            Self::Overview => "chart.bar",
            Self::Files => "doc.text",
            Self::Sources => "square.stack",
            Self::Device => "mic",
            Self::Updates => "arrow.triangle.2.circlepath",
            Self::Diagnostics => "stethoscope",
            Self::Settings => "gearshape",
        }
    }
}

#[derive(Clone, Copy)]
enum Row {
    Group(&'static str, &'static str),
    Page(Page),
}

impl Row {
    fn page(self) -> Option<Page> {
        match self {
            Self::Page(page) => Some(page),
            Self::Group(..) => None,
        }
    }
}

const ROWS: [Row; 12] = [
    Row::Group("工作", "Work"),
    Row::Page(Page::Result),
    Row::Page(Page::History),
    Row::Page(Page::Overview),
    Row::Page(Page::Files),
    Row::Group("配置", "Configuration"),
    Row::Page(Page::Sources),
    Row::Page(Page::Device),
    Row::Page(Page::Settings),
    Row::Group("系统", "System"),
    Row::Page(Page::Updates),
    Row::Page(Page::Diagnostics),
];

fn row_at(index: isize) -> Option<Row> {
    ROWS.get(usize::try_from(index).ok()?).copied()
}

define_class!(
    #[unsafe(super = NSTableRowView)]
    #[thread_kind = MainThreadOnly]
    struct SidebarRow;

    impl SidebarRow {
        #[unsafe(method(interiorBackgroundStyle))]
        fn interior_background_style(&self) -> NSBackgroundStyle {
            NSBackgroundStyle::Normal
        }

        #[unsafe(method(drawSelectionInRect:))]
        fn draw_selection(&self, _dirty_rect: NSRect) {
            let bounds = self.bounds();
            let shape = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                rect(9., 1.5, SIDEBAR_WIDTH - 18., bounds.size.height - 3.),
                7.,
                7.,
            );
            let fill = if self.isEmphasized() {
                NSColor::controlAccentColor().colorWithAlphaComponent(0.18)
            } else {
                NSColor::unemphasizedSelectedContentBackgroundColor()
            };
            fill.setFill();
            shape.fill();
            NSColor::separatorColor().setStroke();
            shape.setLineWidth(0.5);
            shape.stroke();
        }
    }
);

define_class!(
    #[unsafe(super = NSWindow)]
    #[thread_kind = MainThreadOnly]
    struct WorkbenchWindow;

    impl WorkbenchWindow {
        #[unsafe(method(makeFirstResponder:))]
        fn make_first_responder(&self, responder: Option<&NSResponder>) -> bool {
            let accepted: bool = unsafe { msg_send![super(self), makeFirstResponder: responder] };
            // AppKit can tab into a control that is outside the settings clip.
            if accepted
                && let Some(view) = self.firstResponder().and_then(|r| r.downcast::<NSView>().ok())
            {
                super::preferences::reveal_focused_control(&view);
            }
            accepted
        }
    }
);

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    struct PageHost;

    impl PageHost {
        #[unsafe(method(resizeSubviewsWithOldSize:))]
        fn resize_subviews(&self, old_size: NSSize) {
            // Preserve a visible focus target, not one the user already scrolled away from.
            let focused = self
                .window()
                .and_then(|window| window.firstResponder())
                .and_then(|responder| responder.downcast::<NSView>().ok())
                .filter(|view| view.isDescendantOf(self) && !view.isHiddenOrHasHiddenAncestor())
                .filter(|view| {
                    let Some(scroll) = view.enclosingScrollView() else {
                        return false;
                    };
                    let Some(document) = scroll.documentView() else {
                        return false;
                    };
                    objc2_foundation::NSContainsRect(
                        scroll.documentVisibleRect(),
                        view.convertRect_toView(view.bounds(), Some(&document)),
                    )
                });
            let _: () = unsafe { msg_send![super(self), resizeSubviewsWithOldSize: old_size] };
            if let Some(view) = focused
                && let Some(window) = self.window()
                && window
                    .firstResponder()
                    .is_some_and(|current| std::ptr::eq(&*current, &**view))
            {
                super::preferences::reveal_focused_control(&view);
            }
        }
    }
);

struct MountedPage {
    view: Retained<NSView>,
    key_views: Vec<Retained<NSView>>,
}

pub(super) struct Ivars {
    language: Language,
    sidebar: OnceCell<Retained<NSTableView>>,
    host: OnceCell<Retained<NSView>>,
    pages: RefCell<BTreeMap<Page, MountedPage>>,
    selected: Cell<Option<Page>>,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    pub(super) struct Workbench;

    unsafe impl NSObjectProtocol for Workbench {}
    unsafe impl NSControlTextEditingDelegate for Workbench {}

    unsafe impl NSTableViewDataSource for Workbench {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _sidebar: &NSTableView) -> isize {
            ROWS.len() as isize
        }
    }

    unsafe impl NSTableViewDelegate for Workbench {
        #[unsafe(method(tableView:isGroupRow:))]
        fn is_group_row(&self, _sidebar: &NSTableView, index: isize) -> bool {
            matches!(row_at(index), Some(Row::Group(..)))
        }

        #[unsafe(method(tableView:shouldSelectRow:))]
        fn should_select_row(&self, _sidebar: &NSTableView, index: isize) -> bool {
            row_at(index)
                .and_then(Row::page)
                .is_some_and(|page| self.ivars().pages.borrow().contains_key(&page))
        }

        #[unsafe(method_id(tableView:rowViewForRow:))]
        fn row_for_index(
            &self,
            _sidebar: &NSTableView,
            _index: isize,
        ) -> Option<Retained<NSTableRowView>> {
            let row: Retained<SidebarRow> =
                unsafe { msg_send![SidebarRow::alloc(self.mtm()), initWithFrame: NSRect::ZERO] };
            Some(row.into_super())
        }

        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn view_for_row(
            &self,
            _sidebar: &NSTableView,
            _column: Option<&NSTableColumn>,
            index: isize,
        ) -> Option<Retained<NSView>> {
            row_at(index).map(|row| self.row_view(row))
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn selection_changed(&self, _notification: &NSNotification) {
            if let Some(page) = row_at(self.sidebar().selectedRow()).and_then(Row::page) {
                self.show_selected(page);
            }
        }
    }
);

impl Workbench {
    /// Creates the existing full-window surface in an unordered, inactive state.
    pub(super) fn build(
        mtm: MainThreadMarker,
        language: Language,
    ) -> (Retained<NSWindow>, Retained<Self>) {
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable;
        let window: Retained<WorkbenchWindow> = unsafe {
            msg_send![WorkbenchWindow::alloc(mtm), initWithContentRect: rect(0., 0., WIDTH, HEIGHT), styleMask: style, backing: NSBackingStoreType::Buffered, defer: true]
        };
        let window = window.into_super();
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str(&format!(
            "{} {}",
            voiceport_core::test_build::application_name(),
            language.text("工作台", "Workbench"),
        )));
        window.setBackgroundColor(Some(&material::workbench_base()));
        window.setContentMinSize(NSSize::new(MIN_WIDTH, MIN_HEIGHT));
        window.setAutorecalculatesKeyViewLoop(false);
        let root = window.contentView().expect("native workbench content view");

        let frame = rect(SIDEBAR_WIDTH + 1., 0., WIDTH - SIDEBAR_WIDTH - 1., HEIGHT);
        let host: Retained<PageHost> =
            unsafe { msg_send![PageHost::alloc(mtm), initWithFrame: frame] };
        let host = host.into_super();
        host.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        root.addSubview(&host);

        let sidebar = NSTableView::initWithFrame(
            NSTableView::alloc(mtm),
            rect(0., 0., SIDEBAR_WIDTH, HEIGHT - 8.),
        );
        sidebar.setStyle(NSTableViewStyle::Plain);
        sidebar.setRowSizeStyle(NSTableViewRowSizeStyle::Custom);
        sidebar.setRowHeight(ROW_HEIGHT);
        sidebar.setHeaderView(None);
        sidebar.setBackgroundColor(&NSColor::clearColor());
        sidebar.setFloatsGroupRows(false);
        sidebar.setAllowsMultipleSelection(false);
        sidebar.setAllowsEmptySelection(false);
        sidebar.setAccessibilityIdentifier(Some(ns_string!("voiceport.workbench.navigation")));
        sidebar.setAccessibilityLabel(Some(&NSString::from_str(
            language.text("工作台导航", "Workbench Navigation"),
        )));
        let column =
            NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("page"));
        column.setWidth(SIDEBAR_WIDTH);
        sidebar.addTableColumn(&column);
        let scroll = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            rect(0., 0., SIDEBAR_WIDTH, HEIGHT - 8.),
        );
        let sidebar_background = material::backdrop(
            mtm,
            rect(0., 0., SIDEBAR_WIDTH, HEIGHT),
            NSVisualEffectMaterial::Sidebar,
        );
        sidebar_background.setAutoresizingMask(NSAutoresizingMaskOptions::ViewHeightSizable);
        root.addSubview(&sidebar_background);
        scroll.setDrawsBackground(false);
        scroll.setDocumentView(Some(&sidebar));
        scroll.setAutoresizingMask(NSAutoresizingMaskOptions::ViewHeightSizable);
        root.addSubview(&scroll);
        let separator =
            NSBox::initWithFrame(NSBox::alloc(mtm), rect(SIDEBAR_WIDTH, 0., 1., HEIGHT));
        separator.setBoxType(NSBoxType::Separator);
        separator.setAutoresizingMask(NSAutoresizingMaskOptions::ViewHeightSizable);
        root.addSubview(&separator);

        let workbench = Self::alloc(mtm).set_ivars(Ivars {
            language,
            sidebar: OnceCell::from(sidebar),
            host: OnceCell::from(host),
            pages: RefCell::default(),
            selected: Cell::default(),
        });
        let workbench: Retained<Self> = unsafe { msg_send![super(workbench), init] };
        let sidebar = workbench.sidebar();
        unsafe {
            sidebar.setDataSource(Some(ProtocolObject::from_ref(&*workbench)));
            sidebar.setDelegate(Some(ProtocolObject::from_ref(&*workbench)));
        }
        window.setInitialFirstResponder(Some(sidebar));
        (window, workbench)
    }

    pub(super) fn page_bounds(&self) -> NSRect {
        rect(0., 0., PAGE_WIDTH, PAGE_HEIGHT)
    }

    pub(super) fn settings_bounds(&self) -> NSRect {
        let size = self.host().bounds().size;
        rect(20., 12., size.width - 40., size.height - 24.)
    }

    /// Mount one native view in page coordinates. Supply focusable descendants
    /// in Tab order, including text document views rather than scroll wrappers.
    /// AppKit skips controls that are hidden or disabled. Register each page once.
    pub(super) fn mount(&self, page: Page, view: &NSView, key_views: &[&NSView]) {
        let pages = &self.ivars().pages;
        assert!(
            !pages.borrow().contains_key(&page),
            "duplicate workbench page: {page:?}"
        );
        assert!(
            unsafe { view.superview() }.is_none(),
            "page already has a parent"
        );
        assert!(
            key_views
                .iter()
                .all(|key| !std::ptr::eq(*key, view) && key.isDescendantOf(view)),
            "key views must belong to the page"
        );
        if matches!(page, Page::Settings | Page::History) {
            view.setFrame(self.settings_bounds());
            view.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
        } else {
            let host = self.host().bounds().size;
            view.setFrame(rect(
                (host.width - PAGE_WIDTH) / 2.,
                (host.height - PAGE_HEIGHT) / 2.,
                PAGE_WIDTH,
                PAGE_HEIGHT,
            ));
            view.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewMinXMargin
                    | NSAutoresizingMaskOptions::ViewMaxXMargin
                    | NSAutoresizingMaskOptions::ViewMinYMargin
                    | NSAutoresizingMaskOptions::ViewMaxYMargin,
            );
        }
        view.setHidden(true);
        view.setAccessibilityElement(true);
        view.setAccessibilityRole(Some(unsafe { NSAccessibilityGroupRole }));
        view.setAccessibilityLabel(Some(&NSString::from_str(page.title(self.ivars().language))));
        view.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
            "voiceport.workbench.page.{}",
            page.identifier()
        ))));
        self.host().addSubview(view);
        pages.borrow_mut().insert(
            page,
            MountedPage {
                view: view.retain(),
                key_views: key_views.iter().map(|key| key.retain()).collect(),
            },
        );
    }

    #[cfg(debug_assertions)]
    pub(super) fn selected_page(&self) -> Option<Page> {
        self.ivars().selected.get()
    }

    /// Select a mounted page without ordering the window or activating the app.
    pub(super) fn select(&self, page: Page) {
        if !self.ivars().pages.borrow().contains_key(&page) {
            return;
        }
        let index = ROWS
            .iter()
            .position(|row| row.page() == Some(page))
            .expect("workbench page row");
        let sidebar = self.sidebar();
        if sidebar.selectedRow() != index as isize {
            sidebar.selectRowIndexes_byExtendingSelection(
                &NSIndexSet::indexSetWithIndex(index),
                false,
            );
        }
        self.show_selected(page);
    }

    fn show_selected(&self, page: Page) {
        let iv = self.ivars();
        let pages = iv.pages.borrow();
        let Some(next) = pages.get(&page) else { return };
        let previous = iv.selected.replace(Some(page));
        if previous == Some(page) {
            return;
        }
        let sidebar = self.sidebar();
        if let Some(window) = sidebar.window() {
            window.makeFirstResponder(Some(sidebar));
        }
        if let Some(previous) = previous.and_then(|page| pages.get(&page)) {
            previous.view.setHidden(true);
        }
        next.view.setHidden(false);
        let sidebar: &NSView = sidebar;
        let keys = next.key_views.iter().map(|view| &**view);
        for (from, to) in std::iter::once(sidebar)
            .chain(keys.clone())
            .zip(keys.chain(std::iter::once(sidebar)))
        {
            unsafe { from.setNextKeyView(Some(to)) };
        }
    }

    fn row_view(&self, row: Row) -> Retained<NSView> {
        let mtm = self.mtm();
        let language = self.ivars().language;
        let cell = NSTableCellView::initWithFrame(
            NSTableCellView::alloc(mtm),
            rect(0., 0., SIDEBAR_WIDTH, ROW_HEIGHT),
        );
        let (title, x) = match row {
            Row::Group(chinese, english) => (language.text(chinese, english), 16.),
            Row::Page(page) => {
                let icon =
                    NSImageView::initWithFrame(NSImageView::alloc(mtm), rect(18., 7., 16., 16.));
                icon.setImage(symbol_image(page.symbol(), 16.).as_deref());
                icon.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
                icon.setAccessibilityElement(false);
                cell.addSubview(&icon);
                unsafe { cell.setImageView(Some(&icon)) };
                cell.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
                    "voiceport.workbench.nav.{}",
                    page.identifier()
                ))));
                (page.title(language), 44.)
            }
        };
        let label = NSTextField::labelWithString(&NSString::from_str(title), mtm);
        label.setFrame(rect(x, 6., SIDEBAR_WIDTH - x - 12., 20.));
        if matches!(row, Row::Group(..)) {
            label.setFont(Some(&NSFont::boldSystemFontOfSize(12.)));
            label.setTextColor(Some(&NSColor::secondaryLabelColor()));
        }
        cell.addSubview(&label);
        unsafe { cell.setTextField(Some(&label)) };
        cell.into_super()
    }

    fn host(&self) -> &NSView {
        self.ivars().host.get().expect("workbench host")
    }

    fn sidebar(&self) -> &NSTableView {
        self.ivars().sidebar.get().expect("workbench navigation")
    }
}

#[cfg(debug_assertions)]
mod fixture;
#[cfg(debug_assertions)]
pub(super) use fixture::result_delivery::snapshot;
#[cfg(debug_assertions)]
mod preferences_resize;

#[cfg(debug_assertions)]
pub(super) fn isolated_regression(mtm: MainThreadMarker) {
    fixture::isolated_regression(mtm);
    preferences_resize::verify(mtm);
}
