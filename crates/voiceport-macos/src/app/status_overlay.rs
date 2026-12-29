//! Non-activating AppKit HUD for the original dictation target.
use crate::{
    controller::Controller,
    delivery::OverlayFocus,
    status_overlay::{CaptureStage, Outcome, Snapshot, Stage, TargetHint, Visibility, Wait},
};
use objc2::{MainThreadOnly, define_class, msg_send, rc::Retained, runtime::Bool};
use objc2_app_kit::*;
use objc2_foundation::{
    MainThreadMarker, NSPoint, NSRect, NSSize, NSString, NSUserDefaults, ns_string,
};

#[cfg(test)]
#[allow(dead_code)] // The opt-in native fixture runs on the OS main thread.
#[path = "status_overlay_fixture.rs"]
pub(super) mod fixture;
use std::time::{Duration, Instant};
use voiceport_control::trace::OverlayHideReason;

const WIDTH: f64 = 334.;
const MIN_WIDTH: f64 = 180.;
const HEIGHT: f64 = 36.;
const EXPANDED_HEIGHT: f64 = HEIGHT + 44.;
const MARGIN: f64 = 14.;
const SLIM_HEIGHT: f64 = 24.;
const MARK_TIME: Duration = Duration::from_secs(2);
const GEOMETRY_INTERVAL: Duration = Duration::from_millis(300);

pub(super) fn enabled() -> bool {
    !NSUserDefaults::standardUserDefaults().boolForKey(ns_string!("hideDictationStatusOverlay"))
}

pub(super) fn set_enabled(enabled: bool) {
    NSUserDefaults::standardUserDefaults()
        .setBool_forKey(!enabled, ns_string!("hideDictationStatusOverlay"));
}

pub(super) fn checked(enabled: bool) -> NSControlStateValue {
    if enabled {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    }
}

#[derive(Default)]
pub(super) struct Overlay {
    generation: Option<u64>,
    visibility: Visibility,
    anchor: Option<Anchor>,
    panel: Option<Panel>,
    marker: Option<Retained<PassivePanel>>,
    marked_at: Option<Instant>,
    notice_pointer: Option<NSPoint>,
    presented: bool,
    expanded: bool,
    edge: EdgeWarning,
}

impl Overlay {
    pub(super) fn preview_offer(&self, c: &Controller) -> Option<(u64, bool)> {
        let snapshot = c.overlay_snapshot();
        self.offer(snapshot, enabled() && c.overlay_preview(snapshot).is_some())
    }

    fn offer(&self, snapshot: Snapshot, supported: bool) -> Option<(u64, bool)> {
        if !supported
            || !self.presented
            || self.generation != Some(snapshot.generation)
            || !snapshot.display_stage().is_some_and(Stage::shows_level)
            || snapshot.focus_guard
        {
            return None;
        }
        Some((snapshot.generation, self.expanded))
    }

    pub(super) fn toggle_preview(&mut self, c: &Controller, generation: u64) {
        self.toggle_offer(self.preview_offer(c), generation);
    }

    fn toggle_offer(&mut self, offer: Option<(u64, bool)>, generation: u64) {
        if offer.is_some_and(|(current, _)| current == generation) {
            self.expanded = !self.expanded;
        }
    }

    pub(super) fn refresh(&mut self, mtm: MainThreadMarker, c: &Controller, enabled: bool) {
        let snapshot = c.overlay_snapshot();
        if let Some(reason) = self.update_with_motion(
            mtm,
            snapshot,
            c.overlay_preview(snapshot),
            enabled,
            || c.capture_level(),
            || NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion(),
        ) {
            c.trace_overlay_hidden(reason);
        }
    }

