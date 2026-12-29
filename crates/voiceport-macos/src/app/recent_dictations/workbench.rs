//! Native workbench page for recent dictations.
use super::*;
use crate::controller::recent_dictations::{ApplicationFilter, search::HistorySearch};
use block2::RcBlock;
use objc2::{
    AnyThread, Message,
    rc::Weak,
    runtime::{AnyObject, ProtocolObject},
};
use objc2_foundation::{NSDictionary, NSNotification, NSNotificationCenter, NSRange};
use std::ptr::NonNull;
use unicode_segmentation::UnicodeSegmentation;
use voiceport_control::HistoryDelivery;

const PAGE_SIZE: usize = 20;
const ROW_HEIGHT: f64 = 38.;
const ROW_PITCH: f64 = 40.;
const ROW_TEXT_INSET: f64 = 28.;
const ROW_LABEL_X: f64 = 12.;
const PREVIEW_BYTES: usize = 256;
const LIST_TOP_INSET: f64 = 102.;
const LIST_BOTTOM_INSET: f64 = 16.;
const SPLIT_WIDTH: f64 = 760.;
const COLUMN_GAP: f64 = 16.;
const DETAIL_BODY_HEIGHT: f64 = 116.;
const EXPANDED_BODY_HEIGHT: f64 = 166.;
const METADATA_HEIGHT: f64 = 60.;
const DETAIL_FIELD_GAP: f64 = 4.;
const DETAIL_HEADER_HEIGHT: f64 = 30.;
const DETAIL_GAP: f64 = 8.;
const ALL_APPLICATIONS: &str = "所有应用";
const UNKNOWN_APPLICATION: &str = "应用未知";
const PAGE_MARGIN: f64 = 16.;
const APPLICATION_FILTER_WIDTH: f64 = 76.;
const DELIVERY_FILTER_WIDTH: f64 = 88.;
const FILTER_BUTTON_HEIGHT: f64 = 26.;
const FILTER_BUTTON_GAP: f64 = 8.;
const SEARCH_FILTER_GAP: f64 = 12.;
const QUICK_FILTERS: [(HistoryDelivery, &str, f64); 2] = [
    (HistoryDelivery::NotSent, "未投递", 60.),
    (HistoryDelivery::Uncertain, "结果待确认", 86.),
];
const CHIP_TOP_INSET: f64 = 97.;
const CHIP_HEIGHT: f64 = 22.;
const CHIP_GAP: f64 = 8.;
const CHIP_HORIZONTAL_PADDING: f64 = 20.;
const CHIP_TEXT_SLACK: f64 = 6.;
const CHIP_MAX_APPLICATION_WIDTH: f64 = 190.;
const CHIP_MAX_DELIVERY_WIDTH: f64 = 214.;
const FILTERED_LIST_TOP_INSET: f64 = 128.;
const PANEL_WIDTH: f64 = 280.;
const PANEL_RADIUS: f64 = 12.;
const PANEL_TOP_INSET: f64 = 97.;
const PANEL_BOTTOM_MARGIN: f64 = 16.;
const PANEL_PADDING: f64 = 8.;
const PANEL_SEARCH_PADDING: f64 = 10.;
const PANEL_SEARCH_HEIGHT: f64 = 26.;
const PANEL_SEARCH_GAP: f64 = 6.;
const PANEL_CHROME_HEIGHT: f64 =
    PANEL_SEARCH_PADDING + PANEL_SEARCH_HEIGHT + PANEL_SEARCH_GAP + PANEL_PADDING;
const APPLICATION_OPTION_HEIGHT: f64 = 42.;
const APPLICATION_OPTION_PITCH: f64 = 44.;
const APPLICATION_VISIBLE_ROWS: usize = 5;
const DELIVERY_OPTION_HEIGHT: f64 = 34.;
const DELIVERY_OPTION_PITCH: f64 = 36.;
const PANEL_EMPTY_HEIGHT: f64 = 56.;
const OPTION_RADIUS: f64 = 7.;
const KEY_CODE_RETURN: u16 = 36;
const KEY_CODE_KEYPAD_ENTER: u16 = 76;
const KEY_CODE_ESCAPE: u16 = 53;
const KEY_CODE_UP: u16 = 126;
const KEY_CODE_DOWN: u16 = 125;
const APPLICATION_SYMBOLS: &[&str] = &["app", "app.fill", "square.grid.2x2"];
const ALL_APPLICATIONS_SYMBOLS: &[&str] =
    &["square.grid.2x2", "rectangle.grid.2x2", "square.grid.3x3"];
const UNKNOWN_APPLICATION_SYMBOLS: &[&str] = &[
    "questionmark.app",
    "questionmark.square",
    "questionmark.circle",
];

fn preview_text(summary: &RecentDictationMetadata, preview: Option<&str>) -> String {
    match preview {
        Some(text) => {
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if !text.is_empty() {
                text
            } else if summary.text_available {
                "空白正文".to_owned()
            } else {
                "旧版未保留正文".to_owned()
            }
        }
        None if summary.text_available => "无法读取正文".to_owned(),
        None => "旧版未保留正文".to_owned(),
    }
}

fn attributed_width(text: &str, attrs: &NSDictionary<NSString, AnyObject>) -> f64 {
    let size = unsafe { NSString::from_str(text).sizeWithAttributes(Some(attrs)) };
    size.width
}

fn fit_preview_with(text: &str, width: f64, measure: impl Fn(&str) -> f64) -> String {
    if text.is_empty() {
        return String::new();
    }
    if measure(text) <= width {
        return text.to_owned();
    }
    let mut boundaries: Vec<usize> = text
        .grapheme_indices(true)
        .map(|(index, _)| index)
        .collect();
    boundaries.push(text.len());
    let (mut low, mut high) = (0, boundaries.len() - 1);
    while low + 1 < high {
        let mid = (low + high) / 2;
        if measure(&format!("{}…", &text[..boundaries[mid]])) <= width {
            low = mid;
        } else {
            high = mid;
        }
    }
    format!("{}…", &text[..boundaries[low]])
}

fn fit_preview(text: &str, font: &NSFont, width: f64) -> String {
    let attrs = unsafe {
        NSDictionary::<NSString, AnyObject>::from_slices(&[NSFontAttributeName], &[font])
    };
    fit_preview_with(text, width, |candidate| attributed_width(candidate, &attrs))
}

fn text_width(text: &str, font: &NSFont) -> f64 {
    let attrs = unsafe {
        NSDictionary::<NSString, AnyObject>::from_slices(&[NSFontAttributeName], &[font])
    };
    attributed_width(text, &attrs)
}

fn chip_layout(full: &str, max_width: f64, font: &NSFont) -> (String, f64) {
    let suffix_width = text_width("  ×", font);
    let available = (max_width - CHIP_HORIZONTAL_PADDING - CHIP_TEXT_SLACK).max(20.);
    let fitted = fit_preview(full, font, (available - suffix_width).max(8.));
    let text = format!("{fitted}  ×");
    let width =
        (text_width(&text, font) + CHIP_HORIZONTAL_PADDING + CHIP_TEXT_SLACK).clamp(60., max_width);
    (text, width)
}

fn point_in_rect(point: NSPoint, frame: NSRect) -> bool {
    point.x >= frame.origin.x
        && point.x <= frame.origin.x + frame.size.width
        && point.y >= frame.origin.y
        && point.y <= frame.origin.y + frame.size.height
}

fn fallback_application_title(bundle_id: Option<&str>) -> String {
    match bundle_id {
        None => UNKNOWN_APPLICATION.to_owned(),
        Some(id) => id
            .rsplit('.')
            .find(|part| !part.is_empty())
            .unwrap_or(id)
            .to_owned(),
    }
}

fn application_subtitle(bundle_id: Option<&str>, title: &str) -> Option<String> {
    let id = bundle_id?;
    (title != id).then(|| id.to_owned())
}

fn resolve_application(bundle_id: &str) -> (String, Option<String>, Option<Retained<NSImage>>) {
    let workspace = NSWorkspace::sharedWorkspace();
    let id = NSString::from_str(bundle_id);
    let Some(url) = workspace.URLForApplicationWithBundleIdentifier(&id) else {
        let title = fallback_application_title(Some(bundle_id));
        let subtitle = application_subtitle(Some(bundle_id), &title);
        return (title, subtitle, None);
    };
    let resolved = NSBundle::bundleWithURL(&url).and_then(|bundle| {
        ["CFBundleDisplayName", "CFBundleName"]
            .into_iter()
            .find_map(|key| {
                bundle
                    .objectForInfoDictionaryKey(&NSString::from_str(key))
                    .and_then(|value| value.downcast::<NSString>().ok())
                    .map(|value| value.to_string())
                    .filter(|value| !value.trim().is_empty())
            })
    });
    let title = resolved.unwrap_or_else(|| fallback_application_title(Some(bundle_id)));
    let subtitle = application_subtitle(Some(bundle_id), &title);
    let icon = url.path().map(|path| {
        let icon = workspace.iconForFile(&path);
        icon.setSize(NSSize::new(20., 20.));
        icon
    });
    (title, subtitle, icon)
}

fn application_search_matches(query: &str, title: &str, subtitle: Option<&str>) -> bool {
    let query = query.trim();
    if query.is_empty() {
        return true;
    }
    let query = query.to_lowercase();
    title.to_lowercase().contains(&query)
        || subtitle.is_some_and(|subtitle| subtitle.to_lowercase().contains(&query))
}

struct HistoryLayout {
    list: NSRect,
    detail: NSRect,
    metadata: NSRect,
    context: NSRect,
    expand: NSRect,
    copy: NSRect,
    feedback: NSRect,
}

impl HistoryLayout {
    fn new(size: NSSize, top_inset: f64, selected: bool, expanded: bool) -> Self {
        let split = size.width >= SPLIT_WIDTH;
        let top = size.height - top_inset;
        let bottom = LIST_BOTTOM_INSET;
        let available = top - bottom;
        let width = size.width - 2. * PAGE_MARGIN;
        let list_width = if split { (width * 0.4).floor() } else { width };
        let left = if split {
            PAGE_MARGIN + list_width + COLUMN_GAP
        } else {
            PAGE_MARGIN
        };
        let right = size.width - PAGE_MARGIN;
        let detail_width = right - left;
        let info_height = if expanded {
            METADATA_HEIGHT
        } else if split {
            DETAIL_HEADER_HEIGHT
        } else {
            0.
        };
        let info_space = if info_height > 0. {
            info_height + DETAIL_FIELD_GAP
        } else {
            0.
        };
        let body_height = if split {
            available - DETAIL_HEADER_HEIGHT - info_space
        } else {
            let desired = if expanded {
                EXPANDED_BODY_HEIGHT
            } else {
                DETAIL_BODY_HEIGHT
            };
            desired.min(available - DETAIL_HEADER_HEIGHT - info_space - DETAIL_GAP - ROW_PITCH)
        };
        let header_y = bottom + body_height + info_space;
        let list_y = if selected && !split {
            header_y + DETAIL_HEADER_HEIGHT + DETAIL_GAP
        } else {
            bottom
        };
        let copy = rect(right - 90., header_y + 2., 90., 26.);
        let expand = rect(copy.min().x - 94., header_y + 2., 90., 26.);
        let feedback = rect(expand.min().x - 154., header_y + 6., 148., 18.);
        let context = if split {
            rect(
                left,
                bottom + body_height + DETAIL_FIELD_GAP,
                detail_width,
                DETAIL_HEADER_HEIGHT,
            )
        } else {
            rect(
                left,
                header_y,
                feedback.min().x - left - 6.,
                DETAIL_HEADER_HEIGHT,
            )
        };
        Self {
            list: rect(PAGE_MARGIN, list_y, list_width, top - list_y),
            detail: rect(left, bottom, detail_width, body_height),
            metadata: rect(
                left,
                bottom + body_height + DETAIL_FIELD_GAP,
                detail_width,
                METADATA_HEIGHT,
            ),
            context,
            expand,
            copy,
            feedback,
        }
    }
}

fn application_context(entry: &RecentDictationMetadata) -> String {
    entry.application_bundle_id.as_deref().map_or_else(
        || UNKNOWN_APPLICATION.to_owned(),
        |id| format!("应用：{id}"),
    )
}

fn context_text(application: &str, source: &str, font: &NSFont, width: f64) -> String {
    let application = fit_preview(application, font, width);
    let source = fit_preview(&format!("实际来源：{source}"), font, width);
    format!("{application}\n{source}")
}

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

// Lets clicks on row text fall through to the enclosing button.
define_class!(
    #[unsafe(super = NSTextField)]
    #[thread_kind = MainThreadOnly]
    struct PassThroughLabel;

    impl PassThroughLabel {
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> *mut NSView {
            std::ptr::null_mut()
        }
    }
);

// Lets clicks on icons and chevrons inside buttons pass through to the control.
define_class!(
    #[unsafe(super = NSImageView)]
    #[thread_kind = MainThreadOnly]
    struct PassThroughImageView;

    impl PassThroughImageView {
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> *mut NSView {
            std::ptr::null_mut()
        }
    }
);

#[derive(Clone, Copy, PartialEq, Eq)]
enum PillKind {
    Filter,
    Chip,
}

struct PillState {
    hovered: Cell<bool>,
    tracking: RefCell<Option<Retained<NSTrackingArea>>>,
    kind: Cell<PillKind>,
    active: Cell<bool>,
    open: Cell<bool>,
}

define_class!(
    #[unsafe(super = NSButton)]
    #[thread_kind = MainThreadOnly]
    #[ivars = PillState]
    struct PillButton;

    impl PillButton {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty: NSRect) {
            let _: () = unsafe { msg_send![super(self), drawRect: dirty] };
            let state = self.ivars();
            let accent = NSColor::selectedContentBackgroundColor();
            let label = NSColor::labelColor();
            let separator = NSColor::separatorColor();
            let hovered = state.hovered.get();
            let highlighted = self.isHighlighted();
            let active = state.active.get();
            let open = state.open.get();
            let (fill, stroke) = match state.kind.get() {
                PillKind::Chip => {
                    if active {
                        (
                            accent.colorWithAlphaComponent(if highlighted {
                                0.24
                            } else if hovered {
                                0.20
                            } else {
                                0.14
                            }),
                            Some(accent.colorWithAlphaComponent(0.38)),
                        )
                    } else {
                        (
                            label.colorWithAlphaComponent(if hovered { 0.12 } else { 0.08 }),
                            None,
                        )
                    }
                }
                PillKind::Filter => {
                    if open {
                        (
                            accent.colorWithAlphaComponent(if highlighted {
                                0.26
                            } else if hovered {
                                0.24
                            } else {
                                0.20
                            }),
                            Some(accent.colorWithAlphaComponent(0.58)),
                        )
                    } else if active {
                        (
                            accent.colorWithAlphaComponent(if highlighted {
                                0.22
                            } else if hovered {
                                0.18
                            } else {
                                0.14
                            }),
                            Some(accent.colorWithAlphaComponent(0.40)),
                        )
                    } else if highlighted {
                        (
                            label.colorWithAlphaComponent(0.14),
                            Some(separator.colorWithAlphaComponent(0.90)),
                        )
                    } else if hovered {
                        (
                            label.colorWithAlphaComponent(0.10),
                            Some(separator.colorWithAlphaComponent(0.85)),
                        )
                    } else {
                        (
                            label.colorWithAlphaComponent(0.06),
                            Some(separator.colorWithAlphaComponent(0.65)),
                        )
                    }
                }
            };
            let radius = self
                .pill_radius()
                .min(self.bounds().size.height / 2.);
            let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                self.bounds(),
                radius,
                radius,
            );
            fill.setFill();
            path.fill();
            if let Some(stroke) = stroke {
                stroke.setStroke();
                path.setLineWidth(0.8);
                path.stroke();
            }
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            let mut tracking = self.ivars().tracking.borrow_mut();
            if let Some(area) = tracking.take() {
                self.removeTrackingArea(&area);
            }
            let options = NSTrackingAreaOptions::MouseEnteredAndExited
                | NSTrackingAreaOptions::ActiveInKeyWindow
                | NSTrackingAreaOptions::InVisibleRect;
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    self.bounds(),
                    options,
                    Some(self),
                    None,
                )
            };
            self.addTrackingArea(&area);
            *tracking = Some(area);
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.set_hovered(true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.set_hovered(false);
        }

        #[unsafe(method(viewDidHide))]
        fn view_did_hide(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidHide] };
            self.set_hovered(false);
        }

        #[unsafe(method(setHovered:))]
        fn set_hovered_selector(&self, hovered: bool) {
            self.set_hovered(hovered);
        }

        #[unsafe(method(isHovered))]
        fn is_hovered_selector(&self) -> bool {
            self.ivars().hovered.get()
        }

        #[unsafe(method(focusRingMaskBounds))]
        fn focus_ring_mask_bounds(&self) -> NSRect {
            self.bounds()
        }

        #[unsafe(method(drawFocusRingMask))]
        fn draw_focus_ring_mask(&self) {
            let radius = self
                .pill_radius()
                .min(self.bounds().size.height / 2.);
            let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                self.bounds(),
                radius,
                radius,
            );
            NSColor::blackColor().setFill();
            path.fill();
        }
    }
);

