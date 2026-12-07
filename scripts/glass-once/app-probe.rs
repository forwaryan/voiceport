use super::*;
use block2::RcBlock;
use objc2_foundation::{NSDate, NSRunLoop};
use std::{ffi::CString, os::unix::ffi::OsStrExt, path::Path, time::{Duration, Instant}};

unsafe extern "C" {
    fn voiceport_capture_window(window_id: u32, backdrop_id: u32, path: *const std::ffi::c_char) -> i32;
    fn voiceport_front_of(target: u32, backdrop: u32) -> i32;
}

pub(super) fn pump() {
    NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.3));
}

fn id(window: &NSWindow) -> u32 {
    u32::try_from(window.windowNumber()).ok().filter(|n| *n != 0).expect("window server ID")
}

pub(super) fn capture(window: &NSWindow, output: &Path, name: &str) {
    capture_frame(window, None, output, name);
}

fn capture_frame(window: &NSWindow, backing: Option<&NSWindow>, output: &Path, name: &str) {
    assert!(window.isVisible(), "{name} window is invisible");
    let scale = window.backingScaleFactor();
    let frame = window.frame();
    let window_id = id(window);
    let image = output.join(format!("{name}.png"));
    let path = CString::new(image.as_os_str().as_bytes()).unwrap();
    let code = unsafe { voiceport_capture_window(window_id, backing.map_or(0, id), path.as_ptr()) };
    println!("{name} window_id={window_id} frame={frame:?} scale={scale} capture_exit={code}");
    assert_eq!(code, 0, "capture {name}");
}

fn synthetic_window(mtm: MainThreadMarker, frame: NSRect, style: NSWindowStyleMask) -> Retained<NSWindow> {
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm), frame, style, NSBackingStoreType::Buffered, false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window
}

fn foreground(app: &NSApplication, window: &NSWindow, backing: &NSWindow) -> bool {
    window.isVisible() && backing.isVisible() && app.isActive() && window.isKeyWindow()
        && app.keyWindow().as_deref().is_some_and(|key| std::ptr::eq(key, window))
        && NSWorkspace::sharedWorkspace().frontmostApplication()
            .is_some_and(|front| front.processIdentifier() == std::process::id() as i32)
        && unsafe { voiceport_front_of(id(window), id(backing)) } == 1
}

fn capture_backdrops(app: &NSApplication, window: &NSWindow, backing: &NSWindow, output: &Path, prefix: &str) {
    window.makeKeyAndOrderFront(None);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !foreground(app, window, backing) && Instant::now() < deadline {
        pump();
        if app.isActive() && !window.isKeyWindow() { window.makeKeyWindow(); }
    }
    println!("{prefix} visible={} active={} can_key={} is_key={} app_key={} frontmost={} above_backing={} opaque={}",
        window.isVisible(), app.isActive(), window.canBecomeKeyWindow(), window.isKeyWindow(),
        app.keyWindow().as_deref().is_some_and(|key| std::ptr::eq(key, window)),
        NSWorkspace::sharedWorkspace().frontmostApplication()
            .is_some_and(|front| front.processIdentifier() == std::process::id() as i32),
        unsafe { voiceport_front_of(id(window), id(backing)) } == 1, window.isOpaque());
    assert!(foreground(app, window, backing), "active/key/window-order positive baseline");
    for (suffix, rgb) in [("cool", [0.66, 0.71, 0.77]), ("warm", [0.89, 0.40, 0.24])] {
        set_backdrop(backing, rgb);
        pump();
        assert!(foreground(app, window, backing));
        capture_frame(window, Some(backing), output, &format!("{prefix}-{suffix}-pair"));
        capture(window, output, &format!("{prefix}-{suffix}-single"));
        assert!(foreground(app, window, backing));
    }
    window.orderOut(None);
}

fn set_backdrop(backing: &NSWindow, [r, g, b]: [f64; 3]) {
    backing.setBackgroundColor(Some(&NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, 1.)));
    backing.displayIfNeeded();
}

fn control(mtm: MainThreadMarker, window: &NSWindow, appearance: &NSAppearance) -> Retained<NSWindow> {
    let frame = window.frame();
    let control = synthetic_window(mtm, rect(frame.origin.x + 50., frame.origin.y + 40., 420., 250.), NSWindowStyleMask::Titled);
    control.setTitle(ns_string!("Synthetic Sidebar Material Control"));
    control.setAppearance(Some(appearance));
    control.setOpaque(false);
    control.setHasShadow(false);
    control.setBackgroundColor(Some(&NSColor::clearColor()));
    let root = control.contentView().unwrap();
    let material = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), rect(0., 0., 210., 250.));
    material.setMaterial(NSVisualEffectMaterial::Sidebar);
    material.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    material.setState(NSVisualEffectState::Active);
    root.addSubview(&material);
    // The independent translucent right half is a compositor positive control.
    let alpha = NSBox::initWithFrame(NSBox::alloc(mtm), rect(210., 0., 210., 250.));
    alpha.setBoxType(NSBoxType::Custom);
    alpha.setTitlePosition(NSTitlePosition::NoTitle);
    alpha.setBorderWidth(0.);
    alpha.setFillColor(&NSColor::colorWithSRGBRed_green_blue_alpha(0.3, 0.3, 0.3, 0.25));
    root.addSubview(&alpha);
    control
}