    fn update_with_motion(
        &mut self,
        mtm: MainThreadMarker,
        snapshot: Snapshot,
        preview: Option<&str>,
        enabled: bool,
        capture_level: impl FnOnce() -> Option<u8>,
        reduce_motion: impl FnOnce() -> bool,
    ) -> Option<OverlayHideReason> {
        if self
            .generation
            .is_some_and(|current| current > snapshot.generation)
        {
            return None;
        }
        if self.generation != Some(snapshot.generation) {
            self.hide();
            self.generation = Some(snapshot.generation);
            self.marked_at = None;
            self.edge = EdgeWarning::default();
            self.notice_pointer = None;
        }
        let Some(stage) = self.visibility.observe(snapshot, enabled) else {
            return self.hide_for(if !enabled {
                OverlayHideReason::Disabled
            } else if snapshot.focus_guard {
                OverlayHideReason::FocusGuard
            } else {
                OverlayHideReason::NoStage
            });
        };
        if snapshot.stage != Some(stage) {
            return None;
        }
        let stage = snapshot.display_stage()?;
        self.expanded &= stage.shows_level() && preview.is_some();
        if snapshot.hint == Some(TargetHint::NoTarget) {
            // A rejected press has no input identity. Choose a display once,
            // without requiring or adopting a replacement foreground app.
            let pointer = *self
                .notice_pointer
                .get_or_insert_with(NSEvent::mouseLocation);
            let frame = panel_frame(&screens(mtm), Bounds::default(), pointer, false);
            return self.present(mtm, frame, snapshot, None, None, None);
        }
        if self.anchor.is_none() {
            let Some(pid) = snapshot.origin_pid else {
                return self.hide_for(OverlayHideReason::FocusUnavailable);
            };
            // Only a confirmed change dismisses this generation. A transient
            // missing foreground observation can recover on the next refresh.
            let Some(app) = NSWorkspace::sharedWorkspace().frontmostApplication() else {
                return self.hide_for(OverlayHideReason::FocusUnavailable);
            };
            if app.processIdentifier() <= 0 {
                return self.hide_for(OverlayHideReason::FocusUnavailable);
            }
            if app.processIdentifier() != pid {
                self.visibility.dismiss();
                return self.hide_for(OverlayHideReason::FocusGuard);
            }
            self.anchor = Some(Anchor::capture(mtm, app, snapshot));
        }
        let marking = snapshot.hint == Some(TargetHint::Field)
            && self
                .marked_at
                .is_none_or(|start| start.elapsed() < MARK_TIME);
        if !self.anchor.as_mut().unwrap().update(mtm, snapshot.focus) {
            self.visibility.dismiss();
            return self.hide_for(OverlayHideReason::FocusGuard);
        }
        let anchor = self.anchor.as_ref().unwrap();
        let screens = screens(mtm);
        let marker = (marking && anchor.matched)
            .then(|| marker_frame(&screens, anchor.bounds.caret, anchor.bounds.field))
            .flatten();
        if let Some(frame) = marker {
            self.marked_at.get_or_insert_with(Instant::now);
            let window = self.marker.get_or_insert_with(|| marker_window(mtm));
            if window.frame() != frame {
                window.setFrame_display_animate(frame, true, false);
            }
            if !window.isVisible() {
                window.orderFrontRegardless();
            }
        } else if let Some(window) = &self.marker
            && window.isVisible()
        {
            window.orderOut(None);
        }
        let bounds = Bounds {
            marker,
            ..anchor.bounds
        };
        let frame = self.edge.frame(
            &screens,
            bounds,
            anchor.mouse_at_start,
            snapshot,
            self.expanded,
            Instant::now(),
        );
        self.expanded &= frame.is_some_and(|frame| frame.size.height == EXPANDED_HEIGHT);
        let name = anchor
            .application
            .localizedName()
            .filter(|name| name.length() > 0);
        let level = visible_level(frame, stage, capture_level, reduce_motion);
        let preview = preview.filter(|_| self.expanded);
        self.present(mtm, frame, snapshot, level, name.as_deref(), preview)
    }

    fn present(
        &mut self,
        mtm: MainThreadMarker,
        frame: Option<NSRect>,
        snapshot: Snapshot,
        level: Option<u8>,
        name: Option<&NSString>,
        preview: Option<&str>,
    ) -> Option<OverlayHideReason> {
        let Some(frame) = frame else {
            if let Some(panel) = &self.panel {
                panel.hide();
            }
            return std::mem::take(&mut self.presented).then_some(OverlayHideReason::NoPlacement);
        };
        let size = frame.size;
        if let Some(panel) = &self.panel
            && panel.window.frame().size != size
        {
            panel.hide();
            self.panel = None;
        }
        self.panel
            .get_or_insert_with(|| Panel::new(mtm, size))
            .show(frame, snapshot, level, name, preview);
        self.presented = true;
        None
    }