impl PillButton {
    fn new(mtm: MainThreadMarker, frame: NSRect, kind: PillKind) -> Retained<Self> {
        let pill = Self::alloc(mtm).set_ivars(PillState {
            hovered: Cell::new(false),
            tracking: RefCell::new(None),
            kind: Cell::new(kind),
            active: Cell::new(false),
            open: Cell::new(false),
        });
        let pill: Retained<Self> = unsafe { msg_send![super(pill), initWithFrame: frame] };
        pill.setTitle(ns_string!(""));
        pill.setBordered(false);
        pill.setButtonType(NSButtonType::MomentaryChange);
        pill
    }

    fn pill_radius(&self) -> f64 {
        match self.ivars().kind.get() {
            PillKind::Chip => 999.,
            PillKind::Filter => 8.,
        }
    }

    fn set_hovered(&self, hovered: bool) {
        if self.ivars().hovered.replace(hovered) != hovered {
            let view: &NSView = self;
            view.setNeedsDisplay(true);
        }
    }

    fn set_active(&self, active: bool) {
        if self.ivars().active.replace(active) != active {
            let view: &NSView = self;
            view.setNeedsDisplay(true);
        }
    }

    fn set_open(&self, open: bool) {
        if self.ivars().open.replace(open) != open {
            let view: &NSView = self;
            view.setNeedsDisplay(true);
        }
    }
}

// Compact option row used by the filter popovers. Unlike list rows it stays
// transparent until hovered or selected, matching a menu/popover list.
define_class!(
    #[unsafe(super = NSButton)]
    #[thread_kind = MainThreadOnly]
    #[ivars = RowHover]
    struct OptionRowButton;

    impl OptionRowButton {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty: NSRect) {
            let _: () = unsafe { msg_send![super(self), drawRect: dirty] };
            let selected = self.state() == NSControlStateValueOn;
            let highlighted = self.isHighlighted();
            let hovered = self.ivars().hovered.get();
            let fill = if selected {
                NSColor::selectedContentBackgroundColor().colorWithAlphaComponent(
                    if highlighted {
                        0.26
                    } else if hovered {
                        0.23
                    } else {
                        0.18
                    },
                )
            } else if highlighted {
                NSColor::labelColor().colorWithAlphaComponent(0.14)
            } else if hovered {
                NSColor::labelColor().colorWithAlphaComponent(0.09)
            } else {
                return;
            };
            let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                self.bounds(),
                OPTION_RADIUS,
                OPTION_RADIUS,
            );
            fill.setFill();
            path.fill();
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            let mut tracking = self.ivars().tracking.borrow_mut();
            if let Some(area) = tracking.take() {
                self.removeTrackingArea(&area);
            }
            let options = NSTrackingAreaOptions::MouseEnteredAndExited
                | NSTrackingAreaOptions::ActiveInKeyWindow
                | NSTrackingAreaOptions::InVisibleRect;
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    self.bounds(),
                    options,
                    Some(self),
                    None,
                )
            };
            self.addTrackingArea(&area);
            *tracking = Some(area);
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.set_hovered(true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.set_hovered(false);
        }

        #[unsafe(method(viewDidHide))]
        fn view_did_hide(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidHide] };
            self.set_hovered(false);
        }

        #[unsafe(method(setHovered:))]
        fn set_hovered_selector(&self, hovered: bool) {
            self.set_hovered(hovered);
        }

        #[unsafe(method(isHovered))]
        fn is_hovered_selector(&self) -> bool {
            self.ivars().hovered.get()
        }

        #[unsafe(method(focusRingMaskBounds))]
        fn focus_ring_mask_bounds(&self) -> NSRect {
            self.bounds()
        }

        #[unsafe(method(drawFocusRingMask))]
        fn draw_focus_ring_mask(&self) {
            let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                self.bounds(),
                OPTION_RADIUS,
                OPTION_RADIUS,
            );
            NSColor::blackColor().setFill();
            path.fill();
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let owner = self
                .ivars()
                .key_owner
                .borrow()
                .as_ref()
                .and_then(|owner| owner.load());
            if let Some(owner) = owner
                && owner.handle_panel_key_event(event)
            {
                return;
            }
            let _: () = unsafe { msg_send![super(self), keyDown: event] };
        }
    }
);

impl OptionRowButton {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let row = Self::alloc(mtm).set_ivars(RowHover {
            hovered: Cell::new(false),
            tracking: RefCell::new(None),
            key_owner: RefCell::new(None),
        });
        let row: Retained<Self> = unsafe { msg_send![super(row), initWithFrame: frame] };
        row.setTitle(ns_string!(""));
        row.setBordered(false);
        row.setButtonType(NSButtonType::PushOnPushOff);
        row
    }

    fn set_key_owner(&self, owner: &HistoryPage) {
        *self.ivars().key_owner.borrow_mut() = Some(Weak::from_retained(&owner.retain()));
    }

    fn set_hovered(&self, hovered: bool) {
        if self.ivars().hovered.replace(hovered) != hovered {
            let view: &NSView = self;
            view.setNeedsDisplay(true);
        }
    }
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    struct FilterPanel;

    impl FilterPanel {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                self.bounds(),
                PANEL_RADIUS,
                PANEL_RADIUS,
            );
            NSGraphicsContext::saveGraphicsState_class();
            let shadow = NSShadow::new();
            shadow.setShadowOffset(NSSize::new(0., -3.));
            shadow.setShadowBlurRadius(16.);
            shadow.setShadowColor(Some(
                &NSColor::blackColor().colorWithAlphaComponent(0.18),
            ));
            shadow.set();
            NSColor::controlBackgroundColor().setFill();
            path.fill();
            NSGraphicsContext::restoreGraphicsState_class();
            NSColor::separatorColor().setStroke();
            path.setLineWidth(0.75);
            path.stroke();
        }
    }
);

const ROW_RADIUS: f64 = 10.;

struct RowHover {
    hovered: Cell<bool>,
    tracking: RefCell<Option<Retained<NSTrackingArea>>>,
    key_owner: RefCell<Option<Weak<HistoryPage>>>,
}

// Draws the full-height row background that the stock push-button bezel
// cannot stretch to fit two lines.
define_class!(
    #[unsafe(super = NSButton)]
    #[thread_kind = MainThreadOnly]
    #[ivars = RowHover]
    struct RowButton;

    impl RowButton {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty: NSRect) {
            let _: () = unsafe { msg_send![super(self), drawRect: dirty] };
            let selected = self.state() == NSControlStateValueOn;
            let highlighted = self.isHighlighted();
            let hovered = self.ivars().hovered.get();
            let fill = if selected {
                NSColor::selectedContentBackgroundColor().colorWithAlphaComponent(
                    if highlighted {
                        0.36
                    } else if hovered {
                        0.32
                    } else {
                        0.26
                    },
                )
            } else if highlighted {
                NSColor::labelColor().colorWithAlphaComponent(0.14)
            } else if hovered {
                NSColor::labelColor().colorWithAlphaComponent(0.12)
            } else {
                NSColor::labelColor().colorWithAlphaComponent(0.08)
            };
            let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                self.bounds(),
                ROW_RADIUS,
                ROW_RADIUS,
            );
            fill.setFill();
            path.fill();
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            let mut tracking = self.ivars().tracking.borrow_mut();
            if let Some(area) = tracking.take() {
                self.removeTrackingArea(&area);
            }
            let options = NSTrackingAreaOptions::MouseEnteredAndExited
                | NSTrackingAreaOptions::ActiveInKeyWindow
                | NSTrackingAreaOptions::InVisibleRect;
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    self.bounds(),
                    options,
                    Some(self),
                    None,
                )
            };
            self.addTrackingArea(&area);
            *tracking = Some(area);
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.set_hovered(true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.set_hovered(false);
        }

        #[unsafe(method(viewDidHide))]
        fn view_did_hide(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidHide] };
            self.set_hovered(false);
        }

        #[unsafe(method(setHovered:))]
        fn set_hovered_selector(&self, hovered: bool) {
            self.set_hovered(hovered);
        }

        #[unsafe(method(isHovered))]
        fn is_hovered_selector(&self) -> bool {
            self.ivars().hovered.get()
        }

        #[unsafe(method(focusRingMaskBounds))]
        fn focus_ring_mask_bounds(&self) -> NSRect {
            self.bounds()
        }

        #[unsafe(method(drawFocusRingMask))]
        fn draw_focus_ring_mask(&self) {
            let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                self.bounds(),
                ROW_RADIUS,
                ROW_RADIUS,
            );
            NSColor::blackColor().setFill();
            path.fill();
        }
    }
);

impl RowButton {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let row = Self::alloc(mtm).set_ivars(RowHover {
            hovered: Cell::new(false),
            tracking: RefCell::new(None),
            key_owner: RefCell::new(None),
        });
        unsafe { msg_send![super(row), initWithFrame: frame] }
    }

    fn set_hovered(&self, hovered: bool) {
        if self.ivars().hovered.replace(hovered) != hovered {
            let view: &NSView = self;
            view.setNeedsDisplay(true);
        }
    }
}

fn row_label(
    mtm: MainThreadMarker,
    row: &NSButton,
    frame: NSRect,
    size: f64,
    color: &NSColor,
) -> Retained<PassThroughLabel> {
    let label: Retained<PassThroughLabel> =
        unsafe { msg_send![PassThroughLabel::alloc(mtm), initWithFrame: frame] };
    label.setBezeled(false);
    label.setDrawsBackground(false);
    label.setEditable(false);
    label.setSelectable(false);
    label.setRefusesFirstResponder(true);
    label.setFont(Some(&NSFont::systemFontOfSize(size)));
    label.setTextColor(Some(color));
    label.setAlignment(NSTextAlignment::Left);
    label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    label.setUsesSingleLineMode(true);
    label.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
    label.setAccessibilityElement(false);
    row.addSubview(&label);
    label
}

fn set_label_text(label: &NSTextField, text: &str) {
    if label.stringValue().to_string() != text {
        label.setStringValue(&NSString::from_str(text));
    }
}

fn compact_label(
    parent: &NSView,
    mtm: MainThreadMarker,
    frame: NSRect,
    font: &NSFont,
    color: &NSColor,
) -> Retained<PassThroughLabel> {
    let label: Retained<PassThroughLabel> =
        unsafe { msg_send![PassThroughLabel::alloc(mtm), initWithFrame: frame] };
    label.setBezeled(false);
    label.setDrawsBackground(false);
    label.setEditable(false);
    label.setSelectable(false);
    label.setRefusesFirstResponder(true);
    label.setFont(Some(font));
    label.setTextColor(Some(color));
    label.setAlignment(NSTextAlignment::Left);
    label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    label.setUsesSingleLineMode(true);
    label.setAccessibilityElement(false);
    parent.addSubview(&label);
    label
}

fn pass_icon(
    parent: &NSView,
    mtm: MainThreadMarker,
    frame: NSRect,
    image: Option<&NSImage>,
    symbols: &[&str],
    symbol_size: f64,
    tint: Option<&NSColor>,
) -> Retained<PassThroughImageView> {
    let view: Retained<PassThroughImageView> =
        unsafe { msg_send![PassThroughImageView::alloc(mtm), initWithFrame: frame] };
    view.setImageScaling(NSImageScaling::ScaleProportionallyDown);
    view.setAccessibilityElement(false);
    if let Some(image) = image {
        view.setImage(Some(image));
    } else if let Some(symbol) = symbols
        .iter()
        .find_map(|name| symbol_image(name, symbol_size))
    {
        view.setImage(Some(&symbol));
    }
    if let Some(tint) = tint {
        view.setContentTintColor(Some(tint));
    }
    parent.addSubview(&view);
    view
}

fn set_option_selected(button: &OptionRowButton, check: &PassThroughImageView, selected: bool) {
    let state = if selected {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    };
    if button.state() != state {
        button.setState(state);
        let view: &NSView = button;
        view.setNeedsDisplay(true);
    }
    check.setHidden(!selected);
    button.setAccessibilitySelected(selected);
}

fn set_chevron(chevron: &PassThroughImageView, open: bool) {
    let symbol = if open { "chevron.up" } else { "chevron.down" };
    if let Some(image) = symbol_image(symbol, 9.) {
        chevron.setImage(Some(&image));
    }
}

