//! Non-presented, main-thread AppKit fixture; never starts the VoicePort app.
use super::*;
use std::{path::Path, time::Instant};

#[path = "visual_fixture.rs"]
mod visual;
pub(in crate::app) use visual::capture_view;
pub(super) use visual::result_scene;

mod readiness;
mod refresh;
mod update;

pub(super) fn render(panel: &QuickPanel, d: &Delegate, c: &Controller) {
    let snapshot = menu_surface::Snapshot::read(d, c, true);
    let readiness = Readiness::project(c, &snapshot, || "authorized", || (false, None));
    panel.refresh_contents(d, c, &snapshot, &readiness);
}

fn primary(panel: &QuickPanel) -> (Action, Retained<NSButton>) {
    panel
        .primary
        .borrow()
        .clone()
        .expect("visible primary action")
}

pub(super) fn check_viewport(panel: &QuickPanel, view: &NSView) {
    let frame = view.convertRect_toView(view.bounds(), Some(&panel.document));
    let visible = panel.scroll.documentVisibleRect();
    let id = NSAccessibility::accessibilityIdentifier(view);
    assert!(
        frame.origin.x >= visible.origin.x
            && frame.origin.y >= visible.origin.y - 1.
            && frame.origin.x + frame.size.width <= visible.origin.x + visible.size.width + 1.
            && frame.origin.y + frame.size.height <= visible.origin.y + visible.size.height + 1.,
        "{id:?}: frame {frame:?} outside {visible:?} (clip {:?})",
        panel.scroll.contentView().bounds()
    );
}

pub(super) fn capture(panel: &QuickPanel, window: &NSWindow, dir: &Path, file: &str) -> Instant {
    window.setContentSize(panel.scroll.bounds().size);
    visual::capture_view(window, &panel.scroll, &dir.join(file))
}

