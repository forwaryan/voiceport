//! AppKit materials for the floating surfaces and the workbench sidebar.
use block2::RcBlock;
use objc2::{MainThreadOnly, rc::Retained};
use objc2_app_kit::*;
use objc2_foundation::{MainThreadMarker, NSArray, NSRect};
use std::ptr::NonNull;

pub(super) fn backdrop(
    mtm: MainThreadMarker,
    frame: NSRect,
    material: NSVisualEffectMaterial,
) -> Retained<NSVisualEffectView> {
    let view = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), frame);
    view.setMaterial(material);
    view.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    // AppKit resolves the material, including its opaque accessibility variant.
    view.setAccessibilityElement(false);
    view
}

pub(super) fn workbench_base() -> Retained<NSColor> {
    adaptive_color([249, 250, 252], [27, 29, 34], 1.)
}

pub(super) fn floating_fill() -> Retained<NSColor> {
    adaptive_color([248, 250, 253], [30, 33, 40], 0.88)
}

pub(super) fn group_fill() -> Retained<NSColor> {
    adaptive_color([43, 56, 77], [192, 207, 235], 0.08)
}

pub(super) fn adaptive_color(light: [u8; 3], dark: [u8; 3], alpha: f64) -> Retained<NSColor> {
    let names = unsafe { [NSAppearanceNameAqua, NSAppearanceNameDarkAqua] };
    let themes = NSArray::from_slice(&names);
    let resolve = RcBlock::new(move |appearance: NonNull<NSAppearance>| {
        let appearance = unsafe { appearance.as_ref() };
        let is_dark = appearance
            .bestMatchFromAppearancesWithNames(&themes)
            .as_deref()
            == Some(unsafe { NSAppearanceNameDarkAqua });
        let [r, g, b] = if is_dark { dark } else { light };
        let color = NSColor::colorWithSRGBRed_green_blue_alpha(
            f64::from(r) / 255.,
            f64::from(g) / 255.,
            f64::from(b) / 255.,
            alpha,
        );
        NonNull::new(Retained::autorelease_return(color)).expect("NSColor")
    });
    unsafe { NSColor::colorWithName_dynamicProvider(None, &resolve) }
}