    fn hide_for(&mut self, reason: OverlayHideReason) -> Option<OverlayHideReason> {
        let was_presented = self.presented;
        self.hide();
        was_presented.then_some(reason)
    }

    fn hide(&mut self) {
        self.presented = false;
        self.expanded = false;
        self.edge.end();
        self.anchor = None;
        if let Some(marker) = &self.marker
            && marker.isVisible()
        {
            marker.orderOut(None);
        }
        if let Some(panel) = &self.panel {
            panel.hide();
        }
    }

    pub(super) fn close(&mut self) {
        self.visibility.close();
        self.hide();
    }

    #[cfg(any(test, debug_assertions))]
    pub(super) fn fixture_assume_presented(&mut self, snapshot: Snapshot) {
        // Exercise the real refresh-to-hide path without ordering a native window.
        assert!(self.panel.is_none());
        assert!(snapshot.stage.is_some());
        self.generation = Some(snapshot.generation);
        self.presented = true;
    }
}

fn visible_level(
    frame: Option<NSRect>,
    stage: Stage,
    capture_level: impl FnOnce() -> Option<u8>,
    reduce_motion: impl FnOnce() -> bool,
) -> Option<u8> {
    (frame.is_some() && stage.shows_level() && !reduce_motion())
        .then(capture_level)
        .flatten()
}

#[derive(Clone, Copy)]
struct Screen {
    frame: NSRect,
    visible: NSRect,
}

#[derive(Clone, Copy, Default)]
struct Bounds {
    field: Option<NSRect>,
    caret: Option<NSRect>,
    marker: Option<NSRect>,
    window: Option<NSRect>,
}

impl Bounds {
    fn refresh_geometry(
        &mut self,
        geometry: crate::delivery::Geometry,
        convert: impl Fn(core_graphics::geometry::CGRect) -> Option<NSRect>,
    ) -> bool {
        let fresh = self.update_input(
            geometry.field.and_then(&convert),
            geometry.caret.and_then(&convert),
        );
        if let Some(window) = geometry.window.and_then(convert) {
            self.window = Some(window);
        }
        geometry.matched && fresh
    }

    // After the marker expires or AX times out, the last known location
    // remains an exclusion only. Marking requires current geometry.
    fn update_input(&mut self, field: Option<NSRect>, caret: Option<NSRect>) -> bool {
        if field.is_none() && caret.is_none() {
            return false;
        }
        self.field = field;
        self.caret = caret;
        true
    }
}

enum Focus {
    Local {
        window: Option<Retained<NSWindow>>,
        responder: Option<Retained<NSResponder>>,
    },
    External(Option<OverlayFocus>),
}

struct Anchor {
    application: Retained<NSRunningApplication>,
    focus: Focus,
    mouse_at_start: NSPoint,
    last_checked: Option<Instant>,
    bounds: Bounds,
    matched: bool,
}

impl Anchor {
    fn capture(
        mtm: MainThreadMarker,
        application: Retained<NSRunningApplication>,
        snapshot: Snapshot,
    ) -> Self {
        let pid = application.processIdentifier();
        let warning = matches!(
            snapshot.hint,
            Some(TargetHint::Unavailable | TargetHint::Protected | TargetHint::Permission)
        );
        let focus = if pid as u32 == std::process::id() {
            let window = NSApplication::sharedApplication(mtm).keyWindow();
            let responder = window.as_ref().and_then(|window| window.firstResponder());
            Focus::Local { window, responder }
        } else {
            Focus::External(if snapshot.focus.is_some() || warning {
                None
            } else {
                OverlayFocus::capture(pid)
            })
        };
        let mut anchor = Self {
            application,
            focus,
            mouse_at_start: NSEvent::mouseLocation(),
            last_checked: None,
            bounds: Bounds::default(),
            matched: false,
        };
        if warning && snapshot.focus.is_none() && snapshot.hint == Some(TargetHint::Unavailable) {
            anchor.bounds.field =
                OverlayFocus::exclusion(pid).and_then(|field| screen_rect(mtm, field));
        }
        anchor
    }