pub(in crate::app) fn run(
    mtm: MainThreadMarker,
    output: &Path,
    cli: Option<&Path>,
    quick_panel_only: bool,
) {
    let app = NSApplication::sharedApplication(mtm);
    let target = NSApplicationActivationPolicy::Prohibited;
    let setter_accepted = app.setActivationPolicy(target);
    let current = app.activationPolicy();
    let app_active = app.isActive();
    eprintln!(
        "native-ui-activation phase=startup current={} target={} setter_accepted={setter_accepted} app_active={app_active}",
        current.0, target.0
    );
    assert_eq!(
        current, target,
        "offscreen fixture activation policy mismatch"
    );
    assert!(!app_active && app.keyWindow().is_none() && app.mainWindow().is_none());
    let first_frame = Instant::now();
    let d = Delegate::new(mtm);
    let panel = d.build_quick_panel();
    panel.refresh_update(&d, true, first_frame);
    assert!(panel.update.isHidden());
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            rect(0., 0., WIDTH, HEADER_HEIGHT + TOOLBAR_HEIGHT),
            NSWindowStyleMask::Titled,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    let host = NSView::initWithFrame(NSView::alloc(mtm), panel.scroll.frame());
    host.addSubview(&panel.scroll);
    window.setContentView(Some(&host));
    panel.scroll.setDrawsBackground(true);
    assert!(!window.isVisible() && !window.isKeyWindow());
    let mut c = Controller::new();
    let mut template = c.catalog.entries[0].clone();
    template.title = "短来源".into();
    c.catalog.entries = vec![template.clone()];
    render(&panel, &d, &c);
    let light = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua }).unwrap();
    window.setAppearance(Some(&light));
    assert_eq!(panel.header.effectiveAppearance().name(), light.name());
    assert_eq!(panel.current.stringValue().to_string(), "当前来源：短来源");
    assert!(primary(&panel).1.isEnabled());
    assert_eq!(panel.disclosure.title().to_string(), "切换来源：短来源");
    assert!(panel.sources.isHidden());
    check_viewport(&panel, &panel.open);
    check_viewport(&panel, &panel.disclosure);
    check_viewport(&panel, &panel.status);
    check_viewport(&panel, &panel.shortcut);
    check_viewport(&panel, &panel.manage);
    let rendered_at = capture(&panel, &window, output, "light-short.png");
    println!(
        "native-ui-timing: first_offscreen_frame_us {}",
        rendered_at.duration_since(first_frame).as_micros()
    );
    println!("light: short name, persistent status and shortcut, add and full window");
    let dark = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }).unwrap();
    c.catalog.entries[0].title = "ChatGPT".into();
    c.language.clear();
    render(&panel, &d, &c);
    assert_eq!(panel.disclosure.title().to_string(), "切换来源：ChatGPT");
    assert_eq!(panel.language.stringValue().to_string(), "语言：自动检测");
    assert!(panel.disclosure.isEnabled() && !panel.disclosure.isHidden());
    assert!(
        panel.disclosure.cell().unwrap().cellSize().width <= panel.disclosure.frame().size.width
    );
    let frame = panel.disclosure.frame();
    assert!(frame.max().x <= panel.language.frame().min().x);
    let center = NSPoint::new(
        frame.origin.x + frame.size.width / 2.,
        frame.origin.y + frame.size.height / 2.,
    );
    let hit = panel
        .header
        .convertPoint_toView(center, Some(&panel.document));
    assert_eq!(
        panel.header.hitTest(hit).as_deref(),
        Some(&***panel.disclosure)
    );
    panel.toggle_source_list();
    render(&panel, &d, &c);
    assert!(panel.rows.borrow().is_empty());
    assert!(panel.disclosure.isAccessibilityExpanded());
    assert_eq!(
        panel.source_notice.stringValue().to_string(),
        "没有其他可用来源，可添加转写方式。"
    );
    assert!(panel.source_notice.isAccessibilityElement());
    assert!(!panel.manage.isHidden() && panel.manage.isEnabled());
    panel.scroll_to_top();
    check_viewport(&panel, &panel.source_notice);
    capture(&panel, &window, output, "light-single-source.png");
    panel.toggle_source_list();
    render(&panel, &d, &c);
    assert!(panel.sources.isHidden() && !panel.disclosure.isAccessibilityExpanded());
    for (id, title) in [
        ("fixture-paraformer", "Paraformer"),
        ("fixture-whisper", "Whisper Tiny"),
    ] {
        let mut entry = template.clone();
        entry.id = id.into();
        entry.title = title.into();
        if id == "fixture-whisper" {
            entry.source = Err("找不到合成目录中的模型文件".into());
        }
        c.catalog.entries.push(entry);
    }
    panel.set_device("系统默认 · 合成麦克风");
    panel.toggle_source_list();
    render(&panel, &d, &c);
    assert!(panel.source_notice.isHidden());
    assert!(panel.rows.borrow()[0].button.isEnabled());
    assert!(!panel.rows.borrow()[1].button.isEnabled());
    let available = c.catalog.entries.remove(1);
    render(&panel, &d, &c);
    assert!(!panel.source_notice.isHidden());
    assert!(!panel.rows.borrow()[0].button.isEnabled());
    c.catalog.entries.insert(1, available);
    render(&panel, &d, &c);
    assert!(panel.source_notice.isHidden());
    println!(
        "source entry: native hit test, auto language, one source, mixed availability and unavailable-only alternatives passed"
    );
    for (appearance, file) in [
        (&light, "light-source-picker.png"),
        (&dark, "dark-source-picker.png"),
    ] {
        window.setAppearance(Some(appearance));
        panel.scroll_to_top();
        check_viewport(&panel, &panel.disclosure);
        check_viewport(&panel, &panel.rows.borrow()[0].button);
        capture(&panel, &window, output, file);
    }
    let available_button = panel.rows.borrow()[0].button.clone();
    assert!(window.makeFirstResponder(Some(&available_button)));
    panel.toggle_source_list();
    render(&panel, &d, &c);
    assert!(panel.sources.isHidden());
    assert_eq!(
        window.firstResponder().as_deref(),
        Some(&****panel.disclosure)
    );
    panel.set_device("");
    c.catalog.entries = vec![template.clone()];
    window.setAppearance(Some(&light));
    render(&panel, &d, &c);
    update::run(&panel, &d, &window, output);

    let long = "长标题 · A very long synthetic source with a distinct destination · ".repeat(4);
    c.catalog.entries[0].title = long.clone();
    for index in 0..40 {
        let mut entry = template.clone();
        entry.id = format!("fixture-{index}");
        entry.title = if index == 39 {
            long.clone()
        } else {
            format!("来源 {index:02}")
        };
        if index == 1 {
            entry.source = Err("找不到合成目录中的模型文件".into());
        }
        c.catalog.entries.push(entry);
    }
    window.setAppearance(Some(&dark));
    assert_eq!(panel.header.effectiveAppearance().name(), dark.name());
    let busy_update = Instant::now();
    c.state.phase = Phase::Transcribing;
    render(&panel, &d, &c);
    assert!(
        NSAccessibility::accessibilityLabel(&*panel.disclosure)
            .unwrap()
            .to_string()
            .contains(&long)
    );
    assert!(panel.current.isHidden() && !panel.current.isAccessibilityElement());
    assert_eq!(
        panel.disclosure.lineBreakMode(),
        NSLineBreakMode::ByTruncatingTail
    );
    check_viewport(&panel, &panel.disclosure);
    assert_ne!(panel.status.stringValue(), panel.shortcut.stringValue());
    assert!(!panel.manage.isEnabled());
    assert!(panel.manage.accessibilityHelp().is_some());
    assert!(panel.sources.isHidden());
    assert_eq!(
        panel.disclosure.title().to_string(),
        format!("切换来源：{long}")
    );
    assert_eq!(panel.disclosure.action(), Some(sel!(toggleQuickSources:)));
    let mut right = 0.;
    for (button, action) in [
        (&panel.files, sel!(showFileTranscription:)),
        (&panel.manage, sel!(quickManageSources:)),
    ] {
        let frame = button.frame();
        assert!(!button.isHidden() && button.action() == Some(action));
        assert_eq!((frame.origin.y, frame.size.height), (4., 28.));
        assert!(frame.min().x >= right && frame.max().x <= WIDTH);
        assert!(button.cell().unwrap().cellSize().width <= frame.size.width);
        right = frame.max().x;
    }
    assert_eq!(panel.open.action(), Some(sel!(showWindow:)));
    assert!(panel.open.cell().unwrap().cellSize().width <= panel.open.frame().size.width);
    let collapsed = panel.scroll.bounds().size.height;
    let rendered_at = capture(&panel, &window, output, "dark-busy.png");
    println!(
        "native-ui-timing: busy_offscreen_refresh_us {}",
        rendered_at.duration_since(busy_update).as_micros()
    );
    let previous_language = std::mem::replace(&mut c.language, "id".into());
    render(&panel, &d, &c);
    let language = "语言：Bahasa Indonesia";
    assert_eq!(
        panel.language.accessibilityLabel().unwrap().to_string(),
        language
    );
    assert_eq!(panel.language.toolTip().unwrap().to_string(), language);
    c.language = previous_language;
    panel.expanded.set(true);
    c.state.phase = Phase::Idle;
    render(&panel, &d, &c);
    assert!(panel.disclosure.isAccessibilityExpanded());
    assert!(panel.scroll.bounds().size.height > collapsed);
    assert!(panel.document.bounds().size.height > panel.scroll.bounds().size.height);
    {
        let rows = panel.rows.borrow();
        assert_eq!(rows.len(), 40);
        assert!(!rows.iter().any(|r| r.id == c.source_id));
        assert_eq!(
            panel.source_for_sender(&rows[0].button).as_deref(),
            Some("fixture-0")
        );
        assert!(!rows[1].button.isEnabled());
        assert!(
            rows[1]
                .button
                .accessibilityHelp()
                .unwrap()
                .to_string()
                .contains("找不到合成目录")
        );
        assert_eq!(panel.source_for_sender(&rows[1].button), None);
        assert_eq!(
            rows[39].button.lineBreakMode(),
            NSLineBreakMode::ByTruncatingTail
        );
        assert!(
            NSAccessibility::accessibilityLabel(&*rows[39].button)
                .unwrap()
                .to_string()
                .contains(&long)
        );
        assert_eq!(
            unsafe { panel.disclosure.nextKeyView() }.as_deref(),
            Some(&***rows[0].button)
        );
        let (_, start) = primary(&panel);
        let mut history_keys = Vec::new();
        panel.history.append_key_views(&mut history_keys);
        assert_eq!(
            unsafe { rows[39].button.nextKeyView() }.as_deref(),
            history_keys.first().map(|view| &**view)
        );
        assert_eq!(
            unsafe { start.nextKeyView() }.as_deref(),
            Some(&***panel.open)
        );
        assert_eq!(
            unsafe { panel.open.nextKeyView() }.as_deref(),
            Some(&***panel.disclosure)
        );
        assert!(panel.update.isHidden());
        assert!(
            window.makeFirstResponder(Some(&rows[39].button)),
            "last source accepts native keyboard focus"
        );
        check_viewport(&panel, &rows[39].button);
        assert_eq!(
            unsafe { rows[39].button.previousKeyView() }.as_deref(),
            Some(&***rows[38].button)
        );
        if NSApplication::sharedApplication(mtm).isFullKeyboardAccessEnabled() {
            window.selectPreviousKeyView(None);
            assert_eq!(
                window.firstResponder().as_deref(),
                Some(&****rows[38].button)
            );
            window.selectNextKeyView(None);
            assert_eq!(
                window.firstResponder().as_deref(),
                Some(&****rows[39].button)
            );
            assert!(window.makeFirstResponder(Some(&rows[0].button)));
            window.selectNextKeyView(None);
            assert_eq!(
                window.firstResponder().as_deref(),
                Some(&****rows[2].button)
            );
        }
    }
    let retained = panel.rows.borrow()[2].button.clone();
    assert!(window.makeFirstResponder(Some(&retained)));
    assert_eq!(window.firstResponder().as_deref(), Some(&****retained));
    let reply = c.fixture_catalog_refresh();
    render(&panel, &d, &c);
    assert!(!retained.isEnabled());
    assert_eq!(
        window.firstResponder().as_deref(),
        Some(&****panel.disclosure)
    );
    check_viewport(&panel, &panel.disclosure);
    let visible = panel.scroll.documentVisibleRect();
    let mut updated = c.catalog.clone();
    updated.entries[3].title = "合成来源更新".into();
    updated.entries.remove(4);
    reply.send(updated).unwrap();
    c.poll_with_start_gate(|_| false);
    render(&panel, &d, &c);
    assert!(std::ptr::eq(&*panel.rows.borrow()[2].button, &*retained));
    assert!(retained.isEnabled());
    assert_eq!(
        window.firstResponder().as_deref(),
        Some(&****panel.disclosure)
    );
    assert_eq!(
        panel.rows.borrow()[2].button.title().to_string(),
        "合成来源更新"
    );
    assert_eq!(c.source_id, template.id);
    let new_visible = panel.scroll.documentVisibleRect();
    assert_eq!(visible.origin.y - new_visible.origin.y, ROW_HEIGHT);
    assert!(window.makeFirstResponder(Some(&retained)));
    c.catalog.entries[3].title = "合成来源标题".into();
    render(&panel, &d, &c);
    assert_eq!(window.firstResponder().as_deref(), Some(&****retained));
    println!(
        "source delta: retained native control, responder, selection and viewport inset; disabled focus moves to disclosure"
    );

    panel.scroll_to_top();
    check_viewport(&panel, &panel.status);
    capture(&panel, &window, output, "dark-long.png");
    println!(
        "dark: long duplicate titles, 40 alternatives, stable IDs, disabled reason, key-view links and scroll-to-last focus"
    );

    panel.expanded.set(false);
    c.catalog.entries[0].source = Err("合成来源不可用".into());
    panel.screen_height.set(260.);
    render(&panel, &d, &c);
    assert!(!panel.reason.isHidden());
    let (recovery, show, copy) = panel.fixture_recovery(&d, false);
    panel.position(panel.layout_for(0, panel.history.view.frame().size.height, recovery));
    panel.relink_key_views();
    panel.scroll_to_top();
    assert_eq!(panel.scroll.bounds().size.height, 236.);
    check_viewport(&panel, &panel.open);
    check_viewport(&panel, &panel.shortcut);
    assert_eq!(unsafe { copy.nextKeyView() }.as_deref(), Some(&***show));
    assert_eq!(unsafe { show.previousKeyView() }.as_deref(), Some(&***copy));
    assert!(window.makeFirstResponder(Some(&copy)));
    let card = unsafe { copy.superview() }.unwrap();
    card.scrollRectToVisible(card.bounds());
    check_viewport(&panel, &card);
    check_viewport(&panel, &show);
    check_viewport(&panel, &copy);
    capture(&panel, &window, output, "dark-small-recovery.png");
    if let Some(path) = std::env::var_os("VOICEPORT_QUICK_PANEL_READINESS_DIR") {
        let path = Path::new(&path);
        visual::capture_view(&window, &card, &path.join("dark-submitted-result.png"));
        window.setAppearance(Some(&light));
        visual::capture_view(&window, &card, &path.join("light-submitted-result.png"));
        window.setAppearance(Some(&dark));
    }
    let (recovery, _, copy) = panel.fixture_recovery(&d, true);
    panel.position(panel.layout_for(0, panel.history.view.frame().size.height, recovery));
    panel.relink_key_views();
    assert!(window.makeFirstResponder(Some(&copy)));
    check_viewport(&panel, &copy);
    capture(&panel, &window, output, "dark-small-revealed.png");
    assert!(window.makeFirstResponder(Some(&panel.files)));
    check_viewport(&panel, &panel.files);
    assert_eq!(
        unsafe { panel.files.nextKeyView() }.as_deref(),
        Some(&***panel.manage)
    );
    if app.isFullKeyboardAccessEnabled() {
        window.selectNextKeyView(None);
        assert_eq!(window.firstResponder().as_deref(), Some(&****panel.manage));
        window.selectPreviousKeyView(None);
        assert_eq!(window.firstResponder().as_deref(), Some(&****panel.files));
    }
    assert!(window.makeFirstResponder(Some(&panel.manage)));
    check_viewport(&panel, &panel.manage);
    println!(
        "260-point screen: separate show and copy buttons in the collapsed card, native key-view links and both footer actions reachable by local focus"
    );
    recovery::fixture::copy_current_result(mtm);
    history::fixture::run(&panel, &d, &window, output);

    c.catalog.entries.clear();
    render(&panel, &d, &c);
    panel.scroll_to_top();
    window.setAppearance(Some(&light));
    assert!(panel.disclosure.isHidden() && panel.fixture_recovery_is_empty());
    assert!(panel.manage.isHidden());
    check_viewport(&panel, &primary(&panel).1);
    capture(&panel, &window, output, "light-empty.png");
    readiness::run(&panel, &d, &window);
    assert!(!window.isVisible() && !window.isKeyWindow());
    window.close();
    println!("empty: add remains available; never showed or made the fixture window key");
    if let Some(cli) = cli {
        refresh::run(mtm, cli);
    }
    if !quick_panel_only {
        crate::app::recent_dictations::workbench::run_fixture(mtm, output);
    }
    println!("native-ui: owned, non-presented AppKit captures completed without activation");
}
