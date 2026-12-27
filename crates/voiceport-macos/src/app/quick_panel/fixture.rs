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

pub(in crate::app) fn verify_preferences_shortcut(mtm: MainThreadMarker) {
    use workbench::Page;

    let app = NSApplication::sharedApplication(mtm);
    let previous_policy = app.activationPolicy();
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    assert_eq!(
        app.activationPolicy(),
        NSApplicationActivationPolicy::Prohibited
    );

    let owner = Delegate::new(mtm);
    let menu = owner.application_menu(test_build::application_name());
    let settings = menu.itemWithTitle(ns_string!("设置…")).unwrap();
    assert_eq!(settings.action(), Some(sel!(showPreferences:)));
    owner.build_context_menu();
    let context = owner.ivars().context_menu.get().unwrap();
    let open = context
        .itemWithTitle(ns_string!("打开结果与设置…"))
        .unwrap();
    assert_eq!(open.action(), Some(sel!(showWindow:)));
    let panel = owner.build_quick_panel();
    assert_eq!(panel.open.action(), Some(sel!(showWindow:)));
    let window = owner.prepare_workbench(None);
    let shell = owner.ivars().workbench.get().unwrap();
    let comma = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown, NSPoint::ZERO, NSEventModifierFlags::Command, 1., window.windowNumber(), None,
        ns_string!(","), ns_string!(","), false, 43,
    ).unwrap();

    for page in [
        Page::Result,
        Page::History,
        Page::Overview,
        Page::Files,
        Page::Sources,
        Page::Device,
        Page::Settings,
        Page::Updates,
        Page::Diagnostics,
    ] {
        shell.select(page);
        context.performActionForItemAtIndex(context.indexOfItem(&open));
        assert_eq!(shell.selected_page(), Some(page));
        unsafe { panel.open.performClick(None) };
        assert_eq!(shell.selected_page(), Some(page));
        assert!(menu.performKeyEquivalent(&comma));
        assert_eq!(shell.selected_page(), Some(Page::Settings), "from {page:?}");
    }
    assert!(!window.isVisible());
    app.setActivationPolicy(previous_policy);
}