    fn update(
        &mut self,
        mtm: MainThreadMarker,
        binding: Option<crate::delivery::Geometry>,
    ) -> bool {
        if !self.application.isActive() {
            return false;
        }
        match &self.focus {
            Focus::Local { window, responder } => {
                let current = NSApplication::sharedApplication(mtm).keyWindow();
                if current.as_deref().map(std::ptr::from_ref)
                    != window.as_deref().map(std::ptr::from_ref)
                    || current
                        .as_ref()
                        .and_then(|window| window.firstResponder())
                        .as_deref()
                        .map(std::ptr::from_ref)
                        != responder.as_deref().map(std::ptr::from_ref)
                {
                    return false;
                }
                self.matched = responder.is_some();
                self.bounds = Bounds {
                    field: window.as_ref().and_then(|window| {
                        let view = responder.clone()?.downcast::<NSView>().ok()?;
                        Some(
                            window
                                .convertRectToScreen(view.convertRect_toView(view.bounds(), None)),
                        )
                    }),
                    window: window.as_ref().map(|window| window.frame()),
                    ..Bounds::default()
                };
            }
            Focus::External(focus) => {
                let geometry = if let Some(geometry) = binding {
                    geometry
                } else if let Some(focus) = focus {
                    if self
                        .last_checked
                        .is_some_and(|previous| previous.elapsed() < GEOMETRY_INTERVAL)
                    {
                        return true;
                    }
                    self.last_checked = Some(Instant::now());
                    let Some((field, window)) = focus.observe() else {
                        return false;
                    };
                    crate::delivery::Geometry {
                        field,
                        window,
                        ..Default::default()
                    }
                } else {
                    self.matched = false;
                    return true;
                };
                self.matched = self
                    .bounds
                    .refresh_geometry(geometry, |r| screen_rect(mtm, r));
            }
        }
        self.application.isActive()
    }
}

// AX uses the upper-left of the primary display, AppKit the lower-left.
fn screen_rect(mtm: MainThreadMarker, r: core_graphics::geometry::CGRect) -> Option<NSRect> {
    let primary_top = top(NSScreen::screens(mtm).firstObject()?.frame());
    Some(convert_rect(primary_top, r))
}

fn convert_rect(primary_top: f64, r: core_graphics::geometry::CGRect) -> NSRect {
    rect(
        r.origin.x,
        primary_top - r.origin.y - r.size.height,
        r.size.width,
        r.size.height,
    )
}