const DELIVERY_FILTERS: [(Option<HistoryDelivery>, &str); 6] = [
    (None, "所有投递状态"),
    (Some(HistoryDelivery::Confirmed), "已确认"),
    (Some(HistoryDelivery::Failed), "明确失败"),
    (Some(HistoryDelivery::Uncertain), "未验证、未知或部分投递"),
    (Some(HistoryDelivery::NotSent), "未投递"),
    (Some(HistoryDelivery::Pending), "等待投递或确认"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
enum ApplicationChoice {
    Any,
    Unknown,
    Bundle(String),
}

impl ApplicationChoice {
    fn from_bundle(bundle: Option<&str>) -> Self {
        match bundle {
            Some(id) => Self::Bundle(id.to_owned()),
            None => Self::Unknown,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FilterPanelKind {
    Application,
    Delivery,
}

#[derive(Clone)]
struct ApplicationOption {
    choice: ApplicationChoice,
    title: String,
    subtitle: Option<String>,
    count: usize,
    icon: Option<Retained<NSImage>>,
    symbols: &'static [&'static str],
}

#[derive(Clone)]
struct ResolvedApplication {
    title: String,
    subtitle: Option<String>,
    icon: Option<Retained<NSImage>>,
}

struct ApplicationsSignature {
    total: usize,
    applications: Vec<(Option<String>, usize)>,
}

impl ApplicationsSignature {
    fn new(total: usize, applications: &[(Option<&str>, usize)]) -> Self {
        Self {
            total,
            applications: applications
                .iter()
                .map(|(bundle, count)| (bundle.map(str::to_owned), *count))
                .collect(),
        }
    }

    fn matches(&self, total: usize, applications: &[(Option<&str>, usize)]) -> bool {
        self.total == total
            && self.applications.len() == applications.len()
            && self.applications.iter().zip(applications).all(
                |((saved_bundle, saved_count), (bundle, count))| {
                    saved_bundle.as_deref() == *bundle && saved_count == count
                },
            )
    }
}

#[derive(PartialEq)]
struct FilterChromeState {
    choice: ApplicationChoice,
    delivery: Option<HistoryDelivery>,
    options_generation: u64,
    width: f64,
    height: f64,
}

struct ApplicationRow {
    button: Retained<OptionRowButton>,
    icon: Retained<PassThroughImageView>,
    title: Retained<PassThroughLabel>,
    check: Retained<PassThroughImageView>,
}

struct DeliveryRow {
    button: Retained<OptionRowButton>,
    title: Retained<PassThroughLabel>,
    check: Retained<PassThroughImageView>,
}

#[cfg(debug_assertions)]
mod fixture;
#[cfg(debug_assertions)]
pub(in crate::app) use fixture::{capture_pages, verify_restored_history, verify_search_recovery};

#[cfg(debug_assertions)]
pub(in crate::app) fn run_fixture(mtm: MainThreadMarker, output: &std::path::Path) {
    verify_expanded_detail(mtm);
    fixture::run(mtm, output);
}

#[cfg(debug_assertions)]
fn verify_expanded_detail(mtm: MainThreadMarker) {
    use crate::controller::recent_dictations::fixture::SyntheticDictations;

    let owner = Delegate::new(mtm);
    let mut source = SyntheticDictations::new();
    let (first, _) = source.begin(true, false);
    source.finish(first, "另一条");
    let bundle = format!("com.example.{}", "LongName".repeat(20));
    let (second, _) = source.begin_in_application(&bundle, false);
    let body = "第一行🙂\n后续内容\n".repeat(50);
    source.finish(second, &body);
    let frame = rect(0., 0., 516., 408.);
    let page = HistoryPage::build(&owner, frame);
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setContentView(Some(&page));
    let keys = page.key_views();
    window.setAutorecalculatesKeyViewLoop(false);
    for (from, to) in keys.iter().zip(keys.iter().cycle().skip(1)) {
        unsafe { from.setNextKeyView(Some(to)) };
    }
    let c = &source.controller;
    page.refresh(c);
    let controls = page.controls();
    page.select_row(c, &controls.rows[0]);
    let compact = controls.list.frame();
    assert_eq!(controls.detail.frame().size.height, DETAIL_BODY_HEIGHT);
    assert!(controls.context.stringValue().to_string().contains('…'));
    let full_context = controls.context.toolTip().unwrap().to_string();
    assert!(full_context.contains(&bundle));
    assert!(controls.metadata.isHidden());
    assert_eq!(
        unsafe { controls.copy.nextKeyView() }.as_deref(),
        Some(&***controls.expand)
    );
    assert!(window.makeFirstResponder(Some(&controls.expand)));
    let selection = NSRange::new(0, 3);
    controls.text.setSelectedRange(selection);
    assert!(
        page.copy_with(c, &controls.copy, |value| value == body)
            .is_some()
    );
    unsafe { controls.expand.performClick(None) };
    assert!(controls.expand.isAccessibilityExpanded());
    assert!(!controls.metadata.isHidden() && controls.context.isHidden());
    assert_eq!(controls.metadata_text.string().to_string(), full_context);
    assert_eq!(controls.text.string().to_string(), body);
    assert_eq!(NSText::selectedRange(&controls.text), selection);
    assert!(controls.detail.frame().size.height > DETAIL_BODY_HEIGHT);
    assert!(controls.list.frame().size.height >= ROW_PITCH);
    assert!(controls.list.frame().origin.y >= controls.expand.frame().max().y + DETAIL_GAP);
    assert!(controls.rows[0].isAccessibilityExpanded());
    page.refresh(c);
    assert!(!controls.copy.isEnabled());
    assert!(
        page.copy_with(c, &controls.copy, |_| unreachable!())
            .is_none()
    );
    unsafe { controls.expand.performClick(None) };
    assert_eq!(controls.list.frame(), compact);
    assert!(controls.metadata.isHidden() && !controls.context.isHidden());
    assert_eq!(NSText::selectedRange(&controls.text), selection);
    unsafe { controls.expand.performClick(None) };
    page.select_row(c, &controls.rows[1]);
    assert!(controls.metadata.isHidden() && !controls.expand.isAccessibilityExpanded());
    assert_eq!(controls.text.string().to_string(), "另一条");
    assert!(
        !controls
            .metadata_text
            .string()
            .to_string()
            .contains(&bundle)
    );
    assert!(controls.copy.isEnabled());
    unsafe { controls.expand.performClick(None) };
    page.clear_display();
    assert!(controls.expand.isHidden() && controls.metadata.isHidden());
    assert!(controls.text.string().is_empty() && controls.metadata_text.string().is_empty());
    assert!(controls.context.toolTip().is_none());
    println!("workbench recent dictations: expanded metadata, selection, copy guard and cleanup");
}

struct RowContent {
    preview: String,
    bundle: Option<String>,
    date_and_status: String,
}

struct Controls {
    previous: Retained<NSButton>,
    next: Retained<NSButton>,
    position: Retained<NSTextField>,
    retention: Retained<NSTextField>,
    more: Retained<NSPopUpButton>,
    clear: Retained<NSMenuItem>,
    quick_filters: [Retained<PillButton>; QUICK_FILTERS.len()],
    search: Retained<NSSearchField>,
    application_filter: Retained<PillButton>,
    application_filter_chevron: Retained<PassThroughImageView>,
    delivery_filter: Retained<PillButton>,
    delivery_filter_chevron: Retained<PassThroughImageView>,
    application_chip: Retained<PillButton>,
    application_chip_label: Retained<PassThroughLabel>,
    delivery_chip: Retained<PillButton>,
    delivery_chip_label: Retained<PassThroughLabel>,
    panel: Retained<FilterPanel>,
    panel_search: Retained<NSSearchField>,
    application_scroll: Retained<NSScrollView>,
    application_document: Retained<RowList>,
    delivery_scroll: Retained<NSScrollView>,
    panel_empty: Retained<NSTextField>,
    delivery_rows: [DeliveryRow; 6],
    empty: Retained<NSTextField>,
    detail_hint: Retained<NSTextField>,
    list: Retained<NSScrollView>,
    list_document: Retained<RowList>,
    rows: [Retained<NSButton>; PAGE_SIZE],
    row_previews: [Retained<PassThroughLabel>; PAGE_SIZE],
    row_metas: [Retained<PassThroughLabel>; PAGE_SIZE],
    context: Retained<NSTextField>,
    expand: Retained<NSButton>,
    metadata: Retained<NSScrollView>,
    metadata_text: Retained<NSTextView>,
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
    application: ApplicationChoice,
    warning: Option<&'static str>,
}

#[cfg(debug_assertions)]
type FixtureClearConfirmation = fn(&NSAlert) -> NSModalResponse;

pub(in crate::app) struct Ivars {
    owner: Weak<Delegate>,
    controls: OnceCell<Controls>,
    entries: RefCell<Vec<RecentDictationMetadata>>,
    row_contents: RefCell<Vec<RowContent>>,
    selection: RefCell<Option<String>>,
    copy_attempted: Cell<bool>,
    page: Cell<usize>,
    rendered: RefCell<Option<PageRequest>>,
    applications_revision: Cell<Option<u64>>,
    applications_signature: RefCell<Option<ApplicationsSignature>>,
    application_cache: RefCell<std::collections::HashMap<String, ResolvedApplication>>,
    options_generation: Cell<u64>,
    filter_chrome_state: RefCell<Option<FilterChromeState>>,
    application_options: RefCell<Vec<ApplicationOption>>,
    application_rows: RefCell<Vec<ApplicationRow>>,
    application_choice: RefCell<ApplicationChoice>,
    delivery_choice: Cell<Option<HistoryDelivery>>,
    open_panel: Cell<Option<FilterPanelKind>>,
    panel_return_focus: RefCell<Option<Weak<NSView>>>,
    panel_key_next: RefCell<Option<Retained<NSView>>>,
    application_key_loop_wired: Cell<bool>,
    panel_monitor: RefCell<Option<Retained<AnyObject>>>,
    search: RefCell<Option<HistorySearch>>,
    clear_feedback: RefCell<Option<(u64, String)>>,
    #[cfg(debug_assertions)]
    fixture_clear_confirmation: Cell<Option<FixtureClearConfirmation>>,
    scroll_y: Cell<f64>,
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    pub(in crate::app) struct HistoryPage;

    impl HistoryPage {
        #[unsafe(method(resizeSubviewsWithOldSize:))]
        fn resize_subviews(&self, old_size: NSSize) {
            let _: () = unsafe { msg_send![super(self), resizeSubviewsWithOldSize: old_size] };
            if self.ivars().controls.get().is_some() {
                self.sync_filter_chrome();
                self.layout_rows();
                self.layout_panel_rows(false);
                let rows = &self.controls().rows;
                let selected = rows.iter().position(|row| {
                    !row.isHidden() && row.state() == NSControlStateValueOn
                });
                if let Some(index) = selected
                    && let Some(entry) = self.ivars().entries.borrow().get(index)
                {
                    self.update_context(entry);
                }
                // Tab can move focus without activating a different dictation.
                let focused = rows.iter().find(|row| !row.isHidden() && self.has_focus(row));
                if let Some(row) = focused.or_else(|| selected.map(|index| &rows[index])) {
                    self.reveal_row(row);
                }
            }
        }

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
        fn clear(&self, sender: &NSMenuItem) {
            #[cfg(debug_assertions)]
            if let Some(confirm) = self.ivars().fixture_clear_confirmation.get() {
                self.clear_with(sender, |alert| {
                    self.ivars().fixture_clear_confirmation.set(None);
                    confirm(alert)
                });
                return;
            }
            self.clear_with(sender, NSAlert::runModal);
        }

        #[unsafe(method(filterWorkbenchDictations:))]
        fn filter(&self, sender: &NSControl) {
            let Some(owner) = self.action_owner() else { return; };
            let controls = self.controls();
            let search: &NSControl = &controls.search;
            if !(sender.isEnabled() && std::ptr::eq(search, sender)) {
                return;
            }
            if self.ivars().open_panel.get().is_some() {
                self.show_filter_panel(None);
            }
            if let Ok(slot) = owner.ivars().controller.try_borrow()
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

        #[unsafe(method(filterWorkbenchApplications:))]
        fn filter_applications(&self, _sender: &NSControl) {
            if self.ivars().open_panel.get() == Some(FilterPanelKind::Application) {
                self.refresh_panel_rows();
            }
        }

        #[unsafe(method(toggleApplicationFilterPanel:))]
        fn toggle_application_panel(&self, _sender: &NSButton) {
            self.toggle_filter_panel(
                FilterPanelKind::Application,
                &self.controls().application_filter,
            );
        }

        #[unsafe(method(toggleDeliveryFilterPanel:))]
        fn toggle_delivery_panel(&self, _sender: &NSButton) {
            self.toggle_filter_panel(FilterPanelKind::Delivery, &self.controls().delivery_filter);
        }

        #[unsafe(method(selectWorkbenchApplication:))]
        fn select_application_option(&self, sender: &NSButton) {
            let index = sender.tag();
            if index < 0 {
                return;
            }
            let choice = self
                .ivars()
                .application_options
                .borrow()
                .get(index as usize)
                .map(|option| option.choice.clone());
            if let Some(choice) = choice {
                self.select_application(choice);
            }
        }

        #[unsafe(method(selectWorkbenchDelivery:))]
        fn select_delivery_option(&self, sender: &NSButton) {
            let index = sender.tag();
            if index < 0 {
                return;
            }
            let Some((filter, _)) = DELIVERY_FILTERS.get(index as usize).copied() else {
                return;
            };
            self.select_delivery(filter);
        }

        #[unsafe(method(toggleQuickDeliveryFilter:))]
        fn toggle_quick_delivery_filter(&self, sender: &NSButton) {
            let Some(index) = self.controls().quick_filters.iter().position(|button| {
                std::ptr::eq(&***button, sender) && button.isEnabled()
            }) else { return; };
            let filter = QUICK_FILTERS[index].0;
            self.select_delivery((self.ivars().delivery_choice.get() != Some(filter)).then_some(filter));
        }

        #[unsafe(method(clearApplicationFilter:))]
        fn clear_application_filter(&self, sender: &NSButton) {
            let controls = self.controls();
            let chip: &NSButton = &controls.application_chip;
            if !std::ptr::eq(sender, chip)
                || sender.isHidden()
                || !sender.isEnabled()
            {
                return;
            }
            let had_focus = self.has_focus(sender);
            let changed =
                *self.ivars().application_choice.borrow() != ApplicationChoice::Any;
            if changed {
                *self.ivars().application_choice.borrow_mut() = ApplicationChoice::Any;
            }
            self.apply_filter_choice(changed);
            if had_focus {
                self.focus(&controls.application_filter);
            }
        }

        #[unsafe(method(clearDeliveryFilter:))]
        fn clear_delivery_filter(&self, sender: &NSButton) {
            let controls = self.controls();
            let chip: &NSButton = &controls.delivery_chip;
            if !std::ptr::eq(sender, chip)
                || sender.isHidden()
                || !sender.isEnabled()
            {
                return;
            }
            let had_focus = self.has_focus(sender);
            let changed = self.ivars().delivery_choice.get().is_some();
            if changed {
                self.ivars().delivery_choice.set(None);
            }
            self.apply_filter_choice(changed);
            if had_focus {
                self.focus(&controls.delivery_filter);
            }
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: *mut AnyObject) {
            if self.ivars().open_panel.get().is_some() {
                self.show_filter_panel(None);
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
            if self.ivars().open_panel.get().is_some() {
                self.show_filter_panel(None);
            }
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
            if self.ivars().open_panel.get().is_some() {
                self.show_filter_panel(None);
            }
            if let Ok(slot) = owner.ivars().controller.try_borrow()
                && let Some(c) = slot.as_ref()
            {
                self.select_row(c, sender);
            }
        }

        #[unsafe(method(toggleWorkbenchDictationDetail:))]
        fn toggle_detail(&self, sender: &NSButton) {
            let controls = self.controls();
            if !std::ptr::eq(&*controls.expand, sender) || sender.isHidden()
                || self.action_owner().is_none() { return; }
            if self.ivars().open_panel.get().is_some() {
                self.show_filter_panel(None);
            }
            self.set_detail_expanded(controls.metadata.isHidden());
            self.layout_rows();
            if let Some(row) = controls.rows.iter().find(|row| {
                !row.isHidden() && row.state() == NSControlStateValueOn
            }) {
                self.reveal_row(row);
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

        #[unsafe(method(historyClipBoundsDidChange:))]
        fn clip_bounds_did_change(&self, _notification: &NSNotification) {
            self.sync_scroll_hover();
        }
    }

    unsafe impl NSObjectProtocol for HistoryPage {}

    unsafe impl NSControlTextEditingDelegate for HistoryPage {
        #[unsafe(method(control:textView:doCommandBySelector:))]
        unsafe fn control_text_view_do_command_by_selector(
            &self,
            control: &NSControl,
            _text_view: &NSTextView,
            command_selector: objc2::runtime::Sel,
        ) -> bool {
            self.handle_panel_command(control, command_selector)
        }

        #[unsafe(method(controlTextDidChange:))]
        fn control_text_did_change(&self, notification: &NSNotification) {
            let Some(control) = notification
                .object()
                .and_then(|object| object.downcast::<NSControl>().ok())
            else {
                return;
            };
            let search: &NSControl = &self.controls().panel_search;
            if std::ptr::eq(search, &*control)
                && self.ivars().open_panel.get() == Some(FilterPanelKind::Application)
            {
                self.refresh_panel_rows();
            }
        }
    }

    unsafe impl NSTextFieldDelegate for HistoryPage {}
    unsafe impl NSSearchFieldDelegate for HistoryPage {}
);

impl HistoryPage {
    pub(in crate::app) fn build(owner: &Delegate, frame: NSRect) -> Retained<Self> {
        let mtm = owner.mtm();
        let page = Self::alloc(mtm).set_ivars(Ivars {
            owner: Weak::from_retained(&owner.retain()),
            controls: OnceCell::new(),
            entries: RefCell::new(Vec::new()),
            row_contents: RefCell::new(Vec::new()),
            selection: RefCell::new(None),
            copy_attempted: Cell::new(false),
            page: Cell::new(0),
            rendered: RefCell::new(None),
            applications_revision: Cell::new(None),
            applications_signature: RefCell::new(None),
            application_cache: RefCell::new(std::collections::HashMap::new()),
            options_generation: Cell::new(0),
            filter_chrome_state: RefCell::new(None),
            application_options: RefCell::new(Vec::new()),
            application_rows: RefCell::new(Vec::new()),
            application_choice: RefCell::new(ApplicationChoice::Any),
            delivery_choice: Cell::new(None),
            open_panel: Cell::new(None),
            panel_return_focus: RefCell::new(None),
            panel_key_next: RefCell::new(None),
            application_key_loop_wired: Cell::new(false),
            panel_monitor: RefCell::new(None),
            search: RefCell::new(None),
            clear_feedback: RefCell::new(None),
            #[cfg(debug_assertions)]
            fixture_clear_confirmation: Cell::new(None),
            scroll_y: Cell::new(0.),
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
        let position = owner.label(&page, "", rect(112., height - 36., width - 290., 21.), 12.);
        position.setAlignment(NSTextAlignment::Right);
        position.setAutoresizingMask(top | wide);
        position
            .setAccessibilityIdentifier(Some(ns_string!("voiceport.workbench.history.position")));
        let retention = owner.caption(&page, "", rect(16., height - 58., width - 168., 18.));
        retention.setAutoresizingMask(top | wide);
        let more = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            rect(width - 94., height - 65., 78., 26.),
            true,
        );
        more.setAutoresizingMask(top | NSAutoresizingMaskOptions::ViewMinXMargin);
        more.setAccessibilityLabel(Some(ns_string!("更多历史操作")));
        more.setAccessibilityIdentifier(Some(ns_string!("voiceport.workbench.history.more")));
        more.setAutoenablesItems(false);
        more.addItemWithTitle(ns_string!("更多"));
        more.addItemWithTitle(ns_string!("清空全部历史"));
        let clear = more.itemAtIndex(1).unwrap();
        unsafe {
            clear.setTarget(Some(&*page));
            clear.setAction(Some(sel!(clearWorkbenchDictations:)));
        }
        page.addSubview(&more);
        let delivery_x = width - PAGE_MARGIN - DELIVERY_FILTER_WIDTH;
        let application_x = delivery_x - FILTER_BUTTON_GAP - APPLICATION_FILTER_WIDTH;
        let filter_font = NSFont::systemFontOfSize_weight(12., unsafe { NSFontWeightMedium });
        let quick_width = QUICK_FILTERS
            .iter()
            .map(|(_, _, width)| width + FILTER_BUTTON_GAP)
            .sum::<f64>();
        let mut quick_x = application_x - quick_width;
        let search_width = (quick_x - SEARCH_FILTER_GAP - PAGE_MARGIN).max(80.);
        let quick_filters = std::array::from_fn(|index| {
            let (_, title, width) = QUICK_FILTERS[index];
            let button = PillButton::new(
                mtm,
                rect(quick_x, height - 91., width, FILTER_BUTTON_HEIGHT),
                PillKind::Filter,
            );
            button.setAutoresizingMask(top | NSAutoresizingMaskOptions::ViewMinXMargin);
            button.setAccessibilityLabel(Some(&NSString::from_str(title)));
            button.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
                "voiceport.workbench.history.quick-{index}"
            ))));
            unsafe {
                button.setTarget(Some(&*page));
                button.setAction(Some(sel!(toggleQuickDeliveryFilter:)));
            }
            let label = compact_label(
                &button,
                mtm,
                rect(4., 5., width - 8., 16.),
                &filter_font,
                &NSColor::labelColor(),
            );
            label.setAlignment(NSTextAlignment::Center);
            label.setStringValue(&NSString::from_str(title));
            page.addSubview(&button);
            quick_x += FILTER_BUTTON_GAP + width;
            button
        });
        let search = NSSearchField::initWithFrame(
            NSSearchField::alloc(mtm),
            rect(
                PAGE_MARGIN,
                height - 91.,
                search_width,
                FILTER_BUTTON_HEIGHT,
            ),
        );
        search.setAutoresizingMask(top | wide);
        search.setPlaceholderString(Some(ns_string!("搜索听写正文")));
        search.setAccessibilityLabel(Some(ns_string!("搜索听写正文")));
        search.setAccessibilityIdentifier(Some(ns_string!("voiceport.workbench.history.search")));
        search.setSendsWholeSearchString(false);
        search.setSendsSearchStringImmediately(true);
        let application_filter = PillButton::new(
            mtm,
            rect(
                application_x,
                height - 91.,
                APPLICATION_FILTER_WIDTH,
                FILTER_BUTTON_HEIGHT,
            ),
            PillKind::Filter,
        );
        application_filter.setAutoresizingMask(top | NSAutoresizingMaskOptions::ViewMinXMargin);
        application_filter.setAccessibilityLabel(Some(ns_string!("筛选应用")));
        application_filter.setAccessibilityIdentifier(Some(ns_string!(
            "voiceport.workbench.history.application"
        )));
        application_filter.setAccessibilityExpanded(false);
        unsafe {
            application_filter.setTarget(Some(&*page));
            application_filter.setAction(Some(sel!(toggleApplicationFilterPanel:)));
        }
        page.addSubview(&application_filter);
        let application_filter_label = compact_label(
            &application_filter,
            mtm,
            rect(10., 5., APPLICATION_FILTER_WIDTH - 32., 16.),
            &filter_font,
            &NSColor::labelColor(),
        );
        application_filter_label.setStringValue(ns_string!("应用"));
        let application_filter_chevron = pass_icon(
            &application_filter,
            mtm,
            rect(APPLICATION_FILTER_WIDTH - 22., 7., 12., 12.),
            None,
            &["chevron.down"],
            9.,
            Some(&NSColor::secondaryLabelColor()),
        );
        let delivery_filter = PillButton::new(
            mtm,
            rect(
                delivery_x,
                height - 91.,
                DELIVERY_FILTER_WIDTH,
                FILTER_BUTTON_HEIGHT,
            ),
            PillKind::Filter,
        );
        delivery_filter.setAutoresizingMask(top | NSAutoresizingMaskOptions::ViewMinXMargin);
        delivery_filter.setAccessibilityLabel(Some(ns_string!("筛选投递状态")));
        delivery_filter
            .setAccessibilityIdentifier(Some(ns_string!("voiceport.workbench.history.delivery")));
        delivery_filter.setAccessibilityExpanded(false);
        unsafe {
            delivery_filter.setTarget(Some(&*page));
            delivery_filter.setAction(Some(sel!(toggleDeliveryFilterPanel:)));
        }
        page.addSubview(&delivery_filter);
        let delivery_filter_label = compact_label(
            &delivery_filter,
            mtm,
            rect(10., 5., DELIVERY_FILTER_WIDTH - 32., 16.),
            &filter_font,
            &NSColor::labelColor(),
        );
        delivery_filter_label.setStringValue(ns_string!("投递状态"));
        let delivery_filter_chevron = pass_icon(
            &delivery_filter,
            mtm,
            rect(DELIVERY_FILTER_WIDTH - 22., 7., 12., 12.),
            None,
            &["chevron.down"],
            9.,
            Some(&NSColor::secondaryLabelColor()),
        );
        unsafe {
            search.setTarget(Some(&*page));
            search.setAction(Some(sel!(filterWorkbenchDictations:)));
        }
        page.addSubview(&search);
        let chip_y = height - CHIP_TOP_INSET - CHIP_HEIGHT;
        let application_chip = PillButton::new(
            mtm,
            rect(PAGE_MARGIN, chip_y, 140., CHIP_HEIGHT),
            PillKind::Chip,
        );
        application_chip.setAutoresizingMask(top);
        application_chip.setHidden(true);
        application_chip.setAccessibilityIdentifier(Some(ns_string!(
            "voiceport.workbench.history.clear-application"
        )));
        application_chip.setAccessibilityLabel(Some(ns_string!("清除应用筛选")));
        unsafe {
            application_chip.setTarget(Some(&*page));
            application_chip.setAction(Some(sel!(clearApplicationFilter:)));
        }
        page.addSubview(&application_chip);
        let chip_font = NSFont::systemFontOfSize(12.);
        let application_chip_label = compact_label(
            &application_chip,
            mtm,
            rect(10., 3., 120., 16.),
            &chip_font,
            &NSColor::labelColor(),
        );
        let delivery_chip = PillButton::new(
            mtm,
            rect(PAGE_MARGIN, chip_y, 160., CHIP_HEIGHT),
            PillKind::Chip,
        );
        delivery_chip.setAutoresizingMask(top);
        delivery_chip.setHidden(true);
        delivery_chip.setAccessibilityIdentifier(Some(ns_string!(
            "voiceport.workbench.history.clear-delivery"
        )));
        delivery_chip.setAccessibilityLabel(Some(ns_string!("清除投递状态筛选")));
        unsafe {
            delivery_chip.setTarget(Some(&*page));
            delivery_chip.setAction(Some(sel!(clearDeliveryFilter:)));
        }
        page.addSubview(&delivery_chip);
        let delivery_chip_label = compact_label(
            &delivery_chip,
            mtm,
            rect(10., 3., 140., 16.),
            &chip_font,
            &NSColor::labelColor(),
        );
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
        list.setAutoresizingMask(NSAutoresizingMaskOptions::empty());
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
        let detail_hint = owner.caption(&page, "选择一条听写查看正文", NSRect::ZERO);
        detail_hint.setAlignment(NSTextAlignment::Center);
        detail_hint.setHidden(true);
        let rows = std::array::from_fn(|index| {
            let row = RowButton::new(
                mtm,
                rect(0., index as f64 * ROW_PITCH, width - 32., ROW_HEIGHT),
            );
            row.setTitle(ns_string!(""));
            row.setBordered(false);
            row.setButtonType(NSButtonType::PushOnPushOff);
            row.setAlignment(NSTextAlignment::Left);
            row.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
            unsafe {
                row.setTarget(Some(&*page));
                row.setAction(Some(sel!(selectWorkbenchDictation:)));
            }
            row.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
                "voiceport.workbench.history.row-{index}"
            ))));
            row.setHidden(true);
            list_document.addSubview(&row);
            row.into_super()
        });
        let row_width = width - 32. - 2. * ROW_LABEL_X;
        let row_previews = std::array::from_fn(|index| {
            row_label(
                mtm,
                &rows[index],
                rect(ROW_LABEL_X, 3., row_width, 17.),
                13.,
                &NSColor::labelColor(),
            )
        });
        let row_metas = std::array::from_fn(|index| {
            row_label(
                mtm,
                &rows[index],
                rect(ROW_LABEL_X, 20., row_width, 15.),
                11.,
                &NSColor::secondaryLabelColor(),
            )
        });
        let layout = HistoryLayout::new(frame.size, LIST_TOP_INSET, false, false);
        let context = owner.caption(&page, "", layout.context);
        context.setMaximumNumberOfLines(2);
        context.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        context.setUsesSingleLineMode(false);
        if let Some(cell) = context.cell() {
            cell.setTruncatesLastVisibleLine(true);
        }
        context.setHidden(true);
        let expand = page.button(
            "展开详情",
            sel!(toggleWorkbenchDictationDetail:),
            "expand-detail",
            layout.expand,
        );
        expand.setAccessibilityExpanded(false);
        expand.setHidden(true);
        let (detail, text) =
            page.detail_text(owner, layout.detail, 13., ns_string!("这条听写的正文"));
        let (metadata, metadata_text) = page.detail_text(
            owner,
            layout.metadata,
            11.,
            ns_string!("完整应用和实际来源"),
        );
        let copy = page.button(
            "复制全文",
            sel!(copyWorkbenchDictation:),
            "copy",
            layout.copy,
        );
        copy.setAccessibilityLabel(Some(ns_string!("复制全文")));
        copy.setHidden(true);
        let feedback = owner.caption(&page, "", layout.feedback);
        feedback.setAlignment(NSTextAlignment::Right);
        let panel: Retained<FilterPanel> = unsafe {
            msg_send![
                FilterPanel::alloc(mtm),
                initWithFrame: rect(
                    width - PAGE_MARGIN - PANEL_WIDTH,
                    height - PANEL_TOP_INSET - 232.,
                    PANEL_WIDTH,
                    232.,
                )
            ]
        };
        panel.setHidden(true);
        panel.setAutoresizingMask(top);
        panel.setAccessibilityElement(true);
        panel.setAccessibilityRole(Some(unsafe { NSAccessibilityGroupRole }));
        panel.setAccessibilityIdentifier(Some(ns_string!(
            "voiceport.workbench.history.filter-panel"
        )));
        panel.setAccessibilityLabel(Some(ns_string!("筛选面板")));
        let panel_width = PANEL_WIDTH;
        let panel_search = NSSearchField::initWithFrame(
            NSSearchField::alloc(mtm),
            rect(
                PANEL_SEARCH_PADDING,
                232. - PANEL_CHROME_HEIGHT + PANEL_PADDING,
                panel_width - 2. * PANEL_SEARCH_PADDING,
                PANEL_SEARCH_HEIGHT,
            ),
        );
        panel_search.setPlaceholderString(Some(ns_string!("搜索应用或 Bundle ID")));
        panel_search.setAccessibilityLabel(Some(ns_string!("搜索应用")));
        panel_search.setAccessibilityIdentifier(Some(ns_string!(
            "voiceport.workbench.history.application-search"
        )));
        panel_search.setSendsWholeSearchString(false);
        panel_search.setSendsSearchStringImmediately(true);
        unsafe {
            panel_search.setTarget(Some(&*page));
            panel_search.setAction(Some(sel!(filterWorkbenchApplications:)));
            let delegate: &ProtocolObject<dyn NSSearchFieldDelegate> =
                ProtocolObject::from_ref(&*page);
            panel_search.setDelegate(Some(delegate));
        }
        panel.addSubview(&panel_search);
        let application_scroll = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            rect(
                PANEL_PADDING - 2.,
                PANEL_PADDING,
                panel_width - 2. * (PANEL_PADDING - 2.),
                220.,
            ),
        );
        application_scroll.setDrawsBackground(false);
        application_scroll.setHasVerticalScroller(true);
        application_scroll.setAutohidesScrollers(true);
        application_scroll.setScrollerStyle(NSScrollerStyle::Overlay);
        application_scroll.setBorderType(NSBorderType::NoBorder);
        let application_document: Retained<RowList> = unsafe {
            msg_send![
                RowList::alloc(mtm),
                initWithFrame: rect(
                    0.,
                    0.,
                    panel_width - 2. * (PANEL_PADDING - 2.),
                    0.,
                )
            ]
        };
        application_scroll.setDocumentView(Some(&application_document));
        panel.addSubview(&application_scroll);
        let delivery_scroll = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            rect(
                PANEL_PADDING - 2.,
                PANEL_PADDING,
                panel_width - 2. * (PANEL_PADDING - 2.),
                6. * DELIVERY_OPTION_PITCH,
            ),
        );
        delivery_scroll.setDrawsBackground(false);
        delivery_scroll.setHasVerticalScroller(true);
        delivery_scroll.setAutohidesScrollers(true);
        delivery_scroll.setScrollerStyle(NSScrollerStyle::Overlay);
        delivery_scroll.setBorderType(NSBorderType::NoBorder);
        delivery_scroll.setHidden(true);
        let delivery_document: Retained<RowList> = unsafe {
            msg_send![
                RowList::alloc(mtm),
                initWithFrame: rect(
                    0.,
                    0.,
                    panel_width - 2. * (PANEL_PADDING - 2.),
                    6. * DELIVERY_OPTION_PITCH,
                )
            ]
        };
        delivery_scroll.setDocumentView(Some(&delivery_document));
        panel.addSubview(&delivery_scroll);
        let panel_empty = owner.label(
            &panel,
            "没有匹配的应用",
            rect(12., 20., panel_width - 24., 22.),
            12.,
        );
        panel_empty.setTextColor(Some(&NSColor::secondaryLabelColor()));
        panel_empty.setAlignment(NSTextAlignment::Center);
        panel_empty.setHidden(true);
        panel_empty.setAccessibilityIdentifier(Some(ns_string!(
            "voiceport.workbench.history.application-empty"
        )));
        let delivery_rows = std::array::from_fn(|index| {
            let (_, title_text) = DELIVERY_FILTERS[index];
            let row_width = panel_width - 2. * (PANEL_PADDING - 2.);
            let button = OptionRowButton::new(
                mtm,
                rect(
                    0.,
                    index as f64 * DELIVERY_OPTION_PITCH,
                    row_width,
                    DELIVERY_OPTION_HEIGHT,
                ),
            );
            button.setAlignment(NSTextAlignment::Left);
            unsafe {
                button.setTarget(Some(&*page));
                button.setAction(Some(sel!(selectWorkbenchDelivery:)));
            }
            button.setTag(index as isize);
            button.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
                "voiceport.workbench.history.delivery-option-{index}"
            ))));
            button.setAccessibilityLabel(Some(&NSString::from_str(title_text)));
            button.set_key_owner(&page);
            delivery_document.addSubview(&button);
            let title = compact_label(
                &button,
                mtm,
                rect(12., 8.5, row_width - 48., 17.),
                &NSFont::systemFontOfSize(13.),
                &NSColor::labelColor(),
            );
            title.setStringValue(&NSString::from_str(title_text));
            let check = pass_icon(
                &button,
                mtm,
                rect(row_width - 26., 10., 14., 14.),
                None,
                &["checkmark"],
                12.,
                Some(&NSColor::selectedContentBackgroundColor()),
            );
            check.setHidden(true);
            DeliveryRow {
                button,
                title,
                check,
            }
        });
        page.addSubview(&panel);
        let _ = page.ivars().controls.set(Controls {
            previous,
            next,
            position,
            retention,
            more,
            clear,
            quick_filters,
            search,
            application_filter,
            application_filter_chevron,
            delivery_filter,
            delivery_filter_chevron,
            application_chip,
            application_chip_label,
            delivery_chip,
            delivery_chip_label,
            panel,
            panel_search,
            application_scroll,
            application_document,
            delivery_scroll,
            panel_empty,
            delivery_rows,
            empty,
            detail_hint,
            list,
            list_document,
            rows,
            row_previews,
            row_metas,
            context,
            expand,
            metadata,
            metadata_text,
            detail,
            text,
            copy,
            feedback,
        });
        let clip = page.controls().list.contentView();
        clip.setPostsBoundsChangedNotifications(true);
        let observer: &AnyObject = &page;
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                observer,
                sel!(historyClipBoundsDidChange:),
                Some(NSViewBoundsDidChangeNotification),
                Some(&*clip),
            );
        }
        page.layout_rows();
        page.refresh_from_owner();
        page
    }

    pub(in crate::app) fn key_views(&self) -> Vec<&NSView> {
        let controls = self.controls();
        let mut views: Vec<&NSView> = vec![
            &controls.previous,
            &controls.next,
            &controls.more,
            &controls.search,
            &controls.quick_filters[0],
            &controls.quick_filters[1],
            &controls.application_filter,
            &controls.delivery_filter,
            &controls.application_chip,
            &controls.delivery_chip,
        ];
        views.extend(controls.rows.iter().map(|row| &****row));
        views.extend([
            &*controls.text as &NSView,
            &controls.copy,
            &controls.expand,
            &controls.metadata_text,
        ]);
        views.push(&controls.panel_search);
        views.extend(
            controls
                .delivery_rows
                .iter()
                .map(|row| &*row.button as &NSView),
        );
        views
    }

    fn list_top_inset(&self) -> f64 {
        let controls = self.controls();
        if controls.application_chip.isHidden() && controls.delivery_chip.isHidden() {
            LIST_TOP_INSET
        } else {
            FILTERED_LIST_TOP_INSET
        }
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

    fn detail_text(
        &self,
        owner: &Delegate,
        frame: NSRect,
        font_size: f64,
        label: &NSString,
    ) -> (Retained<NSScrollView>, Retained<NSTextView>) {
        let mtm = self.mtm();
        let wide = NSAutoresizingMaskOptions::ViewWidthSizable;
        let detail = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), frame);
        detail.setAutoresizingMask(NSAutoresizingMaskOptions::empty());
        detail.setHasVerticalScroller(true);
        detail.setAutohidesScrollers(true);
        detail.setBorderType(NSBorderType::BezelBorder);
        let text = crate::app::manual_copy::ManualCopyText::view(
            mtm,
            owner,
            voiceport_control::trace::operations::CopyRoute::RecentDictation,
            rect(0., 0., detail.contentSize().width, frame.size.height),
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
        text.setFont(Some(&NSFont::systemFontOfSize(font_size)));
        text.setTextColor(Some(&NSColor::textColor()));
        text.setAccessibilityLabel(Some(label));
        detail.setDocumentView(Some(&text));
        self.addSubview(&detail);
        detail.setHidden(true);
        (detail, text)
    }

    fn set_detail_expanded(&self, expanded: bool) {
        let controls = self.controls();
        let title = if expanded {
            ns_string!("收起详情")
        } else {
            ns_string!("展开详情")
        };
        controls
            .context
            .setHidden(expanded || controls.detail.isHidden());
        controls.metadata.setHidden(!expanded);
        controls.expand.setTitle(title);
        controls.expand.setAccessibilityExpanded(expanded);
    }

    fn layout_rows(&self) {
        let controls = self.controls();
        let size = self.bounds().size;
        let top_inset = self.list_top_inset();
        let selected = !controls.detail.isHidden();
        let layout = HistoryLayout::new(size, top_inset, selected, !controls.metadata.isHidden());
        for (view, frame) in [
            (&*controls.list as &NSView, layout.list),
            (&controls.detail, layout.detail),
            (&controls.metadata, layout.metadata),
            (&controls.context, layout.context),
            (&controls.expand, layout.expand),
            (&controls.copy, layout.copy),
            (&controls.feedback, layout.feedback),
            (
                &controls.empty,
                rect(
                    PAGE_MARGIN,
                    layout.list.max().y - 28.,
                    layout.list.size.width,
                    24.,
                ),
            ),
            (
                &controls.detail_hint,
                rect(
                    layout.detail.min().x,
                    layout.list.max().y - 28.,
                    layout.detail.size.width,
                    24.,
                ),
            ),
        ] {
            if view.frame() != frame {
                view.setFrame(frame);
            }
        }
        let count = controls.rows.iter().filter(|row| !row.isHidden()).count();
        controls
            .detail_hint
            .setHidden(size.width < SPLIT_WIDTH || selected || count == 0);
        let height = layout.list.size.height;
        let width = controls.list.contentSize().width;
        let resized = controls.list_document.frame().size.width != width;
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
        if resized {
            self.render_row_labels();
        }
        let max_y = (document.size.height - height).max(0.);
        let clip = controls.list.contentView();
        let origin = clip.bounds().origin;
        if origin.y > max_y {
            clip.scrollToPoint(NSPoint::new(origin.x, max_y));
            controls.list.reflectScrolledClipView(&clip);
        }
        self.sync_scroll_hover();
    }

    fn render_row_labels(&self) {
        let controls = self.controls();
        let cache = self.ivars().application_cache.borrow();
        let contents = self.ivars().row_contents.borrow();
        let font = NSFont::systemFontOfSize(13.);
        let meta_font = NSFont::systemFontOfSize(11.);
        for (index, content) in contents.iter().enumerate() {
            let row = &controls.rows[index];
            let width = row.bounds().size.width - ROW_TEXT_INSET;
            let preview = fit_preview(&content.preview, &font, width);
            let bundle = content.bundle.as_deref();
            let title = bundle
                .and_then(|id| cache.get(id))
                .map(|app| app.title.clone())
                .unwrap_or_else(|| fallback_application_title(bundle));
            let title_width = width - text_width(&content.date_and_status, &meta_font);
            let fitted = fit_preview(&title, &meta_font, title_width);
            set_label_text(&controls.row_previews[index], &preview);
            set_label_text(
                &controls.row_metas[index],
                &format!("{fitted}{}", content.date_and_status),
            );
            let label = format!("{}，{title}{}", content.preview, content.date_and_status);
            row.setAccessibilityLabel(Some(&NSString::from_str(&label)));
        }
    }

    fn update_context(&self, entry: &RecentDictationMetadata) {
        let controls = self.controls();
        let application = application_context(entry);
        let source = entry.source.as_deref().unwrap_or("来源未知");
        let context = context_text(
            &application,
            source,
            &NSFont::systemFontOfSize(11.),
            controls.context.bounds().size.width,
        );
        set_label_text(&controls.context, &context);
    }

    fn scroll_list_to_top(&self) {
        let controls = self.controls();
        let clip = controls.list.contentView();
        clip.scrollToPoint(NSPoint::ZERO);
        controls.list.reflectScrolledClipView(&clip);
        self.sync_scroll_hover();
    }

    fn sync_scroll_hover(&self) {
        let origin = self.controls().list.contentView().bounds().origin;
        if self.ivars().scroll_y.replace(origin.y) != origin.y {
            self.clear_row_hover();
        }
    }

    fn clear_row_hover(&self) {
        for row in &self.controls().rows {
            let row: &NSButton = row;
            let _: () = unsafe { msg_send![row, setHovered: false] };
        }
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

    fn clear_with(&self, sender: &NSMenuItem, confirm: impl FnOnce(&NSAlert) -> NSModalResponse) {
        if !std::ptr::eq(&*self.controls().clear, sender)
            || !sender.isEnabled()
            || self.action_owner().is_none()
        {
            return;
        }
        if self.ivars().open_panel.get().is_some() {
            self.show_filter_panel(None);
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

    fn toggle_filter_panel(&self, kind: FilterPanelKind, button: &PillButton) {
        if !button.isEnabled() || self.action_owner().is_none() {
            return;
        }
        let next = if self.ivars().open_panel.get() == Some(kind) {
            None
        } else {
            Some(kind)
        };
        self.show_filter_panel(next);
    }

    fn show_filter_panel(&self, kind: Option<FilterPanelKind>) {
        self.set_filter_panel(kind, true);
    }

    fn set_filter_panel(&self, kind: Option<FilterPanelKind>, restore_focus: bool) {
        let previous = self.ivars().open_panel.get();
        if previous == kind {
            return;
        }
        let controls = self.controls();
        let had_panel_focus = previous.is_some() && self.panel_has_focus();
        let restore_target: Option<&NSView> = match previous {
            Some(FilterPanelKind::Application) => Some(&controls.application_filter),
            Some(FilterPanelKind::Delivery) => Some(&controls.delivery_filter),
            None => None,
        };
        if previous.is_none() && kind.is_some() {
            let return_focus = self
                .focused_page_view()
                .map(|view| Weak::from_retained(&view));
            *self.ivars().panel_return_focus.borrow_mut() = return_focus;
        }
        self.ivars().open_panel.set(kind);
        let application_open = kind == Some(FilterPanelKind::Application);
        let delivery_open = kind == Some(FilterPanelKind::Delivery);
        if !application_open {
            self.restore_application_key_loop();
        }
        controls.application_filter.set_open(application_open);
        controls.delivery_filter.set_open(delivery_open);
        controls
            .application_filter
            .setAccessibilityExpanded(application_open);
        controls
            .delivery_filter
            .setAccessibilityExpanded(delivery_open);
        set_chevron(&controls.application_filter_chevron, application_open);
        set_chevron(&controls.delivery_filter_chevron, delivery_open);
        controls.panel.setHidden(kind.is_none());
        if kind.is_some() {
            controls
                .panel
                .setAccessibilityLabel(Some(if application_open {
                    ns_string!("筛选应用")
                } else {
                    ns_string!("筛选投递状态")
                }));
            if !application_open && controls.panel_search.currentEditor().is_some() {
                controls.panel_search.abortEditing();
            }
            if application_open {
                controls.panel_search.setStringValue(ns_string!(""));
                self.refresh_application_metadata();
            }
            controls.panel_search.setHidden(!application_open);
            controls.application_scroll.setHidden(!application_open);
            controls.delivery_scroll.setHidden(!delivery_open);
            controls.panel_empty.setHidden(true);
            self.refresh_panel_rows();
            self.install_panel_monitor();
            if application_open {
                self.wire_application_key_loop();
            }
            match kind {
                Some(FilterPanelKind::Application) => self.focus_panel_search(),
                Some(FilterPanelKind::Delivery) => {
                    let index = self.selected_delivery_index();
                    self.focus_delivery_row(index);
                }
                None => {}
            }
        } else {
            self.remove_panel_monitor();
            if controls.panel_search.currentEditor().is_some() {
                controls.panel_search.abortEditing();
            }
            let return_focus = self
                .ivars()
                .panel_return_focus
                .borrow_mut()
                .take()
                .and_then(|view| view.load());
            let restored = restore_focus
                && had_panel_focus
                && return_focus.is_some_and(|view| {
                    !view.isHiddenOrHasHiddenAncestor()
                        && self
                            .window()
                            .is_some_and(|window| window.makeFirstResponder(Some(&*view)))
                });
            if !restored
                && restore_focus
                && had_panel_focus
                && let Some(target) = restore_target
            {
                self.focus(target);
            }
        }
    }

    fn focused_page_view(&self) -> Option<Retained<NSView>> {
        let controls = self.controls();
        if controls.search.currentEditor().is_some() {
            let view: &NSView = &controls.search;
            return Some(view.retain());
        }
        if controls.panel_search.currentEditor().is_some() {
            let view: &NSView = &controls.panel_search;
            return Some(view.retain());
        }
        let window = self.window()?;
        let responder = window.firstResponder()?;
        responder.downcast::<NSView>().ok()
    }

    fn wire_application_key_loop(&self) {
        let controls = self.controls();
        let original_next = if self.ivars().application_key_loop_wired.get() {
            self.ivars().panel_key_next.borrow().clone()
        } else {
            let next = unsafe { controls.panel_search.nextKeyView() };
            *self.ivars().panel_key_next.borrow_mut() = next.clone();
            self.ivars().application_key_loop_wired.set(true);
            next
        };
        let rows = self.ivars().application_rows.borrow();
        let Some(first) = rows.first() else {
            return;
        };
        unsafe {
            controls.panel_search.setNextKeyView(Some(&*first.button));
        }
        for pair in rows.windows(2) {
            let from: &NSView = &pair[0].button;
            let to: &NSView = &pair[1].button;
            unsafe { from.setNextKeyView(Some(to)) };
        }
        if let Some(last) = rows.last() {
            let from: &NSView = &last.button;
            unsafe { from.setNextKeyView(original_next.as_deref()) };
        }
    }

    fn restore_application_key_loop(&self) {
        if !self.ivars().application_key_loop_wired.replace(false) {
            return;
        }
        let controls = self.controls();
        let next = self.ivars().panel_key_next.borrow_mut().take();
        unsafe {
            controls.panel_search.setNextKeyView(next.as_deref());
        }
    }

    fn panel_has_focus(&self) -> bool {
        let controls = self.controls();
        let search: &NSView = &controls.panel_search;
        if controls.panel_search.currentEditor().is_some() || self.has_focus(search) {
            return true;
        }
        if self.ivars().application_rows.borrow().iter().any(|row| {
            let view: &NSView = &row.button;
            self.has_focus(view)
        }) {
            return true;
        }
        controls.delivery_rows.iter().any(|row| {
            let view: &NSView = &row.button;
            self.has_focus(view)
        })
    }

    fn panel_search_has_focus(&self) -> bool {
        let search = &self.controls().panel_search;
        let view: &NSView = search;
        search.currentEditor().is_some() || self.has_focus(view)
    }

    fn focus_panel_search(&self) {
        let controls = self.controls();
        // Re-making the actively edited field first responder selects its
        // whole query; keep the existing field editor untouched.
        if controls.panel_search.currentEditor().is_some() {
            return;
        }
        if let Some(window) = self.window() {
            window.makeFirstResponder(Some(&*controls.panel_search));
        }
    }

    fn selected_delivery_index(&self) -> usize {
        let current = self.ivars().delivery_choice.get();
        DELIVERY_FILTERS
            .iter()
            .position(|(filter, _)| *filter == current)
            .unwrap_or(0)
    }

    fn focus_delivery_row(&self, index: usize) {
        let controls = self.controls();
        if let Some(row) = controls.delivery_rows.get(index) {
            let view: &NSView = &row.button;
            self.focus(view);
        }
    }

    fn focused_application_index(&self) -> Option<usize> {
        self.ivars()
            .application_rows
            .borrow()
            .iter()
            .position(|row| {
                let view: &NSView = &row.button;
                self.has_focus(view)
            })
    }

    fn focused_delivery_index(&self) -> Option<usize> {
        self.controls().delivery_rows.iter().position(|row| {
            let view: &NSView = &row.button;
            self.has_focus(view)
        })
    }

    fn visible_application_indices(&self) -> Vec<usize> {
        self.ivars()
            .application_rows
            .borrow()
            .iter()
            .enumerate()
            .filter_map(|(index, row)| (!row.button.isHidden()).then_some(index))
            .collect()
    }

    fn focus_application_row(&self, index: usize) {
        let button = self
            .ivars()
            .application_rows
            .borrow()
            .get(index)
            .map(|row| row.button.clone());
        if let Some(button) = button {
            let view: &NSView = &button;
            self.focus(view);
        }
    }

    fn move_panel_focus(&self, direction: i32) -> bool {
        let Some(kind) = self.ivars().open_panel.get() else {
            return false;
        };
        match kind {
            FilterPanelKind::Application => {
                let visible = self.visible_application_indices();
                if visible.is_empty() {
                    return true;
                }
                if let Some(current) = self.focused_application_index() {
                    let position = visible
                        .iter()
                        .position(|index| *index == current)
                        .unwrap_or(0);
                    if direction < 0 {
                        if position == 0 {
                            self.focus_panel_search();
                        } else {
                            self.focus_application_row(visible[position - 1]);
                        }
                    } else if position + 1 < visible.len() {
                        self.focus_application_row(visible[position + 1]);
                    }
                } else if self.panel_search_has_focus() {
                    let selected = self.ivars().application_choice.borrow().clone();
                    let target = if direction > 0 {
                        visible
                            .iter()
                            .copied()
                            .find(|index| {
                                self.ivars()
                                    .application_options
                                    .borrow()
                                    .get(*index)
                                    .is_some_and(|option| option.choice == selected)
                            })
                            .unwrap_or(visible[0])
                    } else {
                        *visible.last().unwrap_or(&visible[0])
                    };
                    self.focus_application_row(target);
                } else {
                    self.focus_panel_search();
                }
                true
            }
            FilterPanelKind::Delivery => {
                let current = self
                    .focused_delivery_index()
                    .unwrap_or_else(|| self.selected_delivery_index());
                let next = if direction < 0 {
                    current.saturating_sub(1)
                } else {
                    (current + 1).min(DELIVERY_FILTERS.len() - 1)
                };
                self.focus_delivery_row(next);
                true
            }
        }
    }

    fn activate_focused_panel_row(&self) -> bool {
        let Some(kind) = self.ivars().open_panel.get() else {
            return false;
        };
        match kind {
            FilterPanelKind::Application => {
                if let Some(index) = self.focused_application_index() {
                    let choice = self
                        .ivars()
                        .application_options
                        .borrow()
                        .get(index)
                        .map(|option| option.choice.clone());
                    if let Some(choice) = choice {
                        self.select_application(choice);
                    }
                    return true;
                }
                if self.panel_search_has_focus() {
                    let visible = self.visible_application_indices();
                    let selected = self.ivars().application_choice.borrow().clone();
                    let choice = {
                        let options = self.ivars().application_options.borrow();
                        visible
                            .iter()
                            .find(|index| {
                                options
                                    .get(**index)
                                    .is_some_and(|option| option.choice == selected)
                            })
                            .or_else(|| visible.first())
                            .and_then(|index| {
                                options.get(*index).map(|option| option.choice.clone())
                            })
                    };
                    if let Some(choice) = choice {
                        self.select_application(choice);
                    }
                }
                true
            }
            FilterPanelKind::Delivery => {
                if let Some(index) = self.focused_delivery_index() {
                    let filter = DELIVERY_FILTERS.get(index).map(|(filter, _)| *filter);
                    if let Some(filter) = filter {
                        self.select_delivery(filter);
                    }
                }
                true
            }
        }
    }

    fn handle_panel_key_event(&self, event: &NSEvent) -> bool {
        if self.ivars().open_panel.get().is_none() {
            return false;
        }
        let modifiers = event.modifierFlags();
        if modifiers.intersects(
            NSEventModifierFlags::Command
                | NSEventModifierFlags::Control
                | NSEventModifierFlags::Option,
        ) {
            return false;
        }
        match event.keyCode() {
            KEY_CODE_ESCAPE => {
                self.show_filter_panel(None);
                true
            }
            KEY_CODE_UP => self.move_panel_focus(-1),
            KEY_CODE_DOWN => self.move_panel_focus(1),
            KEY_CODE_RETURN | KEY_CODE_KEYPAD_ENTER => self.activate_focused_panel_row(),
            _ => false,
        }
    }

    fn handle_panel_command(
        &self,
        control: &NSControl,
        command_selector: objc2::runtime::Sel,
    ) -> bool {
        let controls = self.controls();
        let search: &NSControl = &controls.panel_search;
        if !std::ptr::eq(search, control)
            || self.ivars().open_panel.get() != Some(FilterPanelKind::Application)
        {
            return false;
        }
        if command_selector == sel!(moveDown:) {
            return self.move_panel_focus(1);
        }
        if command_selector == sel!(moveUp:) {
            return self.move_panel_focus(-1);
        }
        if command_selector == sel!(insertNewline:)
            || command_selector == sel!(insertNewlineIgnoringFieldEditor:)
        {
            return self.activate_focused_panel_row();
        }
        if command_selector == sel!(cancelOperation:) {
            self.show_filter_panel(None);
            return true;
        }
        false
    }

    fn install_panel_monitor(&self) {
        if self.ivars().panel_monitor.borrow().is_some() {
            return;
        }
        let weak = Weak::from_retained(&self.retain());
        let handler = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
            if let Some(page) = weak.load() {
                page.handle_panel_mouse_down(unsafe { event.as_ref() });
            }
            event.as_ptr()
        });
        let mask =
            NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::OtherMouseDown;
        if let Some(monitor) =
            unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &handler) }
        {
            *self.ivars().panel_monitor.borrow_mut() = Some(monitor);
        }
    }

    fn remove_panel_monitor(&self) {
        if let Some(monitor) = self.ivars().panel_monitor.borrow_mut().take() {
            unsafe { NSEvent::removeMonitor(&monitor) };
        }
    }

    fn handle_panel_mouse_down(&self, event: &NSEvent) {
        if self.ivars().open_panel.get().is_none() {
            return;
        }
        let Some(window) = self.window() else {
            return;
        };
        if event.windowNumber() != window.windowNumber() {
            return;
        }
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        let controls = self.controls();
        if point_in_rect(point, controls.panel.frame())
            || point_in_rect(point, controls.application_filter.frame())
            || point_in_rect(point, controls.delivery_filter.frame())
        {
            return;
        }
        self.set_filter_panel(None, false);
    }

    fn refresh_panel_rows(&self) {
        self.layout_panel_rows(true);
    }

    fn layout_panel_rows(&self, reset_scroll: bool) {
        let Some(kind) = self.ivars().open_panel.get() else {
            return;
        };
        self.layout_filter_panel();
        let controls = self.controls();
        let (scroll, document_height) = match kind {
            FilterPanelKind::Application => (
                &controls.application_scroll,
                controls.application_document.frame().size.height,
            ),
            FilterPanelKind::Delivery => (
                &controls.delivery_scroll,
                DELIVERY_FILTERS.len() as f64 * DELIVERY_OPTION_PITCH,
            ),
        };
        let clip = scroll.contentView();
        let origin = clip.bounds().origin;
        let max_y = (document_height - clip.bounds().size.height).max(0.);
        let target_y = if reset_scroll {
            0.
        } else {
            origin.y.clamp(0., max_y)
        };
        if reset_scroll || (target_y - origin.y).abs() > 0.01 {
            clip.scrollToPoint(NSPoint::new(origin.x, target_y));
        }
        scroll.reflectScrolledClipView(&clip);
        if !reset_scroll {
            self.keep_selected_panel_row_visible(kind);
        }
    }

    fn keep_selected_panel_row_visible(&self, kind: FilterPanelKind) {
        let controls = self.controls();
        let (scroll, button) = match kind {
            FilterPanelKind::Application => {
                let choice = self.ivars().application_choice.borrow().clone();
                let index = self
                    .ivars()
                    .application_options
                    .borrow()
                    .iter()
                    .position(|option| option.choice == choice);
                let button = index.and_then(|index| {
                    self.ivars()
                        .application_rows
                        .borrow()
                        .get(index)
                        .map(|row| row.button.clone())
                });
                (&controls.application_scroll, button)
            }
            FilterPanelKind::Delivery => (
                &controls.delivery_scroll,
                Some(
                    controls.delivery_rows[self.selected_delivery_index()]
                        .button
                        .clone(),
                ),
            ),
        };
        let Some(button) = button.filter(|button| !button.isHidden()) else {
            return;
        };
        let clip = scroll.contentView();
        let visible = clip.bounds();
        let frame = button.frame();
        let intersects = frame.max().y > visible.min().y && frame.min().y < visible.max().y;
        let contained = frame.min().y >= visible.min().y && frame.max().y <= visible.max().y;
        if intersects && !contained {
            let button: &NSView = &button;
            button.scrollRectToVisible(frame);
            scroll.reflectScrolledClipView(&clip);
        }
    }

    fn layout_filter_panel(&self) {
        let Some(kind) = self.ivars().open_panel.get() else {
            return;
        };
        let controls = self.controls();
        let page = self.bounds().size;
        let width = PANEL_WIDTH.min((page.width - 2. * PAGE_MARGIN).max(160.));
        let top = page.height - PANEL_TOP_INSET;
        let max_height = (top - PANEL_BOTTOM_MARGIN).max(120.);
        let list_x = PANEL_PADDING - 2.;
        let list_width = width - 2. * list_x;
        let (list_height_desired, chrome_height, visible) = match kind {
            FilterPanelKind::Application => {
                let visible = self.layout_application_rows(list_width);
                let list_height = if visible == 0 {
                    PANEL_EMPTY_HEIGHT
                } else {
                    (visible as f64 * APPLICATION_OPTION_PITCH)
                        .min(APPLICATION_VISIBLE_ROWS as f64 * APPLICATION_OPTION_PITCH)
                };
                (list_height, PANEL_CHROME_HEIGHT, visible)
            }
            FilterPanelKind::Delivery => (
                DELIVERY_FILTERS.len() as f64 * DELIVERY_OPTION_PITCH,
                2. * PANEL_PADDING,
                DELIVERY_FILTERS.len(),
            ),
        };
        let panel_height = (chrome_height + list_height_desired).min(max_height);
        let list_height = (panel_height - chrome_height).max(1.);
        let anchor_right = match kind {
            FilterPanelKind::Application => controls.application_filter.frame().max().x,
            FilterPanelKind::Delivery => controls.delivery_filter.frame().max().x,
        };
        let max_x = (page.width - PAGE_MARGIN - width).max(PAGE_MARGIN);
        let x = (anchor_right - width).clamp(PAGE_MARGIN, max_x);
        let panel_frame = rect(x, top - panel_height, width, panel_height);
        if controls.panel.frame() != panel_frame {
            controls.panel.setFrame(panel_frame);
        }
        let search_frame = rect(
            PANEL_SEARCH_PADDING,
            panel_height - PANEL_SEARCH_PADDING - PANEL_SEARCH_HEIGHT,
            width - 2. * PANEL_SEARCH_PADDING,
            PANEL_SEARCH_HEIGHT,
        );
        if controls.panel_search.frame() != search_frame {
            controls.panel_search.setFrame(search_frame);
        }
        let list_frame = rect(list_x, PANEL_PADDING, list_width, list_height);
        let empty_frame = rect(
            list_x + 6.,
            PANEL_PADDING + (list_height - 22.).max(0.) / 2.,
            (list_width - 12.).max(1.),
            22.,
        );
        if controls.panel_empty.frame() != empty_frame {
            controls.panel_empty.setFrame(empty_frame);
        }
        match kind {
            FilterPanelKind::Application => {
                if controls.application_scroll.frame() != list_frame {
                    controls.application_scroll.setFrame(list_frame);
                }
                controls.panel_empty.setHidden(visible != 0);
            }
            FilterPanelKind::Delivery => {
                if controls.delivery_scroll.frame() != list_frame {
                    controls.delivery_scroll.setFrame(list_frame);
                }
                controls.panel_empty.setHidden(true);
            }
        }
    }

    fn layout_application_rows(&self, row_width: f64) -> usize {
        let controls = self.controls();
        let query = controls.panel_search.stringValue().to_string();
        let options = self.ivars().application_options.borrow();
        let rows = self.ivars().application_rows.borrow();
        let mut visible = 0usize;
        for (index, row) in rows.iter().enumerate() {
            let matches = options.get(index).is_some_and(|option| {
                application_search_matches(&query, &option.title, option.subtitle.as_deref())
            });
            row.button.setHidden(!matches);
            if matches {
                let frame = rect(
                    0.,
                    visible as f64 * APPLICATION_OPTION_PITCH,
                    row_width,
                    APPLICATION_OPTION_HEIGHT,
                );
                if row.button.frame() != frame {
                    row.button.setFrame(frame);
                }
                visible += 1;
            }
        }
        let document = rect(
            0.,
            0.,
            row_width,
            (visible as f64 * APPLICATION_OPTION_PITCH).max(1.),
        );
        if controls.application_document.frame() != document {
            controls.application_document.setFrame(document);
        }
        visible
    }

    fn application_choice_title(&self, choice: &ApplicationChoice) -> String {
        match choice {
            ApplicationChoice::Any => ALL_APPLICATIONS.to_owned(),
            ApplicationChoice::Unknown => UNKNOWN_APPLICATION.to_owned(),
            ApplicationChoice::Bundle(id) => self
                .ivars()
                .application_options
                .borrow()
                .iter()
                .find(|option| option.choice == *choice)
                .map(|option| option.title.clone())
                .unwrap_or_else(|| fallback_application_title(Some(id))),
        }
    }

    fn rebuild_application_rows(&self) {
        let controls = self.controls();
        let mtm = self.mtm();
        let list_x = PANEL_PADDING - 2.;
        let row_width = PANEL_WIDTH - 2. * list_x;
        {
            let mut rows = self.ivars().application_rows.borrow_mut();
            for row in rows.drain(..) {
                row.button.removeFromSuperview();
            }
        }
        let options = self.ivars().application_options.borrow().clone();
        let mut rows = Vec::with_capacity(options.len());
        for (index, option) in options.iter().enumerate() {
            let button =
                OptionRowButton::new(mtm, rect(0., 0., row_width, APPLICATION_OPTION_HEIGHT));
            button.setAlignment(NSTextAlignment::Left);
            unsafe {
                button.setTarget(Some(self));
                button.setAction(Some(sel!(selectWorkbenchApplication:)));
            }
            button.setTag(index as isize);
            button.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
                "voiceport.workbench.history.application-option-{index}"
            ))));
            button.set_key_owner(self);
            let icon_tint = option.icon.is_none().then(NSColor::labelColor);
            let icon = pass_icon(
                &button,
                mtm,
                rect(10., 10., 22., 22.),
                option.icon.as_deref(),
                option.symbols,
                18.,
                icon_tint.as_deref(),
            );
            let title = compact_label(
                &button,
                mtm,
                rect(40., 20., row_width - 118., 16.),
                &NSFont::systemFontOfSize(13.),
                &NSColor::labelColor(),
            );
            title.setStringValue(&NSString::from_str(&option.title));
            let subtitle = compact_label(
                &button,
                mtm,
                rect(40., 5., row_width - 52., 14.),
                &NSFont::systemFontOfSize(10.),
                &NSColor::secondaryLabelColor(),
            );
            if let Some(text) = &option.subtitle {
                subtitle.setStringValue(&NSString::from_str(text));
            } else {
                subtitle.setHidden(true);
            }
            let count = compact_label(
                &button,
                mtm,
                rect(row_width - 78., 20., 44., 15.),
                &NSFont::systemFontOfSize(11.),
                &NSColor::secondaryLabelColor(),
            );
            count.setAlignment(NSTextAlignment::Right);
            count.setStringValue(&NSString::from_str(&option.count.to_string()));
            let check = pass_icon(
                &button,
                mtm,
                rect(row_width - 26., 20., 14., 14.),
                None,
                &["checkmark"],
                12.,
                Some(&NSColor::selectedContentBackgroundColor()),
            );
            check.setHidden(true);
            let label = match &option.subtitle {
                Some(subtitle) => {
                    format!("{}，{}，{} 条", option.title, subtitle, option.count)
                }
                None => format!("{}，{} 条", option.title, option.count),
            };
            button.setAccessibilityLabel(Some(&NSString::from_str(&label)));
            controls.application_document.addSubview(&button);
            rows.push(ApplicationRow {
                button,
                icon,
                title,
                check,
            });
        }
        *self.ivars().application_rows.borrow_mut() = rows;
        let _ = self.layout_application_rows(row_width);
        if self.ivars().open_panel.get() == Some(FilterPanelKind::Application) {
            self.wire_application_key_loop();
        }
    }

    fn sync_filter_chrome(&self) {
        let choice = self.ivars().application_choice.borrow().clone();
        let delivery = self.ivars().delivery_choice.get();
        let page = self.bounds().size;
        let state = FilterChromeState {
            choice: choice.clone(),
            delivery,
            options_generation: self.ivars().options_generation.get(),
            width: page.width,
            height: page.height,
        };
        if self.ivars().filter_chrome_state.borrow().as_ref() == Some(&state) {
            return;
        }
        let controls = self.controls();
        let application_active = choice != ApplicationChoice::Any;
        let delivery_active = delivery.is_some();
        controls.application_filter.set_active(application_active);
        controls.delivery_filter.set_active(delivery_active);
        for (button, (filter, _, _)) in controls.quick_filters.iter().zip(QUICK_FILTERS) {
            let active = delivery == Some(filter);
            button.set_active(active);
            button.setAccessibilitySelected(active);
        }
        let application_title = self.application_choice_title(&choice);
        let delivery_label = delivery
            .and_then(|filter| {
                DELIVERY_FILTERS
                    .iter()
                    .find_map(|(candidate, label)| (*candidate == Some(filter)).then_some(*label))
            })
            .unwrap_or("所有投递状态");
        controls
            .application_filter
            .setAccessibilityHelp(Some(&NSString::from_str(&format!(
                "当前：{application_title}"
            ))));
        controls
            .delivery_filter
            .setAccessibilityHelp(Some(&NSString::from_str(&format!(
                "当前：{delivery_label}"
            ))));
        let old_inset = self.list_top_inset();
        let chip_font = NSFont::systemFontOfSize(12.);
        let mut x = PAGE_MARGIN;
        let chip_y = page.height - CHIP_TOP_INSET - CHIP_HEIGHT;
        if application_active {
            let (text, width) = chip_layout(
                &format!("应用：{application_title}"),
                CHIP_MAX_APPLICATION_WIDTH,
                &chip_font,
            );
            let frame = rect(x, chip_y, width, CHIP_HEIGHT);
            if controls.application_chip.frame() != frame {
                controls.application_chip.setFrame(frame);
            }
            let label_frame = rect(
                10.,
                2.,
                (width - CHIP_HORIZONTAL_PADDING).max(1.),
                CHIP_HEIGHT - 4.,
            );
            if controls.application_chip_label.frame() != label_frame {
                controls.application_chip_label.setFrame(label_frame);
            }
            set_label_text(&controls.application_chip_label, &text);
            controls
                .application_chip
                .setAccessibilityLabel(Some(&NSString::from_str(&format!(
                    "清除应用筛选：{application_title}"
                ))));
            controls.application_chip.setHidden(false);
            x += width + CHIP_GAP;
        } else {
            controls.application_chip.setHidden(true);
        }
        if delivery_active {
            let (text, width) = chip_layout(
                &format!("投递：{delivery_label}"),
                CHIP_MAX_DELIVERY_WIDTH,
                &chip_font,
            );
            let frame = rect(x, chip_y, width, CHIP_HEIGHT);
            if controls.delivery_chip.frame() != frame {
                controls.delivery_chip.setFrame(frame);
            }
            let label_frame = rect(
                10.,
                2.,
                (width - CHIP_HORIZONTAL_PADDING).max(1.),
                CHIP_HEIGHT - 4.,
            );
            if controls.delivery_chip_label.frame() != label_frame {
                controls.delivery_chip_label.setFrame(label_frame);
            }
            set_label_text(&controls.delivery_chip_label, &text);
            controls
                .delivery_chip
                .setAccessibilityLabel(Some(&NSString::from_str(&format!(
                    "清除投递状态筛选：{delivery_label}"
                ))));
            controls.delivery_chip.setHidden(false);
        } else {
            controls.delivery_chip.setHidden(true);
        }
        {
            let options = self.ivars().application_options.borrow();
            for (index, row) in self.ivars().application_rows.borrow().iter().enumerate() {
                let selected = options
                    .get(index)
                    .is_some_and(|option| option.choice == choice);
                set_option_selected(&row.button, &row.check, selected);
            }
        }
        for (index, row) in controls.delivery_rows.iter().enumerate() {
            let selected = DELIVERY_FILTERS[index].0 == delivery;
            set_option_selected(&row.button, &row.check, selected);
        }
        if old_inset != self.list_top_inset() {
            self.layout_rows();
        }
        *self.ivars().filter_chrome_state.borrow_mut() = Some(state);
    }

    fn select_application(&self, choice: ApplicationChoice) {
        let controls = self.controls();
        let had_focus = self.has_focus(&controls.application_filter);
        let changed = *self.ivars().application_choice.borrow() != choice;
        if changed {
            *self.ivars().application_choice.borrow_mut() = choice;
        }
        self.apply_filter_choice(changed);
        if had_focus {
            self.focus(&controls.application_filter);
        }
    }

    fn select_delivery(&self, filter: Option<HistoryDelivery>) {
        let controls = self.controls();
        let had_focus = self.has_focus(&controls.delivery_filter);
        let changed = self.ivars().delivery_choice.get() != filter;
        if changed {
            self.ivars().delivery_choice.set(filter);
        }
        self.apply_filter_choice(changed);
        if had_focus {
            self.focus(&controls.delivery_filter);
        }
    }

    fn apply_filter_choice(&self, changed: bool) {
        if self.ivars().open_panel.get().is_some() {
            self.show_filter_panel(None);
        }
        // Clicking an already-selected push-on/push-off option row flips
        // AppKit's state before the action runs, so refresh row selection even
        // when the filter choice itself did not change.
        *self.ivars().filter_chrome_state.borrow_mut() = None;
        self.sync_filter_chrome();
        if !changed {
            return;
        }
        let Some(owner) = self.action_owner() else {
            return;
        };
        if let Ok(slot) = owner.ivars().controller.try_borrow()
            && let Some(c) = slot.as_ref()
        {
            let iv = self.ivars();
            iv.page.set(0);
            if iv
                .search
                .borrow()
                .as_ref()
                .is_some_and(HistorySearch::failed)
            {
                iv.search.borrow_mut().take();
                iv.rendered.borrow_mut().take();
            }
            self.refresh(c);
            self.scroll_list_to_top();
        }
    }

    fn filter_controls_have_focus(&self) -> bool {
        let controls = self.controls();
        let fixed: [&NSView; 7] = [
            &controls.quick_filters[0],
            &controls.quick_filters[1],
            &controls.application_filter,
            &controls.delivery_filter,
            &controls.application_chip,
            &controls.delivery_chip,
            &controls.panel_search,
        ];
        if controls.panel_search.currentEditor().is_some()
            || fixed.into_iter().any(|view| self.has_focus(view))
        {
            return true;
        }
        if self.ivars().application_rows.borrow().iter().any(|row| {
            let view: &NSView = &row.button;
            self.has_focus(view)
        }) {
            return true;
        }
        controls.delivery_rows.iter().any(|row| {
            let view: &NSView = &row.button;
            self.has_focus(view)
        })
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
            if self.filter_controls_have_focus() {
                self.focus_search_or_window();
            }
        }
        let can_clear = c.can_clear_recent_dictations();
        if !can_clear && self.has_focus(&controls.more) {
            self.focus_search_or_window();
        }
        controls.more.setEnabled(can_clear);
        controls.clear.setEnabled(can_clear);
        for button in &controls.quick_filters {
            button.setEnabled(has_history);
        }
        controls.application_filter.setEnabled(has_history);
        controls.delivery_filter.setEnabled(has_history);
        controls.panel_search.setEnabled(has_history);
        let query = controls.search.stringValue().to_string();
        let iv = self.ivars();
        if iv.applications_revision.get() != Some(c.history_revision()) {
            let (total, applications) = c.history_applications();
            let unchanged = iv
                .applications_signature
                .borrow()
                .as_ref()
                .is_some_and(|signature| signature.matches(total, &applications));
            if !unchanged {
                self.refresh_applications(total, &applications);
            }
            iv.applications_revision.set(Some(c.history_revision()));
        }
        self.sync_filter_chrome();
        let delivery = iv.delivery_choice.get();
        let application = iv.application_choice.borrow().clone();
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
        let filter = match &request.application {
            ApplicationChoice::Any => ApplicationFilter::Any,
            ApplicationChoice::Unknown => ApplicationFilter::Unknown,
            ApplicationChoice::Bundle(id) => ApplicationFilter::Bundle(id.as_str()),
        };
        let delivery = request.delivery;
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
            let ids: Vec<&str> = summaries
                .iter()
                .map(|summary| summary.id.as_str())
                .collect();
            let previews = c.history_previews(&ids, PREVIEW_BYTES);
            let mut contents = iv.row_contents.borrow_mut();
            contents.clear();
            for (index, row) in controls.rows.iter().enumerate() {
                if let Some(summary) = summaries.get(index) {
                    let (date, status) = row_presentation(summary);
                    contents.push(RowContent {
                        preview: preview_text(
                            summary,
                            previews.get(index).and_then(|preview| preview.as_deref()),
                        ),
                        bundle: summary.application_bundle_id.clone(),
                        date_and_status: format!(" · {date} · {status}"),
                    });
                    row.setHidden(false);
                } else {
                    controls.row_previews[index].setStringValue(ns_string!(""));
                    controls.row_metas[index].setStringValue(ns_string!(""));
                    row.setAccessibilityLabel(None);
                    row.setHidden(true);
                }
            }
            drop(contents);
            self.render_row_labels();
            if let Some(id) = focused_id {
                if let Some(index) = summaries.iter().position(|summary| &summary.id == id) {
                    self.focus(&controls.rows[index]);
                } else {
                    self.focus_search_or_window();
                }
            }
            *entries = summaries;
            self.clear_row_hover();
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
                let view: &NSView = row;
                view.setNeedsDisplay(true);
            }
            if row.isAccessibilityExpanded() != selected {
                row.setAccessibilityExpanded(selected);
            }
        }
        let Some(index) = index else {
            selection.take();
            self.hide_detail();
            return;
        };
        // A receipt-only update leaves the visible text, selection and copy feedback intact.
        if controls.detail.isHidden() {
            let entry = &entries[index];
            let mut full_context = format!(
                "{}\n实际来源：{}",
                application_context(entry),
                entry.source.as_deref().unwrap_or("来源未知")
            );
            let attempt = &entry.attempt;
            if let Some(version) = &attempt.app_version {
                full_context.push_str(&format!("\nVoicePort {}", version.as_str()));
                if let Some(build) = attempt.app_build {
                    full_context.push_str(&format!(" · 构建 {build}"));
                }
            }
            if let Some(id) = attempt.trace_id {
                full_context.push_str(&format!("\nTrace ID：{id}"));
            }
            if let Some((session, generation)) = attempt.session.zip(attempt.generation) {
                full_context.push_str(&format!("\n会话 {session} · 尝试 {generation}"));
            }
            let full_context = NSString::from_str(&full_context);
            controls.context.setToolTip(Some(&full_context));
            self.update_context(entry);
            controls.metadata_text.setString(&full_context);
            controls.context.setHidden(false);
            controls.expand.setHidden(false);
            let text = c.read_recent_dictation(&entry.id);
            if let Some(risk) = c.history_write_risk(&entry.id) {
                controls
                    .feedback
                    .setStringValue(&NSString::from_str(risk.caption(false)));
            }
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
            for view in [&controls.text, &controls.metadata_text] {
                let start = NSRange::new(0, 0);
                view.setSelectedRange(start);
                view.scrollRangeToVisible(start);
            }
            controls.copy.setHidden(text.is_none());
            self.layout_rows();
        }
        let can_copy = !controls.copy.isHidden() && !c.busy() && !self.ivars().copy_attempted.get();
        if !can_copy && self.has_focus(&controls.copy) {
            self.focus(&controls.text);
        }
        controls.copy.setEnabled(can_copy);
    }

    fn focus_application_choice(&self, choice: &ApplicationChoice) -> bool {
        let index = self
            .ivars()
            .application_options
            .borrow()
            .iter()
            .position(|option| &option.choice == choice);
        let button = index.and_then(|index| {
            let rows = self.ivars().application_rows.borrow();
            rows.get(index)
                .filter(|row| !row.button.isHidden())
                .map(|row| row.button.clone())
        });
        if let Some(button) = button {
            let view: &NSView = &button;
            self.focus(view);
            true
        } else {
            false
        }
    }

    fn refresh_application_metadata(&self) {
        let Some(owner) = self.ivars().owner.load() else {
            return;
        };
        let snapshot = owner.ivars().controller.try_borrow().ok().and_then(|slot| {
            slot.as_ref().map(|controller| {
                let (total, applications) = controller.history_applications();
                let applications: Vec<(Option<String>, usize)> = applications
                    .into_iter()
                    .map(|(bundle, count)| (bundle.map(str::to_owned), count))
                    .collect();
                (total, applications)
            })
        });
        let Some((total, applications)) = snapshot else {
            return;
        };
        let applications: Vec<(Option<&str>, usize)> = applications
            .iter()
            .map(|(bundle, count)| (bundle.as_deref(), *count))
            .collect();
        self.ivars().application_cache.borrow_mut().clear();
        self.refresh_applications(total, &applications);
        self.render_row_labels();
        self.sync_filter_chrome();
    }

    fn refresh_applications(&self, total: usize, applications: &[(Option<&str>, usize)]) {
        let panel_open = self.ivars().open_panel.get() == Some(FilterPanelKind::Application);
        let focused_search = panel_open && self.panel_search_has_focus();
        let focused_choice = if panel_open {
            self.focused_application_index().and_then(|index| {
                self.ivars()
                    .application_options
                    .borrow()
                    .get(index)
                    .map(|option| option.choice.clone())
            })
        } else {
            None
        };
        let mut options = Vec::with_capacity(applications.len() + 1);
        options.push(ApplicationOption {
            choice: ApplicationChoice::Any,
            title: ALL_APPLICATIONS.to_owned(),
            subtitle: None,
            count: total,
            icon: None,
            symbols: ALL_APPLICATIONS_SYMBOLS,
        });
        for (bundle, count) in applications {
            let (title, subtitle, icon, symbols) = match bundle {
                None => (
                    UNKNOWN_APPLICATION.to_owned(),
                    None,
                    None,
                    UNKNOWN_APPLICATION_SYMBOLS,
                ),
                Some(id) => {
                    let cached = self.ivars().application_cache.borrow().get(*id).cloned();
                    let resolved = cached.unwrap_or_else(|| {
                        let (title, subtitle, icon) = resolve_application(id);
                        let resolved = ResolvedApplication {
                            title,
                            subtitle,
                            icon,
                        };
                        self.ivars()
                            .application_cache
                            .borrow_mut()
                            .insert((*id).to_owned(), resolved.clone());
                        resolved
                    });
                    (
                        resolved.title,
                        resolved.subtitle,
                        resolved.icon,
                        APPLICATION_SYMBOLS,
                    )
                }
            };
            options.push(ApplicationOption {
                choice: ApplicationChoice::from_bundle(*bundle),
                title,
                subtitle,
                count: *count,
                icon,
                symbols,
            });
        }
        let keep = {
            let current = self.ivars().application_choice.borrow().clone();
            if current == ApplicationChoice::Any
                || options.iter().any(|option| option.choice == current)
            {
                current
            } else {
                ApplicationChoice::Any
            }
        };
        *self.ivars().application_choice.borrow_mut() = keep;
        *self.ivars().application_options.borrow_mut() = options;
        *self.ivars().applications_signature.borrow_mut() =
            Some(ApplicationsSignature::new(total, applications));
        self.ivars()
            .options_generation
            .set(self.ivars().options_generation.get().wrapping_add(1));
        self.rebuild_application_rows();
        if self.ivars().open_panel.get() == Some(FilterPanelKind::Application) {
            self.layout_panel_rows(false);
            if focused_search {
                self.focus_panel_search();
            } else if let Some(choice) = focused_choice
                && !self.focus_application_choice(&choice)
            {
                self.focus_panel_search();
            }
        }
    }

    fn reset_filters(&self) {
        self.ivars().page.set(0);
        self.ivars().search.borrow_mut().take();
        self.ivars().rendered.borrow_mut().take();
        self.ivars().applications_revision.set(None);
        *self.ivars().application_choice.borrow_mut() = ApplicationChoice::Any;
        self.ivars().delivery_choice.set(None);
        self.show_filter_panel(None);
        self.remove_panel_monitor();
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
        if controls.panel_search.currentEditor().is_some() {
            controls.panel_search.abortEditing();
            if let Some(window) = self.window() {
                window.makeFirstResponder(None);
            }
        }
        if !controls.panel_search.stringValue().is_empty() {
            controls.panel_search.setStringValue(ns_string!(""));
        }
        self.refresh_applications(0, &[]);
        self.sync_filter_chrome();
        self.scroll_list_to_top();
        self.layout_rows();
    }

    pub(in crate::app) fn clear_display(&self) {
        self.reset_filters();
        let controls = self.controls();
        self.ivars().clear_feedback.borrow_mut().take();
        self.ivars().entries.borrow_mut().clear();
        self.ivars().row_contents.borrow_mut().clear();
        for (index, row) in controls.rows.iter().enumerate() {
            controls.row_previews[index].setStringValue(ns_string!(""));
            controls.row_metas[index].setStringValue(ns_string!(""));
            row.setAccessibilityLabel(None);
            row.setHidden(true);
        }
        self.clear_row_hover();
        controls.more.setEnabled(false);
        controls.clear.setEnabled(false);
        for button in &controls.quick_filters {
            button.setEnabled(false);
        }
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
        if self.has_focus(&controls.text)
            || self.has_focus(&controls.copy)
            || self.has_focus(&controls.expand)
            || self.has_focus(&controls.metadata_text)
        {
            self.focus_search_or_window();
        }
        controls.text.setString(ns_string!(""));
        controls.context.setStringValue(ns_string!(""));
        controls.context.setToolTip(None);
        controls.metadata_text.setString(ns_string!(""));
        controls.expand.setHidden(true);
        controls.detail.setHidden(true);
        self.set_detail_expanded(false);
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
            self.reveal_row(&controls.rows[index]);
        }
    }

    fn reveal_row(&self, row: &NSButton) {
        row.scrollRectToVisible(row.bounds());
        self.sync_scroll_hover();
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
        let (generation, text, risk) = c.recent_dictation_for_copy(selection.as_deref()?)?;
        if self.ivars().copy_attempted.replace(true) {
            return None;
        }
        let copied = copy(&text);
        controls.copy.setEnabled(false);
        let feedback = if copied {
            risk.map_or("已复制", |risk| risk.caption(true))
        } else {
            "未复制，请重新选择后重试"
        };
        controls
            .feedback
            .setStringValue(&NSString::from_str(feedback));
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
            if self.ivars().controls.get().is_some() {
                self.sync_scroll_hover();
            }
        }
    }
}

