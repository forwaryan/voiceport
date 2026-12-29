//! Offscreen AppKit checks with unshown workbench windows and synthetic state.
use super::*;

pub(in crate::app) mod result_delivery;
mod result_recovery;

pub(in crate::app) fn isolated_regression(mtm: MainThreadMarker) {
    let _application = NSApplication::sharedApplication(mtm);
    crate::app::recent_dictations::overview::verify(mtm, None);
    for language in [Language::Chinese, Language::English] {
        let (window, workbench) = Workbench::build(mtm, language);
        let sidebar = workbench.sidebar();
        for page in ROWS.iter().filter_map(|row| row.page()) {
            let view = NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO);
            let field =
                NSTextField::initWithFrame(NSTextField::alloc(mtm), rect(8., 8., 200., 24.));
            view.addSubview(&field);
            workbench.mount(page, &view, &[&field]);
        }
        window.contentView().unwrap().layoutSubtreeIfNeeded();
        assert!(!window.isVisible());
        assert!(!window.isKeyWindow());
        assert_eq!(sidebar.numberOfRows(), 12);
        assert_eq!(
            NSAccessibility::accessibilityLabel(sidebar)
                .unwrap()
                .to_string(),
            language.text("工作台导航", "Workbench Navigation")
        );
        let delegate: &ProtocolObject<dyn NSTableViewDelegate> =
            ProtocolObject::from_ref(&*workbench);
        let sidebar_view: &NSView = sidebar;
        for (index, row) in ROWS.into_iter().enumerate() {
            let cell = sidebar
                .viewAtColumn_row_makeIfNecessary(0, index as isize, true)
                .unwrap()
                .downcast::<NSTableCellView>()
                .unwrap();
            let title = unsafe { cell.textField() }
                .unwrap()
                .stringValue()
                .to_string();
            match row {
                Row::Group(zh, en) => {
                    assert_eq!(title, language.text(zh, en));
                    assert!(!delegate.tableView_shouldSelectRow(sidebar, index as isize));
                }
                Row::Page(page) => {
                    assert_eq!(title, page.title(language));
                    assert!(delegate.tableView_shouldSelectRow(sidebar, index as isize));
                    assert_eq!(
                        NSAccessibility::accessibilityIdentifier(&*cell)
                            .unwrap()
                            .to_string(),
                        format!("voiceport.workbench.nav.{}", page.identifier())
                    );
                }
            }
        }
        assert!(std::ptr::eq(
            &*window.initialFirstResponder().unwrap(),
            sidebar_view
        ));
        workbench.select(Page::Result);
        let pages = workbench.ivars().pages.borrow();
        let result = &pages[&Page::Result];
        assert!(!result.view.isHidden());
        assert_eq!(sidebar.selectedRow(), 1);
        assert_eq!(
            NSAccessibility::accessibilityRole(&*result.view).as_deref(),
            Some(unsafe { NSAccessibilityGroupRole })
        );
        assert_eq!(
            unsafe { sidebar.nextValidKeyView() }.as_deref(),
            Some(&*result.key_views[0])
        );
        assert_eq!(
            unsafe { result.key_views[0].nextValidKeyView() }.as_deref(),
            Some(sidebar_view)
        );
        assert!(window.makeFirstResponder(Some(sidebar)));
        window.selectNextKeyView(None);
        let editor = result.key_views[0]
            .downcast_ref::<NSTextField>()
            .unwrap()
            .currentEditor()
            .expect("Tab focuses the result field editor");
        let editor_responder: &NSResponder = &editor;
        workbench.select(Page::Result);
        assert_eq!(window.firstResponder().as_deref(), Some(editor_responder));
        workbench.select(Page::Files);
        let sidebar_responder: &NSResponder = sidebar;
        assert_eq!(window.firstResponder().as_deref(), Some(sidebar_responder));
        workbench.select(Page::Result);

        // Send the events directly to the table, without posting to the desktop.
        for (character, code, expected) in [
            ("\u{f701}", 125, Page::History),
            ("\u{f701}", 125, Page::Overview),
            ("\u{f701}", 125, Page::Files),
            ("\u{f701}", 125, Page::Sources),
            ("\u{f700}", 126, Page::Files),
        ] {
            let character = NSString::from_str(character);
            let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                NSEventType::KeyDown,
                objc2_foundation::NSPoint::ZERO,
                NSEventModifierFlags::Function | NSEventModifierFlags::NumericPad,
                0.,
                window.windowNumber(),
                None,
                &character,
                &character,
                false,
                code,
            ).unwrap();
            sidebar.keyDown(&event);
            assert_eq!(workbench.ivars().selected.get(), Some(expected));
        }
        assert!(result.view.isHidden());
        assert_eq!(
            unsafe { sidebar.previousValidKeyView() }.as_deref(),
            Some(&*pages[&Page::Files].key_views[0])
        );

        let themes = unsafe { [NSAppearanceNameAqua, NSAppearanceNameDarkAqua] };
        let theme_names = objc2_foundation::NSArray::from_slice(&themes);
        for theme in themes {
            let appearance = NSAppearance::appearanceNamed(theme).unwrap();
            window.setAppearance(Some(&appearance));
            // Native source lists may inherit a vibrant variant of the window's theme.
            for view in [sidebar_view, &*pages[&Page::Files].view] {
                assert_eq!(
                    view.effectiveAppearance()
                        .bestMatchFromAppearancesWithNames(&theme_names)
                        .as_deref(),
                    Some(theme)
                );
            }
        }
        window.close();
        assert!(!window.isVisible());
        assert!(!window.isKeyWindow());
        assert_eq!(workbench.ivars().selected.get(), Some(Page::Files));
        workbench.select(Page::Files);
        assert!(!pages[&Page::Files].view.isHidden());
        assert_eq!(sidebar.selectedRow(), 4);
    }
    let owner = crate::app::Delegate::new(mtm);
    let window = owner.prepare_workbench(None);
    let shell = owner.ivars().workbench.get().unwrap();
    assert_eq!(shell.ivars().selected.get(), Some(Page::Result));
    {
        let pages = shell.ivars().pages.borrow();
        assert_eq!(pages.len(), 9);
        for page in ROWS.iter().filter_map(|row| row.page()) {
            assert!(std::ptr::eq(window, owner.prepare_workbench(Some(page))));
            let mounted = &pages[&page];
            assert_eq!(shell.ivars().selected.get(), Some(page));
            assert!(!mounted.view.isHidden());
            assert!(
                mounted
                    .view
                    .window()
                    .is_some_and(|host| std::ptr::eq(&*host, window))
            );
            assert_eq!(
                unsafe { shell.sidebar().nextKeyView() }.as_deref(),
                mounted.key_views.first().map(|key| &**key)
            );
            for (&other, hidden) in pages.iter().filter(|&(&other, _)| other != page) {
                assert!(hidden.view.isHidden(), "{other:?} visible on {page:?}");
            }
        }
        let device = owner.ivars().microphone_panel.get().unwrap();
        assert!(pages[&Page::Device].view.bounds().size.height >= 358.);
        assert!(std::ptr::eq(&*pages[&Page::Device].view, &*device.view()));
        let files = owner.file_page_with_bounds(shell.page_bounds());
        assert!(std::ptr::eq(
            &*pages[&Page::Files].view,
            &*files.content_view()
        ));
    }
    owner.select_page(true);
    assert_eq!(shell.ivars().selected.get(), Some(Page::Settings));
    {
        use crate::app::preferences;
        use objc2_foundation::NSPoint;
        let pages = shell.ivars().pages.borrow();
        let settings = &pages[&Page::Settings].view;
        let result = &pages[&Page::Result].view;
        let original_settings = settings.frame();
        assert_eq!(original_settings, shell.settings_bounds());
        let scroll = preferences::assert_layout(&owner, settings);
        let doc = scroll.documentView().unwrap();
        let clip = scroll.contentView();
        let controls = owner.ivars();
        let shortcut = controls.shortcut.get().unwrap();
        assert_eq!(
            NSAccessibility::accessibilityIdentifier(&**shortcut).as_deref(),
            Some(ns_string!("voiceport.settings.shortcut"))
        );
        assert_eq!(shortcut.indexOfSelectedItem(), 0);
        assert_eq!(shortcut.action(), Some(objc2::sel!(cycleShortcut:)));
        let custom = shortcut.itemAtIndex(2).unwrap();
        assert_eq!(custom.title().to_string(), "自定义…");
        let assert_visible = |view: &NSView| {
            let frame = doc.convertRect_fromView(view.bounds(), Some(view));
            let viewport = scroll.documentVisibleRect();
            assert!(frame.origin.y >= viewport.origin.y && frame.max().y <= viewport.max().y);
        };
        assert_eq!(
            scroll.documentVisibleRect().origin.y,
            0.,
            "first opening scroll offset"
        );
        assert_visible(controls.recording_ready_cue_switch.get().unwrap());
        assert_visible(controls.automatic.get().unwrap());

        let scroll_to_bottom = || {
            let bottom = (doc.bounds().size.height - clip.bounds().size.height).max(0.);
            clip.scrollToPoint(NSPoint::new(0., bottom));
            scroll.reflectScrolledClipView(&clip);
            assert_eq!(scroll.documentVisibleRect().origin.y, bottom);
            assert_visible(controls.open_sources.get().unwrap());
            assert_visible(&controls.fallback_panel.get().unwrap().popup);
            assert!(scroll.documentVisibleRect().max().y >= doc.bounds().max().y);
        };
        scroll_to_bottom();
        let previous_offset = scroll.documentVisibleRect().origin.y;
        owner.select_page(false);
        owner.select_page(true);
        assert_eq!(scroll.documentVisibleRect().origin.y, previous_offset);

        for size in [
            window.contentMinSize(),
            NSSize::new(WIDTH + 100., HEIGHT + 250.),
        ] {
            window.setContentSize(size);
            preferences::assert_layout(&owner, settings);
            assert_eq!(settings.frame(), shell.settings_bounds());
            assert_eq!(settings.frame().size.height, size.height - 24.);
            assert_eq!(result.bounds(), shell.page_bounds());
            scroll_to_bottom();
        }
        window.setContentSize(window.contentMinSize());
        clip.scrollToPoint(NSPoint::ZERO);
        if NSApplication::sharedApplication(mtm).isFullKeyboardAccessEnabled() {
            let button = controls.dictionary_settings.get().unwrap();
            let frame = doc.convertRect_fromView(button.bounds(), Some(button));
            assert!(frame.origin.y > scroll.documentVisibleRect().max().y);
            assert!(window.makeFirstResponder(Some(button)));
            let responder: &NSResponder = button;
            assert_eq!(window.firstResponder().as_deref(), Some(responder));
            assert_visible(button);
            println!("preferences_layout: focusing an offscreen row revealed it at minimum size");
        }
        window.setContentSize(NSSize::new(WIDTH, HEIGHT));
        assert_eq!(settings.frame(), original_settings);
        println!(
            "preferences_layout: initial position, control sizes and spacing, retained scroll position and last row verified in mounted window"
        );
    }
    owner.select_page(false);
    assert_eq!(shell.ivars().selected.get(), Some(Page::Result));
    owner.select_page(true);
    let controls = owner.ivars();
    let repair = controls.accessibility.get().unwrap();
    let status = controls.accessibility_feedback.get().unwrap();
    owner.refresh_accessibility_preference(true, true, true);
    assert!(repair.isHidden());
    assert!(!status.isHidden() && status.isAccessibilityElement() && !status.isEditable());
    assert_eq!(
        status.stringValue().to_string(),
        "已授权，可将文字输入其他应用。"
    );
    owner.refresh_accessibility_preference(true, false, true);
    assert!(repair.isEnabled() && !repair.isHidden());
    assert_eq!(repair.action(), Some(objc2::sel!(requestAccessibility:)));
    assert_eq!(
        status.stringValue().to_string(),
        "未授权，自动输入需要此权限。"
    );
    owner.refresh_accessibility_preference(false, false, true);
    assert!(repair.isHidden());
    assert_eq!(
        status.stringValue().to_string(),
        "仅转写，无需辅助功能权限。"
    );
    let help = controls.shortcut_help.get().unwrap();
    assert_eq!(help.action(), Some(objc2::sel!(showShortcutHelp:)));
    let slots = controls.settings_input_slots.get().unwrap();
    let device = slots
        .input_device
        .subviews()
        .firstObject()
        .unwrap()
        .downcast::<NSButton>()
        .unwrap();
    assert!(window.makeFirstResponder(Some(&*device)));
    unsafe { device.performClick(None) };
    assert_eq!(shell.ivars().selected.get(), Some(Page::Device));
    assert!(std::ptr::eq(window, owner.prepare_workbench(None)));
    println!(
        "preferences_navigation: microphone link and both authorization presentations verified offscreen"
    );
    window.close();
    assert!(std::ptr::eq(window, owner.prepare_workbench(None)));
    assert_eq!(shell.ivars().selected.get(), Some(Page::Device));
    assert!(!window.isVisible() && !window.isKeyWindow());
    println!(
        "workbench_native: native groups, bilingual names, selection, key loop, appearance and production window reuse passed offscreen"
    );
    result_recovery::run(mtm);
    result_delivery::run(mtm);
}