fn screens(mtm: MainThreadMarker) -> Vec<Screen> {
    NSScreen::screens(mtm)
        .iter()
        .map(|screen| Screen {
            frame: screen.frame(),
            visible: screen.visibleFrame(),
        })
        .collect()
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

fn right(r: NSRect) -> f64 {
    r.origin.x + r.size.width
}
fn top(r: NSRect) -> f64 {
    r.origin.y + r.size.height
}
fn overlap(a: NSRect, b: NSRect) -> f64 {
    (right(a).min(right(b)) - a.origin.x.max(b.origin.x)).max(0.)
        * (top(a).min(top(b)) - a.origin.y.max(b.origin.y)).max(0.)
}

fn marker_frame(
    screens: &[Screen],
    caret: Option<NSRect>,
    field: Option<NSRect>,
) -> Option<NSRect> {
    // Never aim at a pointer, a window, or an out-of-field AX range.
    let caret = caret.filter(|r| {
        field.is_none_or(|f| {
            (f.origin.x..=right(f)).contains(&r.origin.x)
                && r.origin.y < top(f)
                && top(*r) > f.origin.y
        })
    });
    let target = caret.or(field)?;
    let x = if caret.is_some() {
        target.origin.x
    } else {
        target.origin.x + 12.
    };
    [top(target) + 3., target.origin.y - 13.]
        .into_iter()
        .map(|y| rect(x - 5., y, 10., 10.))
        .find(|frame| screens.iter().any(|s| overlap(*frame, s.visible) == 100.))
}

fn panel_frame(
    screens: &[Screen],
    bounds: Bounds,
    pointer: NSPoint,
    expanded: bool,
) -> Option<NSRect> {
    let visible = target_screen(screens, bounds, pointer)?.visible;
    let avoid = [bounds.field, bounds.caret, bounds.marker].map(|area| area.map(padded));
    let safe = |frame: &NSRect| {
        avoid
            .into_iter()
            .flatten()
            .all(|area| overlap(*frame, area) == 0.)
    };
    // Prefer a centered row even if the optional transcript would collide.
    // Only move off-center when both row heights would cover the input.
    for height in [EXPANDED_HEIGHT, HEIGHT, SLIM_HEIGHT] {
        if height == EXPANDED_HEIGHT && !expanded {
            continue;
        }
        if let Some(frame) = centered(visible, height).filter(safe) {
            return Some(frame);
        }
    }
    for height in [HEIGHT, SLIM_HEIGHT] {
        let Some(mut frame) = centered(visible, height) else {
            continue;
        };
        let margin = top(visible) - top(frame);
        let x = frame.origin.x;
        for y in [frame.origin.y, visible.origin.y + margin] {
            for left in [
                x,
                right(visible) - frame.size.width - margin,
                visible.origin.x + margin,
            ] {
                frame.origin = NSPoint::new(left, y);
                if safe(&frame) {
                    return Some(frame);
                }
            }
        }
    }
    None
}

fn centered(visible: NSRect, height: f64) -> Option<NSRect> {
    let margin = if height == SLIM_HEIGHT { 4. } else { MARGIN };
    let width = (visible.size.width - 2. * margin).min(WIDTH);
    if width < MIN_WIDTH || visible.size.height < height + 2. * margin {
        return None;
    }
    Some(rect(
        visible.origin.x + (visible.size.width - width) / 2.,
        top(visible) - height - margin,
        width,
        height,
    ))
}

#[derive(Default)]
enum EdgeWarning {
    #[default]
    Unused,
    Visible(Instant),
    Ended,
}

impl EdgeWarning {
    fn end(&mut self) {
        if matches!(self, Self::Visible(_)) {
            *self = Self::Ended;
        }
    }

    fn frame(
        &mut self,
        screens: &[Screen],
        bounds: Bounds,
        pointer: NSPoint,
        snapshot: Snapshot,
        expanded: bool,
        now: Instant,
    ) -> Option<NSRect> {
        let normal = panel_frame(screens, bounds, pointer, expanded);
        if normal.is_some()
            || bounds.field.is_none()
            || snapshot.hint != Some(TargetHint::Unavailable)
            || !matches!(
                snapshot.stage,
                Some(
                    Stage::Preparing
                        | Stage::Capture(
                            CaptureStage::Opening
                                | CaptureStage::Starting
                                | CaptureStage::FirstFrame
                                | CaptureStage::Recording
                        )
                )
            )
        {
            self.end();
            return normal;
        }
        match self {
            Self::Ended => return None,
            Self::Visible(start) if now.saturating_duration_since(*start) >= MARK_TIME => {
                self.end();
                return None;
            }
            _ => {}
        }
        // Relax only the field exclusion. The original display, caret and
        // marker stay authoritative, including when the pointer has moved.
        let screen = target_screen(screens, bounds, pointer)?;
        let edge = centered(screen.visible, SLIM_HEIGHT).and_then(|mut frame| {
            let x = frame.origin.x;
            for left in [
                x,
                right(screen.visible) - frame.size.width - 4.,
                screen.visible.origin.x + 4.,
            ] {
                frame.origin.x = left;
                if [bounds.caret, bounds.marker]
                    .into_iter()
                    .flatten()
                    .all(|area| overlap(frame, padded(area)) == 0.)
                {
                    return Some(frame);
                }
            }
            None
        });
        if edge.is_none() {
            self.end();
        } else if matches!(self, Self::Unused) {
            *self = Self::Visible(now);
        }
        edge
    }
}

fn padded(r: NSRect) -> NSRect {
    rect(
        r.origin.x - 8.,
        r.origin.y - 8.,
        r.size.width.max(1.) + 16.,
        r.size.height + 16.,
    )
}

fn target_screen(screens: &[Screen], bounds: Bounds, pointer: NSPoint) -> Option<&Screen> {
    // AX may return a zero-width insertion range without exposing AXSize.
    let caret = bounds
        .caret
        .map(|r| rect(r.origin.x, r.origin.y, r.size.width.max(1.), r.size.height));
    [bounds.field, caret, bounds.marker, bounds.window]
        .into_iter()
        .flatten()
        .find_map(|target| {
            screens
                .iter()
                .filter_map(|screen| {
                    let area = overlap(screen.frame, target);
                    (area > 0.).then_some((screen, area))
                })
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(screen, _)| screen)
        })
        .or_else(|| {
            screens.iter().find(|screen| {
                let s = screen.frame;
                (s.origin.x..right(s)).contains(&pointer.x)
                    && (s.origin.y..top(s)).contains(&pointer.y)
            })
        })
        .or_else(|| screens.first())
}