fn resolve(appearance: &NSAppearance, color: &NSColor) -> [u8; 4] {
    let rgba = Cell::new([0; 4]);
    let result = &rgba;
    let block = RcBlock::new(move || {
        let color = color.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace()).unwrap();
        result.set([color.redComponent(), color.greenComponent(), color.blueComponent(), color.alphaComponent()]
            .map(|value| (value * 255.).round() as u8));
    });
    appearance.performAsCurrentDrawingAppearance(&block);
    rgba.get()
}

pub(super) fn colors() {
    let mtm = MainThreadMarker::new().unwrap();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    app.finishLaunching();
    let owner = Delegate::new(mtm);
    for (theme, name) in unsafe { [("light", NSAppearanceNameAqua), ("dark", NSAppearanceNameDarkAqua)] } {
        let appearance = NSAppearance::appearanceNamed(name).unwrap();
        let mut data = serde_json::json!({"theme": theme, "reduce_transparency_observed":
            NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceTransparency()});
        for (role, color) in quick_panel::glass_probe::colors(&owner).into_iter()
            .chain([("solid_system_backdrop", NSColor::windowBackgroundColor())])
        {
            data[role] = serde_json::json!(resolve(&appearance, &color));
        }
        println!("resolved-colors={data}");
    }
    assert_eq!(app.activationPolicy(), NSApplicationActivationPolicy::Prohibited);
    assert!(!app.isActive() && app.keyWindow().is_none() && app.mainWindow().is_none());
    println!("native color fixture complete");
}

pub(super) fn run(output: &Path, active: bool) {
    let mtm = MainThreadMarker::new().unwrap();
    let app = NSApplication::sharedApplication(mtm);
    let policy = if active { NSApplicationActivationPolicy::Regular } else { NSApplicationActivationPolicy::Accessory };
    app.setActivationPolicy(policy);
    assert_eq!(app.activationPolicy(), policy);
    app.finishLaunching();
    let workspace = NSWorkspace::sharedWorkspace();
    println!("fixture pid={} voiceport_test={} reduce_transparency={} reduce_motion={} keyboard_ui={}",
        std::process::id(), test_build::active(), workspace.accessibilityDisplayShouldReduceTransparency(),
        workspace.accessibilityDisplayShouldReduceMotion(), app.isFullKeyboardAccessEnabled());
    assert!(test_build::active());
    let owner = Delegate::new(mtm);
    let (initial_window, _) = owner.build_workbench(workbench::Language::Chinese);
    initial_window.center();
    let frame = initial_window.frame();
    let backing = synthetic_window(mtm, rect(frame.origin.x - 80., frame.origin.y - 80.,
        frame.size.width + 160., frame.size.height + 160.), NSWindowStyleMask::Borderless);
    backing.setIgnoresMouseEvents(true);
    set_backdrop(&backing, [0.66, 0.71, 0.77]);
    backing.orderFrontRegardless();
    if active {
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
    }
    for (name, theme) in unsafe { [("light", NSAppearanceNameAqua), ("dark", NSAppearanceNameDarkAqua)] } {
        let appearance = NSAppearance::appearanceNamed(theme).unwrap();
        app.setAppearance(Some(&appearance));
        let owner = Delegate::new(mtm);
        let (window, shell) = owner.build_workbench(workbench::Language::Chinese);
        shell.select(workbench::Page::Settings);
        window.center();
        window.setAppearance(Some(&appearance));
        if active {
            let control = control(mtm, &window, &appearance);
            capture_backdrops(&app, &control, &backing, output, &format!("{name}-control"));
            capture_backdrops(&app, &window, &backing, output, &format!("{name}-preferences"));
            continue;
        }
        window.orderFrontRegardless();
        pump();
        let root = window.contentView().unwrap();
        let names = objc2_foundation::NSArray::from_slice(&[theme]);
        assert_eq!(root.effectiveAppearance().bestMatchFromAppearancesWithNames(&names).as_deref(), Some(theme));
        capture(&window, output, &format!("{name}-preferences"));
        set_backdrop(&backing, [0.89, 0.40, 0.24]);
        pump();
        capture(&window, output, &format!("{name}-preferences-warm"));
        set_backdrop(&backing, [0.66, 0.71, 0.77]);
        pump();
        quick_panel::glass_probe::run(&owner, &window, &appearance, output, name);
        status_overlay::glass_probe::run(mtm, &window, &appearance, output, name);
        window.orderOut(None);
    }
    backing.orderOut(None);
    println!("all visible fixture scenes complete");
}
