//! Offscreen share checks. Only the modal responses and file choice are simulated.
use super::*;
use std::path::Path;

#[test]
fn preview_fits_each_screen_axis_without_enlarging() {
    let full = NSSize::new(WIDTH + 48., HEIGHT + 180.);
    let native = NSSize::new(WIDTH, HEIGHT);
    assert_eq!(preview_size(NSSize::new(1440., 900.), full), Some(native));
    for visible in [NSSize::new(340., 900.), NSSize::new(1440., 382.)] {
        let size = preview_size(visible, full).unwrap();
        assert_eq!(size, NSSize::new(WIDTH / 2., HEIGHT / 2.));
        assert!(size.width + 48. + 24. <= visible.width);
        assert!(size.height + 180. + 24. <= visible.height);
    }
    assert_eq!(preview_size(NSSize::new(340., 204.), full), None);
}

fn check_layout(alert: &NSAlert, visible: NSRect, scaled: bool) -> Retained<NSImage> {
    let window = alert.window();
    let content = window.contentView().unwrap();
    let preview = alert
        .accessoryView()
        .unwrap()
        .downcast::<NSImageView>()
        .unwrap();
    let buttons = alert.buttons();
    assert_eq!(buttons.count(), 2);
    let cancel = buttons.objectAtIndex(0);
    let export = buttons.objectAtIndex(1);
    assert_eq!(cancel.keyEquivalent().to_string(), "\u{1b}");
    assert_eq!(export.title().to_string(), "导出 PNG…");
    assert_ne!(export.keyEquivalent().to_string(), "\u{1b}");
    let inside = |outer: NSRect, inner: NSRect| {
        assert!(inner.min().x >= outer.min().x && inner.min().y >= outer.min().y);
        assert!(inner.max().x <= outer.max().x && inner.max().y <= outer.max().y);
    };
    inside(visible, window.frame());
    for view in [&*preview as &NSView, &*cancel, &*export] {
        assert!(!view.isHiddenOrHasHiddenAncestor());
        let frame = view.convertRect_toView(view.bounds(), Some(&content));
        inside(content.bounds(), frame);
        assert!(frame.size.width > 0. && frame.size.height > 0.);
    }
    let size = preview.bounds().size;
    assert_eq!(size.width < WIDTH && size.height < HEIGHT, scaled);
    assert!((size.width - size.height * WIDTH / HEIGHT).abs() < 2.);
    assert_eq!(
        preview.imageScaling(),
        NSImageScaling::ScaleProportionallyDown
    );
    assert_eq!(preview.imageAlignment(), NSImageAlignment::AlignCenter);
    preview.image().unwrap()
}

pub(super) fn verify(page: &Page, owner: &Delegate, path: &Path, clear: impl Fn()) {
    let window = page.window().unwrap();
    let table = page.table();
    let small = rect(-800., 32., 600., 420.);
    let large = rect(0., 0., 1440., 900.);
    let no_destination = || panic!("unexpected save panel");
    assert!(window.makeFirstResponder(Some(table)));
    let selected = table.selectedRow();
    page.share_with(
        owner,
        small,
        png,
        |alert| {
            check_layout(alert, small, true);
            window.makeFirstResponder(None);
            NSAlertFirstButtonReturn
        },
        no_destination,
    );
    assert_eq!(
        window.firstResponder().as_deref(),
        Some(table as &NSResponder)
    );
    assert_eq!(table.selectedRow(), selected);
    assert!(!page.ivars().detail.isHidden());

    let esc = ns_string!("\u{1b}");
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown, NSPoint::ZERO, NSEventModifierFlags::empty(), 0., window.windowNumber(), None, esc, esc, false, 53,
    ).unwrap();
    window.sendEvent(&event);
    let chart = &*page.ivars().chart;
    assert!(!chart.isHidden() && page.ivars().detail.isHidden());
    assert_eq!(
        window.firstResponder().as_deref(),
        Some(chart as &NSResponder)
    );
    let selected = chart.ivars().selected.get();
    page.share_with(
        owner,
        large,
        png,
        |alert| {
            check_layout(alert, large, false);
            NSAlertSecondButtonReturn
        },
        || {
            window.makeFirstResponder(None);
            Ok(None)
        },
    );
    assert_eq!(
        window.firstResponder().as_deref(),
        Some(chart as &NSResponder)
    );
    assert_eq!(chart.ivars().selected.get(), selected);
    assert!(!path.exists());

    for (render, title) in [
        (None, "无法生成图片"),
        (Some(NSData::with_bytes(b"broken PNG")), "无法预览图片"),
    ] {
        page.share_with(
            owner,
            small,
            |_| render,
            |alert| {
                assert_eq!(alert.messageText().to_string(), title);
                assert!(
                    alert.informativeText().to_string().contains("重试")
                        || alert.informativeText().to_string().contains("重新打开")
                );
                assert!(alert.accessoryView().is_none());
                assert_eq!(alert.buttons().count(), 1);
                assert_eq!(
                    alert.buttons().objectAtIndex(0).keyEquivalent().to_string(),
                    "\u{1b}"
                );
                NSAlertSecondButtonReturn
            },
            no_destination,
        );
    }

    let mut bytes = Vec::new();
    let mut displayed = None;
    page.share_with(
        owner,
        small,
        |summary| {
            let data = png(summary).unwrap();
            bytes = data.to_vec();
            Some(data)
        },
        |alert| {
            displayed = Some(check_layout(alert, small, true));
            NSAlertSecondButtonReturn
        },
        || Ok(Some(path.to_owned())),
    );
    let saved = std::fs::read(path).unwrap();
    assert_eq!(saved, bytes);
    let data = NSData::with_bytes(&saved);
    let image = NSImage::initWithData(NSImage::alloc(), &data).unwrap();
    assert_eq!(
        displayed.unwrap().TIFFRepresentation().unwrap(),
        image.TIFFRepresentation().unwrap()
    );
    let bitmap = NSBitmapImageRep::initWithData(NSBitmapImageRep::alloc(), &data).unwrap();
    assert_eq!(bitmap.pixelsWide(), WIDTH as isize * 2);
    assert_eq!(bitmap.pixelsHigh(), HEIGHT as isize * 2);
    assert_eq!(
        write_png(path, &data).unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    let mut failed = false;
    page.share_with(
        owner,
        small,
        png,
        |alert| {
            if alert.accessoryView().is_some() {
                return NSAlertSecondButtonReturn;
            }
            assert_eq!(alert.messageText().to_string(), "导出失败");
            failed = true;
            NSAlertFirstButtonReturn
        },
        || Ok(Some(path.to_owned())),
    );
    assert!(failed);
    assert_eq!(std::fs::read(path).unwrap(), saved);

    // Finish a fresh scan before returning from each modal. A current page alone
    // cannot authorize export of the previous revision's image.
    page.share_with(
        owner,
        small,
        png,
        |_| {
            clear();
            NSAlertSecondButtonReturn
        },
        no_destination,
    );
    let stale = path.with_file_name("overview-stale.png");
    page.share_with(
        owner,
        small,
        png,
        |_| NSAlertSecondButtonReturn,
        || {
            clear();
            Ok(Some(stale.clone()))
        },
    );
    assert!(!stale.exists());
}