define_class!(
    #[unsafe(super = NSPanel)]
    #[thread_kind = MainThreadOnly]
    struct PassivePanel;

    impl PassivePanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool { false }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool { false }
    }
);

struct Panel {
    window: Retained<PassivePanel>,
    target: Retained<NSTextField>,
    preview: Option<Retained<NSTextField>>,
    label: Retained<NSTextField>,
    icon: Retained<NSImageView>,
    bars: [Retained<NSBox>; 4],
    last: Option<(Stage, Option<u8>, Option<Wait>)>,
}

fn passive_window(mtm: MainThreadMarker, frame: NSRect) -> Retained<PassivePanel> {
    let window: Retained<PassivePanel> = unsafe {
        msg_send![super(PassivePanel::alloc(mtm).set_ivars(())),
                initWithContentRect: frame,
                styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                backing: NSBackingStoreType::Buffered,
                defer: false]
    };
    // The Rust Retained is the sole owner of the panel's lifetime.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setHidesOnDeactivate(false);
    window.setExcludedFromWindowsMenu(true);
    window.setIgnoresMouseEvents(true);
    window.setLevel(NSFloatingWindowLevel);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::MoveToActiveSpace
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    window.setAnimationBehavior(NSWindowAnimationBehavior::None);
    window.setOpaque(false);
    window.setBackgroundColor(Some(&NSColor::clearColor()));
    window.setHasShadow(true);
    window
}

fn marker_window(mtm: MainThreadMarker) -> Retained<PassivePanel> {
    let frame = rect(0., 0., 10., 10.);
    let window = passive_window(mtm, frame);
    let dot = NSBox::initWithFrame(NSBox::alloc(mtm), frame);
    dot.setBoxType(NSBoxType::Custom);
    dot.setTitlePosition(NSTitlePosition::NoTitle);
    dot.setCornerRadius(5.);
    dot.setBorderWidth(1.5);
    dot.setBorderColor(&NSColor::whiteColor());
    dot.setFillColor(&NSColor::systemBlueColor());
    dot.setAccessibilityElement(false);
    window.setContentView(Some(&dot));
    window
}

impl Panel {
    fn new(mtm: MainThreadMarker, size: NSSize) -> Self {
        let frame = NSRect::new(NSPoint::ZERO, size);
        let window = passive_window(mtm, frame);
        let offset = size.height - (HEIGHT + size.height.min(HEIGHT)) / 2.;
        let radius = 12.;
        let content = super::material::backdrop(mtm, frame, NSVisualEffectMaterial::HUDWindow);
        content.setState(NSVisualEffectState::Active);
        let draw_mask = block2::RcBlock::new(move |bounds| {
            NSColor::blackColor().setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, radius, radius).fill();
            Bool::YES
        });
        let mask = NSImage::imageWithSize_flipped_drawingHandler(frame.size, false, &draw_mask);
        content.setMaskImage(Some(&mask));

