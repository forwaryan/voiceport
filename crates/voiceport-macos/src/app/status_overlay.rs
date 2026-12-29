//! Non-interactive AppKit HUD; no text, app name or device metadata crosses into it.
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

const WIDTH: f64 = 180.;
const HEIGHT: f64 = 36.;
const MARGIN: f64 = 14.;
const HINT_WIDTH: f64 = 334.;
const HINT_HEIGHT: f64 = 59.;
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
    edge: EdgeWarning,
    notice_pointer: Option<NSPoint>,
    presented: bool,
}

impl Overlay {
    pub(super) fn refresh(&mut self, mtm: MainThreadMarker, c: &Controller, enabled: bool) {
        if let Some(reason) = self.update_with_motion(
            mtm,
            c.overlay_snapshot(),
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
        if snapshot.hint == Some(TargetHint::NoTarget) {
            // A rejected press has no input identity. Choose a display once,
            // without requiring or adopting a replacement foreground app.
            let pointer = *self
                .notice_pointer
                .get_or_insert_with(NSEvent::mouseLocation);
            let frame = panel_frame(&screens(mtm), Bounds::default(), pointer, snapshot.hint);
            return self.present(mtm, frame, snapshot, None);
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
        let mut hint = snapshot.hint;
        if hint == Some(TargetHint::Field) && !anchor.matched {
            hint = Some(TargetHint::Unconfirmed);
        }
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
            stage,
            hint,
            Instant::now(),
        );
        let level = (frame.is_some() && stage.shows_level() && !reduce_motion())
            .then(capture_level)
            .flatten();
        self.present(mtm, frame, Snapshot { hint, ..snapshot }, level)
    }

    fn present(
        &mut self,
        mtm: MainThreadMarker,
        frame: Option<NSRect>,
        snapshot: Snapshot,
        level: Option<u8>,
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
            .show(frame, snapshot, level);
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

#[cfg(test)]
fn place(screens: &[Screen], bounds: Bounds, pointer: NSPoint) -> Option<NSRect> {
    place_sized(screens, bounds, pointer, NSSize::new(WIDTH, HEIGHT))
}

fn panel_frame(
    screens: &[Screen],
    bounds: Bounds,
    pointer: NSPoint,
    hint: Option<TargetHint>,
) -> Option<NSRect> {
    if hint.is_some_and(TargetHint::pins_top_center) {
        let screen = target_screen(screens, bounds, pointer)?;
        return [
            (HINT_WIDTH, HINT_HEIGHT),
            (HINT_WIDTH, HEIGHT),
            (HINT_WIDTH, SLIM_HEIGHT),
            (WIDTH, HINT_HEIGHT),
        ]
        .into_iter()
        .find_map(|(width, height)| top_center(screen.visible, NSSize::new(width, height)));
    }
    if hint.is_none() {
        return place_sized(screens, bounds, pointer, NSSize::new(WIDTH, HEIGHT));
    }
    // Try a shorter row above a tall field, then a two-line side panel.
    [
        (HINT_WIDTH, HINT_HEIGHT),
        (HINT_WIDTH, HEIGHT),
        (HINT_WIDTH, SLIM_HEIGHT),
        (WIDTH, HINT_HEIGHT),
    ]
    .into_iter()
    .find_map(|(width, height)| place_sized(screens, bounds, pointer, NSSize::new(width, height)))
}

fn top_center(s: NSRect, size: NSSize) -> Option<NSRect> {
    let margin = if size.height == SLIM_HEIGHT {
        4.
    } else {
        MARGIN
    };
    if s.size.width < size.width + 2. * margin || s.size.height < size.height + 2. * margin {
        return None;
    }
    Some(rect(
        s.origin.x + (s.size.width - size.width) / 2.,
        top(s) - size.height - margin,
        size.width,
        size.height,
    ))
}

// At most one continuous edge warning per generation. The ordinary layouts
// always take priority, including after a geometry change or expiry.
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
        stage: Stage,
        hint: Option<TargetHint>,
        now: Instant,
    ) -> Option<NSRect> {
        let normal = panel_frame(screens, bounds, pointer, hint);
        if normal.is_some()
            || bounds.field.is_none()
            || hint != Some(TargetHint::Unavailable)
            || !matches!(
                stage,
                Stage::Preparing
                    | Stage::Capture(
                        CaptureStage::Opening
                            | CaptureStage::Starting
                            | CaptureStage::FirstFrame
                            | CaptureStage::Recording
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
        // Select the same screen before relaxing only the field exclusion.
        let edge = target_screen(screens, bounds, pointer).and_then(|screen| {
            place_on_screen(
                screen.visible,
                Bounds {
                    field: None,
                    ..bounds
                },
                NSSize::new(HINT_WIDTH, SLIM_HEIGHT),
            )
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

fn place_sized(
    screens: &[Screen],
    bounds: Bounds,
    pointer: NSPoint,
    size: NSSize,
) -> Option<NSRect> {
    let screen = target_screen(screens, bounds, pointer)?;
    place_on_screen(screen.visible, bounds, size)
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

fn place_on_screen(s: NSRect, bounds: Bounds, size: NSSize) -> Option<NSRect> {
    let margin = if size.height == SLIM_HEIGHT {
        4.
    } else {
        MARGIN
    };
    if s.size.width < size.width + 2. * margin || s.size.height < size.height + 2. * margin {
        return None;
    }
    let left = s.origin.x + margin;
    let right = right(s) - size.width - margin;
    let center = s.origin.x + (s.size.width - size.width) / 2.;
    let upper = top(s) - size.height - margin;
    let lower = s.origin.y + margin;
    let avoid = [bounds.field, bounds.caret, bounds.marker].map(|area| area.map(padded));
    [
        (center, upper),
        (right, upper),
        (left, upper),
        (center, lower),
        (right, lower),
        (left, lower),
    ]
    .into_iter()
    .map(|(x, y)| rect(x, y, size.width, size.height))
    .find(|candidate| {
        avoid
            .iter()
            .flatten()
            .all(|&area| overlap(*candidate, area) == 0.)
    })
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
    hint: Option<Retained<NSTextField>>,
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
        let compact = size.width == HINT_WIDTH && size.height <= HEIGHT;
        let offset = if compact {
            (size.height - HEIGHT) / 2.
        } else {
            size.height - HEIGHT
        };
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
        let hint = (size.width == HINT_WIDTH || size.height == HINT_HEIGHT).then(|| {
            let hint = NSTextField::labelWithString(ns_string!(""), mtm);
            hint.setFrame(if compact {
                rect(145., 9. + offset, size.width - 185., 18.)
            } else {
                rect(12., 7., size.width - 24., 18.)
            });
            hint.setFont(Some(&NSFont::systemFontOfSize(12.)));
            hint.setAccessibilityElement(true);
            hint.setAccessibilityRole(Some(unsafe { NSAccessibilityStaticTextRole }));
            content.addSubview(&hint);
            hint
        });
        let icon =
            NSImageView::initWithFrame(NSImageView::alloc(mtm), rect(13., 10. + offset, 16., 16.));
        icon.setAccessibilityElement(false);
        content.addSubview(&icon);
        let label = NSTextField::labelWithString(ns_string!(""), mtm);
        label.setFrame(rect(
            37.,
            9. + offset,
            if compact { 106. } else { size.width - 75. },
            18.,
        ));
        label.setFont(Some(&NSFont::systemFontOfSize(13.)));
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
            hint,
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
        hint: Option<TargetHint>,
        wait: Option<Wait>,
    ) {
        if let (Some(label), Some(hint)) = (&self.hint, hint) {
            let text = NSString::from_str(
                if frame.size.height <= HEIGHT || frame.size.width == WIDTH {
                    hint.compact()
                } else {
                    hint.text()
                },
            );
            if *label.stringValue() != *text {
                label.setStringValue(&text);
                label.setAccessibilityLabel(Some(&text));
                let warning = !matches!(
                    hint,
                    TargetHint::Field | TargetHint::Located | TargetHint::PanelOnly
                );
                let font = if warning {
                    NSFont::boldSystemFontOfSize(12.)
                } else {
                    NSFont::systemFontOfSize(12.)
                };
                label.setFont(Some(&font));
            }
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
                        CaptureStage::Disconnected => "mic.slash",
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
            let small = wait.is_some()
                || (stage == Stage::Capture(CaptureStage::FirstFrame)
                    && (frame.size.width == WIDTH || frame.size.height <= HEIGHT));
            if !stage.shows_level() && frame.size.width == WIDTH {
                self.label.setFrame(rect(
                    37.,
                    9. + (frame.size.height - HEIGHT) / 2.,
                    WIDTH - 47.,
                    18.,
                ));
            } else if frame.size.width == WIDTH {
                self.label.setFrame(rect(
                    37.,
                    9. + (frame.size.height - HEIGHT) / 2.,
                    WIDTH - 75.,
                    18.,
                ));
            }
            self.label.setFont(Some(&NSFont::systemFontOfSize(if small {
                11.
            } else {
                13.
            })));
            self.label.setStringValue(&text);
            self.label.setAccessibilityLabel(Some(&text));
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
                Stage::Capture(CaptureStage::Recovering)
                | Stage::Result(Outcome::Partial | Outcome::Unconfirmed | Outcome::Failed)
                | Stage::CaptureFailed(_)
                | Stage::StartRejected => NSColor::systemOrangeColor(),
                _ => NSColor::secondaryLabelColor(),
            };
            self.icon.setContentTintColor(Some(&tint));
        }
        if self.last != Some((stage, level, wait)) {
            for (i, bar) in self.bars.iter().enumerate() {
                bar.setHidden(level.is_none_or(|level| i >= level as usize));
            }
            self.last = Some((stage, level, wait));
        }
    }

    fn show(&mut self, frame: NSRect, snapshot: Snapshot, level: Option<u8>) {
        if let Some(stage) = snapshot.stage {
            self.configure(frame, stage, level, snapshot.hint, snapshot.wait);
        }
        if self.window.frame() != frame {
            self.window.setFrame_display_animate(frame, true, false);
        }
        if !self.window.isVisible() {
            self.window.orderFrontRegardless();
        }
    }

    fn hide(&self) {
        if self.window.isVisible() {
            self.window.orderOut(None);
        }
    }
}