pub(in crate::app) fn run(
    mtm: MainThreadMarker,
    output: &Path,
    cli: Option<&Path>,
    quick_panel_only: bool,
    history_only: bool,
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
    check_viewport(&panel, &panel.open);
    check_viewport(&panel, &panel.disclosure);
    check_viewport(&panel, &panel.status);
    check_viewport(&panel, &panel.manage);
    if history_only {
        history::fixture::run(&panel, &d, &window, output);
        window.close();
        crate::app::recent_dictations::workbench::run_fixture(mtm, output);
        crate::app::recent_dictations::workbench::capture_pages(mtm, output);
        assert!(!app.isActive() && app.keyWindow().is_none());
        return;
    }
    let rendered_at = capture(&panel, &window, output, "light-short.png");
    println!(
        "native-ui-timing: first_offscreen_frame_us {}",
        rendered_at.duration_since(first_frame).as_micros()
    );
    println!("light: short name, compact settings, status, add and full window");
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
    let compact = panel.document.frame();
    assert_eq!(panel.settings.frame().size.height, 42.);
    assert_eq!(
        panel.current.frame().min().y - panel.device.frame().min().y,
        20.
    );
    let single = SourceMenu::new(&panel, &d, &c);
    let items = single.menu.itemArray().to_vec();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].state(), status_overlay::checked(true));
    assert!(items[0].isEnabled());
    assert_eq!(
        items[2].title().to_string(),
        "没有其他可用来源，可添加转写方式。"
    );
    assert!(!items[2].isEnabled());
    assert!(!panel.manage.isHidden() && panel.manage.isEnabled());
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
    render(&panel, &d, &c);
    let mixed = SourceMenu::new(&panel, &d, &c);
    let items = mixed.menu.itemArray().to_vec();
    assert_eq!(items.len(), 3);
    assert!(items[1].isEnabled() && !items[2].isEnabled());
    assert_eq!(items[1].state(), status_overlay::checked(false));
    assert!(
        items[2]
            .title()
            .to_string()
            .contains("找不到合成目录中的模型文件")
    );
    assert_eq!(panel.document.frame(), compact);
    mixed.choose(&items[2]);
    assert!(mixed.chosen.take().is_none());
    mixed.choose(&single.menu.itemArray().objectAtIndex(0));
    assert!(mixed.chosen.take().is_none());
    mixed.choose(&items[1]);
    assert_eq!(mixed.chosen.take().as_deref(), Some("fixture-paraformer"));
    assert_eq!(c.source_id, template.id);
    c.catalog.entries.remove(1);
    let disabled = SourceMenu::new(&panel, &d, &c);
    let items = disabled.menu.itemArray().to_vec();
    assert_eq!(items.len(), 4);
    assert!(!items[1].isEnabled());
    assert_eq!(
        items[3].title().to_string(),
        "没有其他可用来源，可添加转写方式。"
    );
    println!(
        "source entry: native hit test, compact settings, current mark, one source, mixed availability and unavailable-only alternatives passed"
    );
    c.catalog.entries = vec![template.clone()];
    render(&panel, &d, &c);
    update::run(&panel, &d, &window, output);

    let long = "长标题 · A very long synthetic source with a distinct destination · ".repeat(4);
    c.catalog.entries[0].title = long.clone();
    for index in 0..40 {
        let mut entry = template.clone();
        entry.id = format!("fixture-{index}");
        entry.title = match index {
            0 => "Café".into(),
            1 | 2 => "Cafe\u{301}".into(),
            39 => long.clone(),
            _ => format!("来源 {index:02}"),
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
    assert!(!panel.manage.isEnabled());
    assert!(panel.manage.accessibilityHelp().is_some());
    assert_eq!(
        panel.disclosure.title().to_string(),
        format!("切换来源：{long}")
    );
    assert_eq!(panel.disclosure.action(), Some(sel!(showQuickSources:)));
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
    let busy = SourceMenu::new(&panel, &d, &c);
    assert!(busy.menu.itemArray().iter().all(|item| !item.isEnabled()));
    assert_eq!(panel.scroll.bounds().size.height, collapsed);

    c.state.phase = Phase::Idle;
    render(&panel, &d, &c);
    let long_menu = SourceMenu::new(&panel, &d, &c);
    let items = long_menu.menu.itemArray().to_vec();
    assert_eq!(items.len(), 41);
    for (index, item) in items.iter().enumerate() {
        assert_eq!(item.state(), status_overlay::checked(index == 0));
    }
    assert_eq!(items[0].title().to_string(), long);
    assert_eq!(
        items[40].title().to_string(),
        format!("{long} · fixture-39")
    );
    assert_eq!(items[1].title().to_string(), "Café");
    assert_eq!(
        items[2].title().to_string(),
        "Cafe\u{301} · fixture-1 · 找不到合成目录中的模型文件"
    );
    assert!(!items[2].isEnabled());
    assert_eq!(items[3].title().to_string(), "Cafe\u{301} · fixture-2");
    long_menu.choose(&items[2]);
    assert!(long_menu.chosen.take().is_none());
    long_menu.choose(&items[3]);
    assert_eq!(long_menu.chosen.take().as_deref(), Some("fixture-2"));
    long_menu.choose(&items[40]);
    assert_eq!(long_menu.chosen.take().as_deref(), Some("fixture-39"));
    let (_, start) = primary(&panel);
    assert_eq!(
        unsafe { start.nextKeyView() }.as_deref(),
        Some(&***panel.open)
    );
    assert_eq!(
        unsafe { panel.open.nextKeyView() }.as_deref(),
        Some(&***panel.disclosure)
    );
    let mut history_keys = Vec::new();
    panel.history.append_key_views(&mut history_keys);
    assert_eq!(
        unsafe { panel.disclosure.nextKeyView() }.as_deref(),
        history_keys.first().map(|view| &**view)
    );
    assert!(window.makeFirstResponder(Some(&panel.disclosure)));
    let reply = c.fixture_catalog_refresh();
    render(&panel, &d, &c);
    let checking = SourceMenu::new(&panel, &d, &c);
    assert!(
        checking
            .menu
            .itemArray()
            .iter()
            .all(|item| !item.isEnabled())
    );
    let mut updated = c.catalog.clone();
    updated.entries[3].title = "合成来源更新".into();
    updated.entries.remove(4);
    reply.send(updated).unwrap();
    c.poll_with_start_gate(|_| false);
    render(&panel, &d, &c);
    let updated = SourceMenu::new(&panel, &d, &c);
    let items = updated.menu.itemArray().to_vec();
    assert_eq!(items.len(), 40);
    assert_eq!(items[3].title().to_string(), "合成来源更新");
    updated.choose(&long_menu.menu.itemArray().objectAtIndex(40));
    assert!(updated.chosen.take().is_none());
    updated.choose(&items[39]);
    assert_eq!(updated.chosen.take().as_deref(), Some("fixture-39"));
    assert_eq!(
        window.firstResponder().as_deref(),
        Some(&****panel.disclosure)
    );
    assert_eq!(c.source_id, template.id);
    panel.scroll_to_top();
    check_viewport(&panel, &panel.status);
    capture(&panel, &window, output, "dark-long.png");
    println!(
        "dark: long duplicate titles, stable menu IDs, disabled reason and panel key-view links passed"
    );

    c.catalog.entries[0].source = Err("合成来源不可用".into());
    panel.screen_height.set(260.);
    render(&panel, &d, &c);
    assert!(!panel.reason.isHidden());
    let (recovery, show, copy) = panel.fixture_recovery(&d, false);
    panel.position(panel.layout_for(panel.history.view.frame().size.height, recovery));
    panel.relink_key_views();
    panel.scroll_to_top();
    assert_eq!(panel.scroll.bounds().size.height, 236.);
    check_viewport(&panel, &panel.open);
    check_viewport(&panel, &panel.disclosure);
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
    panel.position(panel.layout_for(panel.history.view.frame().size.height, recovery));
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