impl Drop for HistoryPage {
    fn drop(&mut self) {
        self.remove_panel_monitor();
        let Some(controls) = self.ivars().controls.get() else {
            return;
        };
        let clip = controls.list.contentView();
        let observer: &AnyObject = self;
        unsafe {
            NSNotificationCenter::defaultCenter().removeObserver_name_object(
                observer,
                Some(NSViewBoundsDidChangeNotification),
                Some(&*clip),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(text_available: bool) -> RecentDictationMetadata {
        RecentDictationMetadata {
            attempt: Default::default(),
            id: "id".to_owned(),
            created_at_unix_ms: 0,
            text_available,
            delivery: Default::default(),
            method: None,
            failure_stage: None,
            application_bundle_id: None,
            source: None,
        }
    }

    #[test]
    fn application_labels_fall_back_to_bundle_tail_and_hide_duplicate_subtitle() {
        assert_eq!(fallback_application_title(None), "应用未知");
        assert_eq!(
            fallback_application_title(Some("com.stablyai.orca")),
            "orca"
        );
        assert_eq!(fallback_application_title(Some("orca")), "orca");
        assert_eq!(fallback_application_title(Some("com.example.")), "example");
        assert_eq!(application_subtitle(None, "应用未知"), None);
        assert_eq!(
            application_subtitle(Some("com.stablyai.orca"), "orca"),
            Some("com.stablyai.orca".to_owned())
        );
        assert_eq!(application_subtitle(Some("orca"), "orca"), None);
        assert_eq!(
            application_subtitle(Some("com.example.Notes"), "Notes"),
            Some("com.example.Notes".to_owned())
        );
    }

    #[test]
    fn application_search_matches_title_and_bundle_case_insensitively() {
        assert!(application_search_matches(
            "",
            "Notes",
            Some("com.example.Notes")
        ));
        assert!(application_search_matches(
            "  ",
            "Notes",
            Some("com.example.Notes")
        ));
        assert!(application_search_matches(
            "not",
            "Notes",
            Some("com.example.Notes")
        ));
        assert!(application_search_matches("EDITOR", "Editor", None));
        assert!(!application_search_matches("EDITOR", "应用未知", None));
        assert!(application_search_matches(
            "example.notes",
            "Notes",
            Some("com.example.Notes")
        ));
        assert!(!application_search_matches(
            "editor",
            "Notes",
            Some("com.example.Notes")
        ));
        assert!(!application_search_matches("missing", "Notes", None));
    }

    #[test]
    fn preview_text_collapses_whitespace_and_falls_back_when_unavailable() {
        assert_eq!(
            preview_text(&summary(true), Some("  第一行\n\t第二段   尾  ")),
            "第一行 第二段 尾"
        );
        assert_eq!(preview_text(&summary(true), Some(" \n\t ")), "空白正文");
        assert_eq!(preview_text(&summary(true), Some("")), "空白正文");
        assert_eq!(preview_text(&summary(false), Some("")), "旧版未保留正文");
        assert_eq!(preview_text(&summary(true), None), "无法读取正文");
        assert_eq!(preview_text(&summary(false), None), "旧版未保留正文");
    }

    fn font_attrs(font: &NSFont) -> Retained<NSDictionary<NSString, AnyObject>> {
        unsafe { NSDictionary::<NSString, AnyObject>::from_slices(&[NSFontAttributeName], &[font]) }
    }

    #[test]
    fn fit_preview_handles_empty_narrow_and_grapheme_boundaries() {
        let measure = |candidate: &str| candidate.graphemes(true).count() as f64 * 10.;
        assert_eq!(fit_preview_with("", 0., measure), "");
        assert_eq!(fit_preview_with("abc", 30., measure), "abc");
        assert_eq!(fit_preview_with("abc", 0., measure), "…");
        assert_eq!(fit_preview_with("e\u{301}xy", 25., measure), "e\u{301}…");
        assert_eq!(fit_preview_with("👨‍👩‍👧‍👦abc", 25., measure), "👨‍👩‍👧‍👦…");
        assert_eq!(fit_preview_with("👨‍👩‍👧‍👦abc", 15., measure), "…");
    }

    #[test]
    fn fit_preview_measures_with_appkit_font_without_splitting_graphemes() {
        let font = NSFont::systemFontOfSize(13.);
        let attrs = font_attrs(&font);
        assert_eq!(fit_preview("", &font, 0.), "");
        assert_eq!(fit_preview("短", &font, 1000.), "短");
        assert_eq!(fit_preview("很长的一段文字", &font, 0.), "…");
        let combining_width = attributed_width("e\u{301}…", &attrs) + 0.5;
        assert_eq!(
            fit_preview("e\u{301}👨‍👩‍👧‍👦", &font, combining_width),
            "e\u{301}…"
        );
        let family_width = attributed_width("👨‍👩‍👧‍👦…", &attrs) + 0.5;
        assert_eq!(fit_preview("👨‍👩‍👧‍👦abc", &font, family_width), "👨‍👩‍👧‍👦…");
    }

    #[test]
    fn preview_text_collapses_whitespace_before_fitting() {
        let font = NSFont::systemFontOfSize(13.);
        let attrs = font_attrs(&font);
        let collapsed = preview_text(&summary(true), Some("  第一行\n\t第二段   尾  "));
        assert_eq!(collapsed, "第一行 第二段 尾");
        let width = attributed_width("第一行…", &attrs) + 0.5;
        assert_eq!(fit_preview(&collapsed, &font, width), "第一行…");
    }

    #[test]
    fn narrow_detail_leaves_a_visible_row_with_filters_at_minimum_height() {
        let size = NSSize::new(516., 408.);
        let compact = HistoryLayout::new(size, FILTERED_LIST_TOP_INSET, true, false);
        let expanded = HistoryLayout::new(size, FILTERED_LIST_TOP_INSET, true, true);
        assert_eq!(compact.detail.size.height, DETAIL_BODY_HEIGHT);
        assert!(expanded.detail.size.height > compact.detail.size.height);
        assert!(expanded.list.size.height >= ROW_PITCH);
        assert!(expanded.list.min().y >= expanded.copy.max().y + DETAIL_GAP);
        assert!(expanded.metadata.min().y > expanded.detail.max().y);
        assert!(expanded.context.max().x < expanded.feedback.min().x);
    }

    #[test]
    fn split_keeps_list_and_copy_fixed_when_detail_opens_or_expands() {
        for top in [LIST_TOP_INSET, FILTERED_LIST_TOP_INSET] {
            let size = NSSize::new(SPLIT_WIDTH, 408.);
            let empty = HistoryLayout::new(size, top, false, false);
            let selected = HistoryLayout::new(size, top, true, false);
            let expanded = HistoryLayout::new(size, top, true, true);
            assert_eq!(empty.list, selected.list);
            assert_eq!(selected.list, expanded.list);
            assert_eq!(selected.copy, expanded.copy);
            assert_eq!(selected.copy.max().x, size.width - PAGE_MARGIN);
            assert!(selected.list.max().x < selected.detail.min().x);
            assert!(selected.context.min().y > selected.detail.max().y);
            assert!(selected.context.max().y <= selected.copy.min().y);
            assert!(expanded.metadata.min().y > expanded.detail.max().y);
            assert!(expanded.metadata.max().y <= expanded.copy.min().y);
            assert!(expanded.feedback.min().x >= expanded.detail.min().x);
            assert!(expanded.detail.size.height > DETAIL_BODY_HEIGHT);
        }
    }

    #[test]
    fn context_text_truncates_each_header_line_within_compact_height() {
        let font = NSFont::systemFontOfSize(11.);
        let width = 244.;
        let context = context_text(
            &format!("应用：com.example.{}", "LongBundle".repeat(30)),
            &"很长的来源名称".repeat(30),
            &font,
            width,
        );
        let lines: Vec<&str> = context.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|line| line.ends_with('…')), "{context:?}");
        let attrs = font_attrs(&font);
        assert!(
            lines
                .iter()
                .all(|line| attributed_width(line, &attrs) <= width)
        );
    }
}