        let card = NSBox::initWithFrame(NSBox::alloc(mtm), frame);
        card.setBoxType(NSBoxType::Custom);
        card.setTitlePosition(NSTitlePosition::NoTitle);
        card.setBorderWidth(0.5);
        card.setBorderColor(&NSColor::separatorColor());
        card.setCornerRadius(radius);
        card.setFillColor(&super::material::floating_fill());
        card.setAccessibilityElement(false);
        content.addSubview(&card);
        let target = NSTextField::labelWithString(ns_string!(""), mtm);
        target.setFont(Some(&NSFont::systemFontOfSize(12.)));
        target.setTextColor(Some(&NSColor::secondaryLabelColor()));
        target.setMaximumNumberOfLines(1);
        target.setUsesSingleLineMode(true);
        target.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        target.setAccessibilityElement(true);
        content.addSubview(&target);
        let preview = (size.height == EXPANDED_HEIGHT).then(|| {
            window.setSharingType(NSWindowSharingType::None);
            let field = NSTextField::labelWithString(ns_string!(""), mtm);
            field.setFrame(rect(12., 6., size.width - 24., 36.));
            field.setFont(Some(&NSFont::systemFontOfSize(13.)));
            field.setUsesSingleLineMode(false);
            field.setMaximumNumberOfLines(2);
            field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
            field.setAccessibilityElement(true);
            content.addSubview(&field);
            field
        });
        let icon =
            NSImageView::initWithFrame(NSImageView::alloc(mtm), rect(13., 10. + offset, 16., 16.));
        icon.setAccessibilityElement(false);
        content.addSubview(&icon);
        let label = NSTextField::labelWithString(ns_string!(""), mtm);
        label.setMaximumNumberOfLines(1);
        label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        label.setAccessibilityElement(true);
        content.addSubview(&label);
        let bars = std::array::from_fn(|i| {
            let height = 4. + 3. * i as f64;
            let bar = NSBox::initWithFrame(
                NSBox::alloc(mtm),
                rect(
                    size.width - 38. + 6. * i as f64,
                    offset + (HEIGHT - height) / 2.,
                    3.,
                    height,
                ),
            );
            bar.setBoxType(NSBoxType::Custom);
            bar.setBorderWidth(0.);
            bar.setCornerRadius(1.);
            bar.setFillColor(&NSColor::labelColor());
            bar.setAccessibilityElement(false);
            content.addSubview(&bar);
            bar
        });
        window.setContentView(Some(&content));
        Self {
            window,
            target,
            preview,
            label,
            icon,
            bars,
            last: None,
        }
    }

    fn configure(
        &mut self,
        frame: NSRect,
        stage: Stage,
        level: Option<u8>,
        name: Option<&NSString>,
        wait: Option<Wait>,
    ) {
        let name = name
            .filter(|value| value.length() > 0)
            .unwrap_or(ns_string!("目标未确认"));
        if *self.target.stringValue() != *name {
            self.target.setStringValue(name);
            self.target.setAccessibilityLabel(Some(name));
        }
        if self
            .last
            .is_none_or(|(last, _, previous)| last != stage || previous != wait)
        {
            let (text, icon) = match stage {
                Stage::Preparing => ("正在准备听写", "mic"),
                Stage::StartRejected => ("未开始录音", "exclamationmark.triangle"),
                Stage::Capture(capture) => (
                    capture.title(),
                    match capture {
                        CaptureStage::Opening
                        | CaptureStage::Starting
                        | CaptureStage::FirstFrame => "mic",
                        CaptureStage::Recording | CaptureStage::Resumed => "record.circle.fill",
                        CaptureStage::Recovering => "arrow.clockwise",
                        CaptureStage::Muted
                        | CaptureStage::MuteInterrupted
                        | CaptureStage::Disconnected => "mic.slash",
                        CaptureStage::Finalizing => "stop.circle",
                    },
                ),
                Stage::Transcribing => ("正在识别", "waveform"),
                Stage::Delivering => ("正在写入目标应用", "text.cursor"),
                Stage::Result(outcome) => (
                    outcome.title(),
                    match outcome {
                        Outcome::Written => "checkmark.circle",
                        Outcome::Copy => "doc.on.doc",
                        _ => "exclamationmark.triangle",
                    },
                ),
                Stage::CaptureFailed(stage) => (
                    crate::audio::capture_trace::failure_title(stage),
                    "exclamationmark.triangle",
                ),
            };
            let elapsed = wait.map(Wait::text);
            let text = NSString::from_str(elapsed.as_deref().unwrap_or(text));
            let width = frame.size.width;
            let y = frame.size.height - frame.size.height.min(HEIGHT) / 2. - 9.;
            let end = width - if stage.shows_level() { 42. } else { 12. };
            self.label.setFont(Some(&NSFont::systemFontOfSize(
                if width < 250. || wait.is_some() {
                    11.
                } else {
                    13.
                },
            )));
            self.label.setStringValue(&text);
            self.label.setAccessibilityLabel(Some(&text));
            let limit = end
                - 37.
                - if matches!(
                    stage,
                    Stage::Capture(CaptureStage::Muted | CaptureStage::MuteInterrupted)
                ) {
                    0.
                } else {
                    40.
                };
            if self.label.fittingSize().width > limit
                && let Some(wait) = wait
            {
                // Drop only the elapsed time; preparation and readback are
                // distinct from active delivery. AX keeps the complete label.
                self.label.setStringValue(&NSString::from_str(wait.reason));
            }
            let label_width = (self.label.fittingSize().width.ceil() + 4.).min(limit);
            self.label.setFrame(rect(37., y, label_width, 18.));
            self.target
                .setFrame(rect(37. + label_width, y, end - 37. - label_width, 18.));
            let icon = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str(icon),
                None,
            );
            if let Some(icon) = &icon {
                icon.setTemplate(true);
            }
            self.icon.setImage(icon.as_deref());
            let tint = match stage {
                Stage::Capture(
                    CaptureStage::Recording | CaptureStage::Resumed | CaptureStage::Disconnected,
                ) => NSColor::systemRedColor(),
                Stage::Capture(
                    CaptureStage::Recovering | CaptureStage::Muted | CaptureStage::MuteInterrupted,
                )
                | Stage::Result(
                    Outcome::Partial | Outcome::Submitted | Outcome::Unconfirmed | Outcome::Failed,
                )
                | Stage::CaptureFailed(_)
                | Stage::StartRejected => NSColor::systemOrangeColor(),
                _ => NSColor::secondaryLabelColor(),
            };
            self.icon.setContentTintColor(Some(&tint));
        }
        let level = level.filter(|_| stage.shows_level());
        if self.last != Some((stage, level, wait)) {
            for (i, bar) in self.bars.iter().enumerate() {
                bar.setHidden(level.is_none_or(|level| i >= level as usize));
            }
            self.last = Some((stage, level, wait));
        }
    }

    fn show(
        &mut self,
        frame: NSRect,
        snapshot: Snapshot,
        level: Option<u8>,
        name: Option<&NSString>,
        preview: Option<&str>,
    ) {
        if let Some(stage) = snapshot.display_stage() {
            let guidance = snapshot.hint.and_then(TargetHint::guidance).map(|hint| {
                if let Some(name) = name {
                    NSString::from_str(&format!("{hint} · {name}"))
                } else {
                    NSString::from_str(&format!("{hint} · 目标未确认"))
                }
            });
            self.configure(
                frame,
                stage,
                level,
                guidance.as_deref().or(name),
                snapshot.wait,
            );
            self.set_preview(preview.filter(|_| stage.shows_level()));
        }
        if self.window.frame() != frame {
            self.window.setFrame_display_animate(frame, true, false);
        }
        if !self.window.isVisible() {
            self.window.orderFrontRegardless();
        }
    }

    fn set_preview(&self, text: Option<&str>) {
        if let Some(field) = &self.preview {
            let text = text.map(preview_excerpt).unwrap_or_default();
            let value = NSString::from_str(&text);
            if *field.stringValue() != *value {
                field.setStringValue(&value);
                field.setAccessibilityLabel(Some(&value));
            }
        }
    }

    fn hide(&self) {
        self.set_preview(None);
        if self.window.isVisible() {
            self.window.orderOut(None);
        }
    }
}

// Bound the accessibility value as well as the visible text.
fn preview_excerpt(text: &str) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    let mut clusters = text.trim().graphemes(true);
    let mut tail: Vec<_> = clusters.by_ref().rev().take(80).collect();
    tail.reverse();
    let mut result = if clusters.next().is_some() {
        String::from("…")
    } else {
        String::new()
    };
    for cluster in tail {
        if cluster.chars().any(char::is_control) {
            result.push(' ');
        } else {
            result.push_str(cluster);
        }
    }
    result
}
