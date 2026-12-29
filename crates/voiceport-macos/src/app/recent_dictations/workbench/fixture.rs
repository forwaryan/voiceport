//! Exercises the workbench's native history controls in an unshown AppKit window.
use super::*;
use crate::app::{quick_panel::fixture::capture_view, workbench::Page};
use crate::controller::recent_dictations::fixture::SyntheticDictations;
use objc2::AnyThread;
use objc2_foundation::NSRange;
use std::path::Path;

fn with_controller<R>(
    owner: &Delegate,
    source: &mut SyntheticDictations,
    run: impl FnOnce() -> R,
) -> R {
    std::mem::swap(
        owner.ivars().controller.borrow_mut().as_mut().unwrap(),
        &mut source.controller,
    );
    let result = run();
    std::mem::swap(
        owner.ivars().controller.borrow_mut().as_mut().unwrap(),
        &mut source.controller,
    );
    result
}

fn click(button: &NSButton) {
    unsafe { button.performClick(None) };
}

fn set_hovered(row: &NSButton, hovered: bool) {
    let _: () = unsafe { msg_send![row, setHovered: hovered] };
}

fn is_hovered(row: &NSButton) -> bool {
    unsafe { msg_send![row, isHovered] }
}

fn enter_exit_event(kind: NSEventType) -> Retained<NSEvent> {
    unsafe {
        NSEvent::enterExitEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_trackingNumber_userData(
            kind,
            NSPoint::ZERO,
            NSEventModifierFlags::empty(),
            0.,
            0,
            None,
            0,
            0,
            std::ptr::null_mut(),
        )
    }
    .unwrap()
}

fn row_title(controls: &Controls, index: usize) -> String {
    format!(
        "{}\n{}",
        controls.row_previews[index].stringValue(),
        controls.row_metas[index].stringValue()
    )
}

fn apply_filter(control: &NSControl) {
    assert!(unsafe { control.sendAction_to(control.action(), control.target().as_deref()) });
}

fn open_application_panel(page: &HistoryPage) {
    let controls = page.controls();
    if page.ivars().open_panel.get() != Some(FilterPanelKind::Application) {
        assert!(
            controls.application_filter.isEnabled(),
            "application filter must be enabled before opening its panel"
        );
        click(&controls.application_filter);
    }
    assert_eq!(
        page.ivars().open_panel.get(),
        Some(FilterPanelKind::Application)
    );
    assert!(!controls.panel.isHidden());
}

fn choose_application(page: &HistoryPage, matches: impl Fn(&ApplicationOption) -> bool) -> String {
    open_application_panel(page);
    let (button, choice, title) = {
        let rows = page.ivars().application_rows.borrow();
        let options = page.ivars().application_options.borrow();
        let (row, option) = rows
            .iter()
            .zip(options.iter())
            .find(|(_, option)| matches(option))
            .expect("matching application option");
        (
            row.button.clone(),
            option.choice.clone(),
            row.title.stringValue().to_string(),
        )
    };
    let button: &NSButton = &button;
    click(button);
    let controls = page.controls();
    assert!(controls.panel.isHidden());
    assert_eq!(page.ivars().open_panel.get(), None);
    assert_eq!(
        *page.ivars().application_choice.borrow(),
        choice,
        "clicking an application row must select its choice"
    );
    title
}

fn choose_application_title(page: &HistoryPage, title: &str) -> String {
    choose_application(page, |option| option.title == title)
}

fn choose_application_bundle(page: &HistoryPage, bundle: Option<&str>) -> String {
    match bundle {
        Some(bundle) => {
            choose_application(page, |option| option.subtitle.as_deref() == Some(bundle))
        }
        None => choose_application_title(page, UNKNOWN_APPLICATION),
    }
}

fn choose_delivery(page: &HistoryPage, index: usize) {
    let controls = page.controls();
    if page.ivars().open_panel.get() != Some(FilterPanelKind::Delivery) {
        assert!(
            controls.delivery_filter.isEnabled(),
            "delivery filter must be enabled before opening its panel"
        );
        click(&controls.delivery_filter);
    }
    assert_eq!(
        page.ivars().open_panel.get(),
        Some(FilterPanelKind::Delivery)
    );
    assert!(!controls.panel.isHidden());
    let button: &NSButton = &controls.delivery_rows[index].button;
    click(button);
    assert!(controls.panel.isHidden());
    assert_eq!(page.ivars().open_panel.get(), None);
    assert_eq!(
        page.ivars().delivery_choice.get(),
        DELIVERY_FILTERS[index].0,
        "clicking a delivery row must select its filter"
    );
}

fn key_event(window: &NSWindow, key_code: u16, characters: &str) -> Retained<NSEvent> {
    let chars = NSString::from_str(characters);
    NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown,
        NSPoint::ZERO,
        NSEventModifierFlags::empty(),
        0.,
        window.windowNumber(),
        None,
        &chars,
        &chars,
        false,
        key_code,
    )
    .expect("key event")
}

fn send_key(window: &NSWindow, key_code: u16, characters: &str) {
    let event = key_event(window, key_code, characters);
    window.sendEvent(&event);
}

fn mouse_down_event(window: &NSWindow, point: NSPoint) -> Retained<NSEvent> {
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseDown,
        point,
        NSEventModifierFlags::empty(),
        0.,
        window.windowNumber(),
        None,
        0,
        1,
        1.,
    )
    .expect("mouse event")
}

fn assert_chip_label_fits(control: &NSTextField, name: &str) {
    let text = control.stringValue().to_string();
    assert!(text.ends_with('×'), "{name} chip must end with ×: {text:?}");
    let font = control.font().expect("chip label font");
    let measured = text_width(&text, &font);
    let bounds = control.bounds();
    assert!(
        bounds.size.width >= measured + CHIP_TEXT_SLACK - 0.5,
        "{name} chip {text:?} label width {} must leave slack for measured text {measured}",
        bounds.size.width
    );
    let cell = control.cell().expect("chip label cell");
    let cell_size = cell.cellSize();
    assert!(
        cell_size.width <= bounds.size.width + 0.5,
        "{name} chip {text:?} cell width {} exceeds label width {}",
        cell_size.width,
        bounds.size.width
    );
    assert!(
        cell_size.height <= bounds.size.height + 0.5,
        "{name} chip {text:?} cell height {} exceeds label height {}",
        cell_size.height,
        bounds.size.height
    );
    let parent = unsafe { control.superview() }.expect("chip superview");
    let frame = control.frame();
    assert!(
        frame.min().x >= 0. && frame.max().x <= parent.bounds().size.width + 0.01,
        "{name} chip label frame {frame:?} escapes chip bounds {:?}",
        parent.bounds()
    );
}

fn render_control(control: &NSView) -> Vec<u8> {
    control.display();
    let bounds = control.bounds();
    let bitmap = control
        .bitmapImageRepForCachingDisplayInRect(bounds)
        .expect("control bitmap");
    control.cacheDisplayInRect_toBitmapImageRep(bounds, &bitmap);
    unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }
    .expect("control png")
    .to_vec()
}

fn assert_option_row_selected(
    button: &NSButton,
    check: &PassThroughImageView,
    selected: bool,
    name: &str,
) {
    let expected = if selected {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    };
    assert_eq!(button.state(), expected, "{name} button state");
    assert_eq!(!check.isHidden(), selected, "{name} checkmark visibility");
    assert_eq!(
        button.isAccessibilitySelected(),
        selected,
        "{name} accessibilitySelected"
    );
}

fn contains_control(view: &NSView, id: &NSString) -> bool {
    NSAccessibility::accessibilityIdentifier(view).as_deref() == Some(id)
        || view
            .subviews()
            .iter()
            .any(|child| contains_control(&child, id))
}

fn check_upgraded_workbench(mtm: MainThreadMarker, defaults: &NSUserDefaults, output: &Path) {
    let owner = Delegate::new(mtm);
    let mut source =
        SyntheticDictations::with_controller(Delegate::load_controller_preferences(defaults));
    assert_eq!(source.controller.language, "en");
    assert!(
        source
            .controller
            .list_recent_dictations(PAGE_SIZE)
            .is_empty()
    );
    let (generation, _) = source.begin(true, false);
    let body = "快捷面板隐藏前展开的合成听写🙂";
    source.finish(generation, body);
    let id = source.controller.list_recent_dictations(1).remove(0).id;
    *owner.ivars().controller.borrow_mut() = Some(source.controller);

    owner.show_workbench_page(Page::Settings);
    let window: &NSWindow = owner.ivars().window.get().unwrap();
    let content = window.contentView().unwrap();
    assert!(contains_control(
        &content,
        ns_string!("voiceport.settings.recording-ready-cue")
    ));
    assert!(!contains_control(
        &content,
        ns_string!("voiceport.settings.recent-dictations")
    ));
    owner.show_workbench_page(Page::History);
    let page = owner.ivars().history_page.get().unwrap();
    let controls = page.controls();
    page.refresh_from_owner();
    assert!(!controls.rows[0].isHidden());
    let title = row_title(controls, 0);
    assert!(
        title.starts_with(body) && title.contains("未投递"),
        "{title:?}"
    );
    assert!(!contains_control(
        page,
        ns_string!("voiceport.workbench.history.keep")
    ));
    click(&controls.rows[0]);
    let storage = unsafe { controls.text.textStorage() }.unwrap();
    assert_eq!(storage.string().to_string(), body);
    capture_view(window, &content, &output.join("workbench-history.png"));
    assert_eq!(
        page.ivars().selection.borrow().as_deref(),
        Some(id.as_str())
    );

    owner.hide_workbench_for_quick_panel();
    assert_eq!(storage.length(), 0);
    assert!(page.ivars().selection.borrow().is_none());
    assert!(controls.detail.isHidden() && controls.copy.isHidden());

    assert!(std::ptr::eq(window, owner.prepare_workbench(None)));
    // The presentation path refreshes this page after ordering the window front.
    page.refresh_from_owner();
    assert_eq!(page.ivars().entries.borrow()[0].id, id);
    assert!(!controls.rows[0].isHidden() && !controls.rows[0].isAccessibilityExpanded());
    assert!(page.ivars().selection.borrow().is_none());
    assert!(storage.length() == 0 && controls.detail.isHidden());
    click(&controls.rows[0]);
    assert_eq!(storage.string().to_string(), body);
    assert!(!controls.detail.isHidden());
    assert!(!window.isVisible() && !window.isKeyWindow());
    window.close();
    println!(
        "workbench recent dictations: quick panel hide cleared the body and selection before reopen"
    );
}

pub(in crate::app) fn verify_search_recovery(
    owner: &Delegate,
    entries: &serde_json::Value,
    database: &Path,
) {
    let page = owner.ivars().history_page.get().unwrap();
    let controls = page.controls();
    let rows = || serde_json::to_value(&*page.ivars().entries.borrow()).unwrap();
    page.refresh_from_owner();
    assert_eq!(&rows(), entries);
    let wait = |failed: bool| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            page.refresh_from_owner();
            if page.ivars().rendered.borrow().is_some() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "search did not settle"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        if failed {
            assert_eq!(
                controls.empty.stringValue().to_string(),
                "无法读取历史，请重试"
            );
            assert!(page.ivars().entries.borrow().is_empty());
        } else {
            assert_eq!(&rows(), entries);
        }
    };
    let displaced = database.with_extension("moved");
    for attempt in 0..3 {
        controls.search.setStringValue(ns_string!(""));
        apply_filter(&controls.search);
        std::fs::rename(database, &displaced).unwrap();
        controls.search.setStringValue(ns_string!("fixture"));
        apply_filter(&controls.search);
        wait(true);
        std::fs::rename(&displaced, database).unwrap();
        for _ in 0..3 {
            page.refresh_from_owner();
            assert!(page.ivars().search.borrow().as_ref().unwrap().failed());
        }
        match attempt {
            0 => apply_filter(&controls.search),
            1 => choose_delivery(page, 1),
            2 => {
                choose_application_bundle(page, Some("com.example.VoicePortFixture"));
            }
            _ => unreachable!(),
        }
        wait(false);
    }
    assert!(!owner.ivars().window.get().unwrap().isVisible());
}

pub(in crate::app) fn verify_restored_history(
    owner: &Delegate,
    cli_entries: &serde_json::Value,
    body: &str,
) {
    let window = owner.ivars().window.get().unwrap();
    let page = owner.ivars().history_page.get().unwrap();
    page.refresh_from_owner();
    let all = cli_entries.as_array().unwrap();
    assert_eq!(
        serde_json::to_value(&*page.ivars().entries.borrow()).unwrap(),
        serde_json::json!(all)
    );
    let controls = page.controls();
    assert!(
        controls
            .rows
            .iter()
            .take(all.len())
            .all(|row| !row.isHidden())
    );
    assert!(
        controls
            .rows
            .iter()
            .skip(all.len())
            .all(|row| row.isHidden())
    );
    let confirmed_title = row_title(controls, 0);
    assert!(
        confirmed_title.starts_with("Restart fixture confirmed 聽寫 🙂")
            && confirmed_title.contains("已写入"),
        "{confirmed_title:?}"
    );
    let long_title = row_title(controls, 1);
    assert!(
        long_title.starts_with("长篇听写，逐字核对🙂") && long_title.contains("未投递"),
        "{long_title:?}"
    );
    let oldest_title = row_title(controls, 12);
    assert!(
        oldest_title.starts_with("Restart fixture 0") && oldest_title.contains("已写入"),
        "{oldest_title:?}"
    );
    assert!(!controls.previous.isEnabled() && !controls.next.isEnabled());
    assert_eq!(
        controls.position.stringValue().to_string(),
        format!("第 1 / 1 页  ·  共 {} 条", all.len())
    );
    click(&controls.rows[1]);
    let long = controls.text.string().to_string();
    assert!(long.len() > voiceport_control::MAX_FRAME && long.ends_with("末尾检索标记"));
    {
        let slot = owner.ivars().controller.borrow();
        let copy = page.copy_with(slot.as_ref().unwrap(), &controls.copy, |value| {
            value == long
        });
        assert!(copy.is_some_and(|(generation, text)| generation.is_none() && text == long));
    }
    click(&controls.rows[12]);
    assert_eq!(controls.text.string().to_string(), "Restart fixture 0");
    assert!(controls.application_chip.isHidden() && controls.delivery_chip.isHidden());
    let application_title = choose_application_bundle(page, Some("com.example.Old"));
    assert_eq!(page.ivars().page.get(), 0);
    assert!(!controls.application_chip.isHidden() && controls.delivery_chip.isHidden());
    choose_delivery(page, 1);
    assert!(!controls.application_chip.isHidden() && !controls.delivery_chip.isHidden());
    let (expected_chip, _) = chip_layout(
        &format!("应用：{application_title}"),
        CHIP_MAX_APPLICATION_WIDTH,
        &NSFont::systemFontOfSize(12.),
    );
    assert_eq!(
        controls.application_chip_label.stringValue().to_string(),
        expected_chip
    );
    assert_chip_label_fits(&controls.application_chip_label, "application");
    assert_eq!(
        controls.delivery_chip_label.stringValue().to_string(),
        "投递：已确认  ×"
    );
    controls
        .search
        .setStringValue(ns_string!("  RESTART fixture  "));
    apply_filter(&controls.search);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while page.ivars().entries.borrow().len() != 6 {
        assert!(
            std::time::Instant::now() < deadline,
            "background search did not return"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
        page.refresh_from_owner();
    }
    assert!(!controls.application_chip.isHidden() && !controls.delivery_chip.isHidden());
    assert_eq!(
        serde_json::to_value(&*page.ivars().entries.borrow()).unwrap(),
        serde_json::json!(&all[7..])
    );
    assert!(!controls.previous.isEnabled() && !controls.next.isEnabled());
    assert_eq!(
        controls.position.stringValue().to_string(),
        "第 1 / 1 页  ·  共 6 条"
    );
    click(&controls.rows[5]);
    assert_eq!(controls.text.string().to_string(), "Restart fixture 0");
    controls.search.setStringValue(ns_string!(""));
    apply_filter(&controls.search);
    choose_application_title(page, ALL_APPLICATIONS);
    choose_delivery(page, 0);
    assert_eq!(
        *page.ivars().application_choice.borrow(),
        ApplicationChoice::Any
    );
    assert_eq!(page.ivars().delivery_choice.get(), None);
    assert!(controls.application_chip.isHidden() && controls.delivery_chip.isHidden());
    assert!(!controls.previous.isEnabled() && !controls.next.isEnabled());
    assert_eq!(
        controls.position.stringValue().to_string(),
        "第 1 / 1 页  ·  共 13 条"
    );
    println!(
        "PASS restored native history: one page matches CLI, long body copy, combined search and reset"
    );
    click(&controls.rows[0]);
    assert_eq!(controls.text.string().to_string(), body);
    let slot = owner.ivars().controller.borrow();
    let copied = page.copy_with(slot.as_ref().unwrap(), &controls.copy, |text| text == body);
    assert_eq!(copied, Some((None, body.to_owned())));
    assert!(!window.isVisible() && !window.isKeyWindow());
}

pub(in crate::app) fn capture_pages(mtm: MainThreadMarker, output: &Path) {
    let owner = Delegate::new(mtm);
    let mut source = SyntheticDictations::new();
    for i in 0..13 {
        let (g, _) = source.begin_in_application(
            if i % 2 == 0 {
                "com.example.Notes"
            } else {
                "com.example.Editor"
            },
            i % 3 != 0,
        );
        source.finish(
            g,
            &format!(
                "第 {} 条合成听写。今天整理了会议记录，明天继续核对细节。",
                i + 1
            ),
        );
    }
    let expected = source.controller.list_recent_dictations(13);
    *owner.ivars().controller.borrow_mut() = Some(std::mem::take(&mut source.controller));
    owner.show_workbench_page(Page::History);
    let page = owner.ivars().history_page.get().unwrap();
    let controls = page.controls();
    let window = owner.ivars().window.get().unwrap();
    let content = window.contentView().unwrap();
    super::super::overview::verify(mtm, Some(output));
    assert!(controls.position.frame().max().x < controls.previous.frame().min().x);
    page.refresh_from_owner();
    assert!(!controls.previous.isEnabled() && !controls.next.isEnabled());
    assert_eq!(&*page.ivars().entries.borrow(), &expected);
    assert!(controls.rows.iter().take(13).all(|row| !row.isHidden()));
    assert!(controls.rows.iter().skip(13).all(|row| row.isHidden()));
    assert_eq!(
        controls.position.stringValue().to_string(),
        "第 1 / 1 页  ·  共 13 条"
    );
    assert_eq!(
        controls.list.frame().size.height,
        page.bounds().size.height - LIST_TOP_INSET - LIST_BOTTOM_INSET
    );
    assert_eq!(controls.list_document.frame().size.height, 13. * ROW_PITCH);
    let first_title = row_title(controls, 0);
    let row_view: &NSView = &controls.rows[0];
    assert!(
        controls.rows[0]
            .hitTest(NSPoint::new(20., 10.))
            .is_some_and(|hit| std::ptr::eq(&*hit, row_view)),
        "row preview label must pass clicks to its button"
    );
    assert!(
        controls.rows[0]
            .hitTest(NSPoint::new(20., 25.))
            .is_some_and(|hit| std::ptr::eq(&*hit, row_view)),
        "row meta label must pass clicks to its button"
    );
    assert!(
        first_title.starts_with("第 13 条合成听写。今天整理了会议记录，明天继续核对细节。")
            && first_title.contains("Notes · ")
            && first_title.contains("未投递"),
        "{first_title:?}"
    );
    let hover_row = &controls.rows[1];
    hover_row.updateTrackingAreas();
    hover_row.updateTrackingAreas();
    let areas = hover_row.trackingAreas();
    assert_eq!(areas.len(), 1, "row must keep one tracking area");
    let area = areas.objectAtIndex(0);
    let options = area.options();
    assert!(options.contains(NSTrackingAreaOptions::MouseEnteredAndExited));
    assert!(options.contains(NSTrackingAreaOptions::ActiveInKeyWindow));
    assert!(options.contains(NSTrackingAreaOptions::InVisibleRect));
    let area_owner = area.owner().unwrap();
    let hover_any: &AnyObject = hover_row;
    assert!(std::ptr::eq(&*area_owner, hover_any));
    assert!(!is_hovered(hover_row));
    hover_row.mouseEntered(&enter_exit_event(NSEventType::MouseEntered));
    assert!(is_hovered(hover_row));
    hover_row.mouseExited(&enter_exit_event(NSEventType::MouseExited));
    assert!(!is_hovered(hover_row));
    set_hovered(hover_row, true);
    assert!(is_hovered(hover_row));
    capture_view(window, &content, &output.join("history-hover.png"));
    set_hovered(hover_row, false);
    assert!(!is_hovered(hover_row));
    capture_view(window, &content, &output.join("history-1.png"));
    assert_ne!(
        std::fs::read(output.join("history-hover.png")).unwrap(),
        std::fs::read(output.join("history-1.png")).unwrap(),
        "hover row must render differently from normal"
    );
    set_hovered(hover_row, true);
    click(&controls.rows[0]);
    assert!(is_hovered(hover_row), "selection must not clear hover");
    assert_eq!(controls.rows[0].state(), NSControlStateValueOn);
    set_hovered(hover_row, false);
    assert!(controls.text.string().to_string().starts_with("第 13 条"));
    assert_eq!(
        controls.list.frame().size.height,
        page.bounds().size.height
            - LIST_TOP_INSET
            - LIST_BOTTOM_INSET
            - DETAIL_BODY_HEIGHT
            - DETAIL_HEADER_HEIGHT
            - DETAIL_GAP
    );
    assert_eq!(controls.detail.frame().size.height, DETAIL_BODY_HEIGHT);
    assert_eq!(controls.context.frame().size.height, 30.);
    assert!(controls.list.frame().origin.y >= controls.context.frame().max().y + 8.);
    assert_eq!(controls.context.maximumNumberOfLines(), 2);
    assert_eq!(
        controls.context.lineBreakMode(),
        NSLineBreakMode::ByTruncatingTail
    );
    assert!(
        controls
            .context
            .cell()
            .is_some_and(|cell| cell.truncatesLastVisibleLine())
    );
    assert_eq!(
        controls.context.toolTip().unwrap().to_string(),
        controls.context.stringValue().to_string()
    );
    let long_context = context_text(
        &format!("应用：com.example.{}", "LongBundle".repeat(30)),
        &"很长的来源名称".repeat(30),
        &NSFont::systemFontOfSize(11.),
        controls.context.bounds().size.width,
    );
    assert_eq!(long_context.lines().count(), 2);
    assert!(
        long_context.lines().all(|line| line.ends_with('…')),
        "{long_context:?}"
    );
    let original_context = controls.context.stringValue();
    controls
        .context
        .setStringValue(&NSString::from_str(&long_context));
    let context_size = controls
        .context
        .cell()
        .unwrap()
        .cellSizeForBounds(controls.context.bounds());
    assert!(
        context_size.height <= controls.context.bounds().size.height,
        "{context_size:?}"
    );
    controls.context.setStringValue(&original_context);
    capture_view(window, &content, &output.join("history-2.png"));
    let shell = owner.ivars().workbench.get().unwrap();
    let result = owner.ivars().dictation_result.get().unwrap().view();
    let original_size = content.bounds().size;
    let selected = page.ivars().selection.borrow().clone();
    let body = controls.text.string().to_string();
    let range = NSRange::new(0, 3);
    controls.text.setSelectedRange(range);
    for size in [
        window.contentMinSize(),
        NSSize::new(1080., 640.),
        original_size,
    ] {
        window.setContentSize(size);
        content.layoutSubtreeIfNeeded();
        assert_eq!(page.frame(), shell.settings_bounds());
        assert_eq!(result.bounds(), shell.page_bounds());
        assert_eq!(*page.ivars().selection.borrow(), selected);
        assert_eq!(controls.text.string().to_string(), body);
        assert_eq!(NSText::selectedRange(&controls.text), range);
        assert_eq!(controls.copy.title().to_string(), "复制全文");
        assert!(controls.copy.isEnabled());
        assert!(controls.copy.frame().min().y > controls.detail.frame().max().y);
        assert!(controls.search.frame().max().x < controls.quick_filters[0].frame().min().x);
        assert!(
            controls.quick_filters[0].frame().max().x < controls.quick_filters[1].frame().min().x
        );
        assert!(
            controls.quick_filters[1].frame().max().x < controls.application_filter.frame().min().x
        );
        if page.bounds().size.width >= SPLIT_WIDTH {
            assert!(controls.list.frame().max().x < controls.detail.frame().min().x);
            assert_eq!(
                controls.list.frame().min().y,
                controls.detail.frame().min().y
            );
            let copy_frame = controls.copy.frame();
            let list_frame = controls.list.frame();
            click(&controls.expand);
            assert_eq!(controls.copy.frame(), copy_frame);
            assert_eq!(controls.list.frame(), list_frame);
            assert!(!controls.metadata.isHidden());
            click(&controls.expand);
            assert_eq!(controls.copy.frame(), copy_frame);
            assert_eq!(controls.list.frame(), list_frame);
        } else {
            assert!(controls.list.frame().min().y > controls.copy.frame().max().y);
            assert_eq!(controls.detail.frame().size.height, DETAIL_BODY_HEIGHT);
        }
    }
    assert_eq!(row_title(controls, 0), first_title);
    window.setContentSize(NSSize::new(1080., 640.));
    click(&controls.expand);
    assert!(!controls.metadata.isHidden());
    assert!(page.bounds().size.width >= SPLIT_WIDTH);
    assert!(window.makeFirstResponder(Some(&controls.rows[1])));
    assert!(page.has_focus(&controls.rows[1]));
    window.setContentSize(window.contentMinSize());
    content.layoutSubtreeIfNeeded();
    assert!(page.bounds().size.width < SPLIT_WIDTH);
    assert_eq!(controls.list.frame().size.height, ROW_PITCH);
    assert!(page.has_focus(&controls.rows[1]));
    let visible = controls.list.documentVisibleRect();
    let focused = controls.rows[1].frame();
    assert!(
        visible.min().y <= focused.min().y && visible.max().y >= focused.max().y,
        "focused row {focused:?} must stay visible after resizing into {visible:?}"
    );
    assert_eq!(*page.ivars().selection.borrow(), selected);
    assert_eq!(controls.rows[0].state(), NSControlStateValueOn);
    assert_eq!(controls.rows[1].state(), NSControlStateValueOff);
    assert_eq!(controls.text.string().to_string(), body);
    assert_eq!(NSText::selectedRange(&controls.text), range);
    assert!(!controls.metadata.isHidden() && controls.copy.isEnabled());
    window.setContentSize(original_size);
    click(&controls.expand);
    assert!(controls.metadata.isHidden() && controls.delivery_chip.isHidden());
    assert_eq!(*page.ivars().selection.borrow(), selected);
    page.scroll_list_to_top();
    std::mem::swap(
        owner.ivars().controller.borrow_mut().as_mut().unwrap(),
        &mut source.controller,
    );
    let (g, _) = source.begin(true, false);
    source.finish(g, "新到达的听写");
    std::mem::swap(
        owner.ivars().controller.borrow_mut().as_mut().unwrap(),
        &mut source.controller,
    );
    page.refresh_from_owner();
    assert_eq!(
        controls.position.stringValue().to_string(),
        "第 1 / 1 页  ·  共 14 条"
    );
    assert_eq!(page.ivars().entries.borrow().len(), 14);
    assert!(!controls.detail.isHidden());
    assert!(controls.text.string().to_string().starts_with("第 13 条"));
    let new_title = row_title(controls, 0);
    assert!(
        new_title.starts_with("新到达的听写") && new_title.contains("未投递"),
        "{new_title:?}"
    );
    assert_eq!(
        controls.list.frame().size.height,
        page.bounds().size.height
            - LIST_TOP_INSET
            - LIST_BOTTOM_INSET
            - DETAIL_BODY_HEIGHT
            - DETAIL_HEADER_HEIGHT
            - DETAIL_GAP
    );
    assert_eq!(controls.list_document.frame().size.height, 14. * ROW_PITCH);
    capture_view(window, &content, &output.join("history-4.png"));
    let clip = controls.list.contentView();
    assert!(clip.postsBoundsChangedNotifications());
    assert_eq!(page.ivars().scroll_y.get(), 0.);
    set_hovered(&controls.rows[0], true);
    clip.scrollToPoint(NSPoint::new(0., 120.));
    controls.list.reflectScrolledClipView(&clip);
    assert_eq!(clip.bounds().origin.y, 120.);
    assert_eq!(page.ivars().scroll_y.get(), 120.);
    assert!(
        !is_hovered(&controls.rows[0]),
        "clip bounds change must clear stale hover"
    );
    set_hovered(&controls.rows[0], true);
    clip.scrollToPoint(NSPoint::new(0., 240.));
    controls.list.reflectScrolledClipView(&clip);
    assert_eq!(page.ivars().scroll_y.get(), 240.);
    assert!(!is_hovered(&controls.rows[0]));
    set_hovered(&controls.rows[0], true);
    page.scroll_list_to_top();
    assert_eq!(page.ivars().scroll_y.get(), 0.);
    assert!(
        !is_hovered(&controls.rows[0]),
        "returning to the top after scrolling must clear stale hover"
    );
    set_hovered(&controls.rows[0], true);
    page.focus(&controls.rows[10]);
    assert!(clip.bounds().origin.y > 0.);
    assert_eq!(page.ivars().scroll_y.get(), clip.bounds().origin.y);
    assert!(
        !is_hovered(&controls.rows[0]),
        "focus scrollRectToVisible must clear stale hover"
    );
    page.scroll_list_to_top();
    let tenth = page.ivars().entries.borrow()[10].id.clone();
    set_hovered(&controls.rows[10], true);
    click(&controls.rows[10]);
    assert_eq!(
        page.ivars().selection.borrow().as_deref(),
        Some(tenth.as_str())
    );
    assert!(controls.list.contentView().bounds().origin.y > 0.);
    assert!(
        !is_hovered(&controls.rows[10]),
        "scrolling must clear stale hover"
    );
    assert_eq!(
        controls.text.string().to_string(),
        "第 4 条合成听写。今天整理了会议记录，明天继续核对细节。"
    );
    capture_view(window, &content, &output.join("history-5.png"));
    click(&controls.rows[10]);
    assert!(controls.detail.isHidden() && page.ivars().selection.borrow().is_none());
    assert_eq!(
        controls.list.frame().size.height,
        page.bounds().size.height - LIST_TOP_INSET - LIST_BOTTOM_INSET
    );
    set_hovered(&controls.rows[10], true);
    page.scroll_list_to_top();
    assert!(
        !is_hovered(&controls.rows[10]),
        "returning to the top must clear stale hover"
    );
    capture_view(window, &content, &output.join("history-3.png"));
    let application_filter: &NSButton = &controls.application_filter;
    let delivery_filter: &NSButton = &controls.delivery_filter;
    assert_eq!(
        NSAccessibility::accessibilityLabel(application_filter)
            .unwrap()
            .to_string(),
        "筛选应用"
    );
    assert_eq!(
        NSAccessibility::accessibilityIdentifier(application_filter)
            .unwrap()
            .to_string(),
        "voiceport.workbench.history.application"
    );
    assert_eq!(
        NSAccessibility::accessibilityLabel(delivery_filter)
            .unwrap()
            .to_string(),
        "筛选投递状态"
    );
    assert_eq!(
        NSAccessibility::accessibilityIdentifier(delivery_filter)
            .unwrap()
            .to_string(),
        "voiceport.workbench.history.delivery"
    );
    assert!(!controls.application_filter.isAccessibilityExpanded());
    assert!(!controls.delivery_filter.isAccessibilityExpanded());
    assert!(controls.panel.isHidden());
    assert!(controls.application_chip.isHidden() && controls.delivery_chip.isHidden());

    click(&controls.application_filter);
    assert_eq!(
        page.ivars().open_panel.get(),
        Some(FilterPanelKind::Application)
    );
    assert!(!controls.panel.isHidden());
    assert!(controls.application_filter.isAccessibilityExpanded());
    assert!(!controls.delivery_filter.isAccessibilityExpanded());
    assert!(controls.application_filter_chevron.image().is_some());
    assert!(!controls.panel_search.isHidden());
    assert!(!controls.application_scroll.isHidden());
    assert!(controls.delivery_scroll.isHidden());
    assert_eq!(controls.panel.frame().size.width, PANEL_WIDTH);
    let page_bounds = page.bounds();
    assert!(controls.panel.frame().min().x >= PAGE_MARGIN);
    assert!(controls.panel.frame().max().x <= page_bounds.size.width - PAGE_MARGIN);
    assert!(controls.panel.frame().min().y >= PANEL_BOTTOM_MARGIN);
    assert!(controls.panel.frame().max().y <= page_bounds.size.height);
    assert_eq!(
        controls.panel.frame().size.height,
        PANEL_CHROME_HEIGHT + 4. * APPLICATION_OPTION_PITCH
    );
    assert_eq!(
        controls.application_scroll.frame().size.height,
        4. * APPLICATION_OPTION_PITCH
    );
    {
        let options = page.ivars().application_options.borrow();
        let rows = page.ivars().application_rows.borrow();
        assert_eq!(options.len(), 4);
        assert_eq!(rows.len(), 4);
        let titles: Vec<String> = rows
            .iter()
            .map(|row| row.title.stringValue().to_string())
            .collect();
        assert_eq!(titles, ["所有应用", "应用未知", "Notes", "Editor"]);
        let subtitles: Vec<Option<String>> = options
            .iter()
            .map(|option| option.subtitle.clone())
            .collect();
        assert_eq!(
            subtitles,
            [
                None,
                None,
                Some("com.example.Notes".to_owned()),
                Some("com.example.Editor".to_owned()),
            ]
        );
        let counts: Vec<usize> = options.iter().map(|option| option.count).collect();
        assert_eq!(counts, [14, 1, 7, 6]);
        assert!(rows.iter().all(|row| !row.button.isHidden()));
        assert!(rows.iter().all(|row| row.icon.image().is_some()));
        assert!(rows.iter().all(|row| !row.icon.isHidden()));
        for (index, row) in rows.iter().enumerate() {
            assert_eq!(
                row.button.frame().origin.y,
                index as f64 * APPLICATION_OPTION_PITCH
            );
            let selected = index == 0;
            assert_eq!(row.button.state() == NSControlStateValueOn, selected);
            assert_eq!(!row.check.isHidden(), selected);
            let expected = match index {
                2 => "Notes，com.example.Notes，7 条",
                3 => "Editor，com.example.Editor，6 条",
                _ => "",
            };
            if !expected.is_empty() {
                let button: &NSButton = &row.button;
                assert_eq!(
                    NSAccessibility::accessibilityLabel(button)
                        .unwrap()
                        .to_string(),
                    expected
                );
            }
        }
        let all_button: &NSButton = &rows[0].button;
        let unknown_button: &NSButton = &rows[1].button;
        assert_eq!(
            NSAccessibility::accessibilityLabel(all_button)
                .unwrap()
                .to_string(),
            "所有应用，14 条"
        );
        assert_eq!(
            NSAccessibility::accessibilityLabel(unknown_button)
                .unwrap()
                .to_string(),
            "应用未知，1 条"
        );
    }
    assert_eq!(
        controls.application_document.frame().size.height,
        4. * APPLICATION_OPTION_PITCH
    );
    capture_view(
        window,
        &content,
        &output.join("history-filter-application.png"),
    );
    assert!(
        page.ivars().panel_monitor.borrow().is_some(),
        "opening a filter panel must install its outside-click monitor"
    );
    let controls_ref = page.controls();
    let panel_frame = controls_ref.panel.frame();
    let panel_point = NSPoint::new(
        panel_frame.origin.x + panel_frame.size.width / 2.,
        panel_frame.origin.y + panel_frame.size.height / 2.,
    );
    let event = mouse_down_event(window, page.convertPoint_toView(panel_point, None));
    page.handle_panel_mouse_down(&event);
    assert_eq!(
        page.ivars().open_panel.get(),
        Some(FilterPanelKind::Application),
        "clicking inside the panel must keep it open"
    );
    assert!(page.ivars().panel_monitor.borrow().is_some());
    let filter_frame = controls_ref.application_filter.frame();
    let filter_point = NSPoint::new(filter_frame.origin.x + 4., filter_frame.origin.y + 4.);
    let event = mouse_down_event(window, page.convertPoint_toView(filter_point, None));
    page.handle_panel_mouse_down(&event);
    assert_eq!(
        page.ivars().open_panel.get(),
        Some(FilterPanelKind::Application),
        "clicking the filter trigger must leave its toggle action to close the panel"
    );
    let outside_point = NSPoint::new(8., 8.);
    assert!(
        !point_in_rect(outside_point, controls_ref.panel.frame())
            && !point_in_rect(outside_point, controls_ref.application_filter.frame())
            && !point_in_rect(outside_point, controls_ref.delivery_filter.frame())
    );
    let event = mouse_down_event(window, page.convertPoint_toView(outside_point, None));
    NSApplication::sharedApplication(mtm).sendEvent(&event);
    assert!(controls_ref.panel.isHidden());
    assert_eq!(page.ivars().open_panel.get(), None);
    assert!(
        page.ivars().panel_monitor.borrow().is_none(),
        "closing the panel must remove its outside-click monitor"
    );
    click(&controls_ref.application_filter);
    assert_eq!(
        page.ivars().open_panel.get(),
        Some(FilterPanelKind::Application)
    );
    assert!(!controls_ref.panel.isHidden());
    assert!(page.ivars().panel_monitor.borrow().is_some());
    {
        let (selected_pixels, button, check) = {
            let rows = page.ivars().application_rows.borrow();
            assert_option_row_selected(&rows[0].button, &rows[0].check, true, "all apps");
            let selected_pixels = render_control(&rows[0].button);
            assert_ne!(selected_pixels, render_control(&rows[1].button));
            (
                selected_pixels,
                rows[0].button.clone(),
                rows[0].check.clone(),
            )
        };
        click(&button);
        assert!(controls_ref.panel.isHidden());
        assert_eq!(page.ivars().open_panel.get(), None);
        assert_eq!(
            *page.ivars().application_choice.borrow(),
            ApplicationChoice::Any,
            "clicking the selected row must keep its filter choice"
        );
        assert_option_row_selected(&button, &check, true, "reclicked all apps");
        click(&controls_ref.application_filter);
        assert_eq!(
            page.ivars().open_panel.get(),
            Some(FilterPanelKind::Application)
        );
        let rows = page.ivars().application_rows.borrow();
        assert_option_row_selected(&rows[0].button, &rows[0].check, true, "reopened all apps");
        assert_eq!(
            render_control(&rows[0].button),
            selected_pixels,
            "re-clicking the selected row must keep its selected background"
        );
    }
    controls.panel_search.setStringValue(ns_string!("EDITOR"));
    apply_filter(&controls.panel_search);
    {
        let rows = page.ivars().application_rows.borrow();
        let visible: Vec<bool> = rows.iter().map(|row| !row.button.isHidden()).collect();
        assert_eq!(visible, [false, false, false, true]);
        assert_eq!(rows[3].button.frame().origin.y, 0.);
    }
    assert_eq!(
        controls.application_document.frame().size.height,
        APPLICATION_OPTION_PITCH
    );
    assert!(controls.panel_empty.isHidden());
    controls.panel_search.setStringValue(ns_string!(".notes"));
    apply_filter(&controls.panel_search);
    {
        let rows = page.ivars().application_rows.borrow();
        let visible: Vec<bool> = rows.iter().map(|row| !row.button.isHidden()).collect();
        assert_eq!(visible, [false, false, true, false]);
    }
    controls
        .panel_search
        .setStringValue(ns_string!("no-such-app"));
    apply_filter(&controls.panel_search);
    {
        let rows = page.ivars().application_rows.borrow();
        assert!(rows.iter().all(|row| row.button.isHidden()));
    }
    assert!(!controls.panel_empty.isHidden());
    assert_eq!(
        controls.panel_empty.stringValue().to_string(),
        "没有匹配的应用"
    );
    assert_eq!(controls.application_document.frame().size.height, 1.);
    controls.panel_search.setStringValue(ns_string!(""));
    apply_filter(&controls.panel_search);
    assert!(controls.panel_empty.isHidden());
    assert_eq!(
        controls.application_document.frame().size.height,
        4. * APPLICATION_OPTION_PITCH
    );
    choose_application_title(page, "Notes");
    assert!(!controls.application_filter.isAccessibilityExpanded());
    assert!(!controls.application_chip.isHidden());
    let application_chip_text = controls.application_chip_label.stringValue().to_string();
    assert!(
        application_chip_text.starts_with("应用：Notes") && application_chip_text.ends_with('×'),
        "{application_chip_text:?}"
    );
    assert!(!application_chip_text.contains("com.example.Notes"));
    assert!(
        !application_chip_text.contains('…'),
        "short application chip must not be truncated: {application_chip_text:?}"
    );
    assert_chip_label_fits(&controls.application_chip_label, "application");
    assert!(controls.application_chip.frame().size.width <= CHIP_MAX_APPLICATION_WIDTH);
    let application_chip: &NSButton = &controls.application_chip;
    assert_eq!(
        NSAccessibility::accessibilityLabel(application_chip)
            .unwrap()
            .to_string(),
        "清除应用筛选：Notes"
    );
    assert!(controls.delivery_chip.isHidden());
    assert_eq!(
        page.ivars().entries.borrow().len(),
        7,
        "application filter must select installed display-name rows"
    );
    assert!(
        page.ivars()
            .entries
            .borrow()
            .iter()
            .all(|entry| { entry.application_bundle_id.as_deref() == Some("com.example.Notes") })
    );
    assert_eq!(
        controls.position.stringValue().to_string(),
        "第 1 / 1 页  ·  共 7 条"
    );
    assert_eq!(
        controls.list.frame().size.height,
        page.bounds().size.height - FILTERED_LIST_TOP_INSET - LIST_BOTTOM_INSET
    );
    click(&controls.application_filter);
    assert_eq!(
        page.ivars().open_panel.get(),
        Some(FilterPanelKind::Application)
    );
    let selected_pixels;
    {
        let rows = page.ivars().application_rows.borrow();
        assert_option_row_selected(&rows[0].button, &rows[0].check, false, "all apps");
        assert_option_row_selected(&rows[2].button, &rows[2].check, true, "restored Notes");
        selected_pixels = render_control(&rows[2].button);
        assert_ne!(selected_pixels, render_control(&rows[0].button));
        let button = rows[2].button.clone();
        let check = rows[2].check.clone();
        drop(rows);
        click(&button);
        assert!(controls.panel.isHidden());
        assert_eq!(page.ivars().open_panel.get(), None);
        assert_eq!(
            *page.ivars().application_choice.borrow(),
            ApplicationChoice::Bundle("com.example.Notes".to_owned()),
            "clicking the restored selected row must keep its filter"
        );
        assert_eq!(page.ivars().entries.borrow().len(), 7);
        assert_option_row_selected(&button, &check, true, "reclicked Notes");
    }
    click(&controls.application_filter);
    assert_eq!(
        page.ivars().open_panel.get(),
        Some(FilterPanelKind::Application)
    );
    {
        let rows = page.ivars().application_rows.borrow();
        assert_option_row_selected(&rows[2].button, &rows[2].check, true, "reopened Notes");
        assert_eq!(
            render_control(&rows[2].button),
            selected_pixels,
            "re-clicking the restored selected row must keep its selected background"
        );
    }
    click(&controls.application_filter);
    assert!(controls.panel.isHidden());
    assert_eq!(page.ivars().open_panel.get(), None);
    assert!(!controls.application_filter.isAccessibilityExpanded());

    // Re-clicking the selected delivery option must restore its row state too.
    click(&controls.delivery_filter);
    assert_eq!(
        page.ivars().open_panel.get(),
        Some(FilterPanelKind::Delivery)
    );
    assert!(controls.panel_search.isHidden());
    assert!(controls.application_scroll.isHidden());
    assert!(!controls.delivery_scroll.isHidden());
    assert_eq!(
        controls.panel.frame().size.height,
        2. * PANEL_PADDING + 6. * DELIVERY_OPTION_PITCH
    );
    for (index, (_, label)) in DELIVERY_FILTERS.iter().enumerate() {
        let row = &controls.delivery_rows[index];
        assert_eq!(row.title.stringValue().to_string(), *label);
        let selected = index == 0;
        assert_eq!(row.button.state() == NSControlStateValueOn, selected);
        assert_eq!(!row.check.isHidden(), selected);
    }
    capture_view(
        window,
        &content,
        &output.join("history-filter-delivery.png"),
    );
    assert!(
        page.has_focus(&controls.delivery_rows[0].button),
        "opening the delivery panel must focus its selected option"
    );
    assert!(page.ivars().panel_monitor.borrow().is_some());
    {
        let row = &controls.delivery_rows[0];
        assert_option_row_selected(&row.button, &row.check, true, "all deliveries");
        let selected_pixels = render_control(&row.button);
        let button = row.button.clone();
        let check = row.check.clone();
        click(&button);
        assert!(controls.panel.isHidden());
        assert_eq!(page.ivars().open_panel.get(), None);
        assert_eq!(page.ivars().delivery_choice.get(), None);
        assert_option_row_selected(&button, &check, true, "reclicked all deliveries");
        click(&controls.delivery_filter);
        assert_eq!(
            page.ivars().open_panel.get(),
            Some(FilterPanelKind::Delivery)
        );
        let row = &controls.delivery_rows[0];
        assert_option_row_selected(&row.button, &row.check, true, "reopened all deliveries");
        assert_eq!(
            render_control(&row.button),
            selected_pixels,
            "re-clicking the selected delivery row must keep its selected background"
        );
        assert!(page.has_focus(&controls.delivery_rows[0].button));
        assert!(page.ivars().panel_monitor.borrow().is_some());
    }
    send_key(window, KEY_CODE_ESCAPE, "\u{1b}");
    assert!(controls.panel.isHidden());
    assert_eq!(page.ivars().open_panel.get(), None);
    assert!(!controls.delivery_filter.isAccessibilityExpanded());
    assert!(
        page.ivars().panel_monitor.borrow().is_none(),
        "Esc closing the panel must remove its outside-click monitor"
    );
    assert!(
        page.has_focus(&controls.search)
            || controls.search.currentEditor().is_some()
            || page.has_focus(&controls.application_filter)
            || page.has_focus(&controls.delivery_filter),
        "Esc must restore a reachable focus target"
    );
    assert!(
        window
            .firstResponder()
            .is_none_or(|responder| responder.downcast::<NSWindow>().is_err()),
        "Esc must not leave NSWindow as first responder"
    );

    choose_delivery(page, 1);
    assert!(!controls.application_chip.isHidden() && !controls.delivery_chip.isHidden());
    let application_chip_frame = controls.application_chip.frame();
    let delivery_chip_frame = controls.delivery_chip.frame();
    assert_eq!(application_chip_frame.origin.x, PAGE_MARGIN);
    assert_eq!(
        delivery_chip_frame.origin.x,
        application_chip_frame.max().x + CHIP_GAP
    );
    assert!(delivery_chip_frame.max().x <= page.bounds().size.width - PAGE_MARGIN);
    assert_eq!(
        controls.delivery_chip_label.stringValue().to_string(),
        "投递：已确认  ×"
    );
    assert_chip_label_fits(&controls.delivery_chip_label, "delivery");
    assert!(
        controls.delivery_chip_label.frame().max().x <= controls.delivery_chip.bounds().size.width
            && controls.delivery_chip_label.frame().min().x >= 0.,
        "delivery chip label must stay inside its pill"
    );
    let delivery_chip: &NSButton = &controls.delivery_chip;
    assert_eq!(
        NSAccessibility::accessibilityLabel(delivery_chip)
            .unwrap()
            .to_string(),
        "清除投递状态筛选：已确认"
    );
    assert_eq!(
        page.ivars().entries.borrow().len(),
        4,
        "Notes plus confirmed must keep only the confirmed Notes rows"
    );
    assert_eq!(
        controls.position.stringValue().to_string(),
        "第 1 / 1 页  ·  共 4 条"
    );
    assert_eq!(
        controls.list.frame().size.height,
        page.bounds().size.height - FILTERED_LIST_TOP_INSET - LIST_BOTTOM_INSET
    );
    capture_view(window, &content, &output.join("history-filter-chips.png"));
    assert_ne!(
        std::fs::read(output.join("history-filter-application.png")).unwrap(),
        std::fs::read(output.join("history-filter-delivery.png")).unwrap()
    );
    assert_ne!(
        std::fs::read(output.join("history-filter-delivery.png")).unwrap(),
        std::fs::read(output.join("history-filter-chips.png")).unwrap()
    );
    click(&controls.application_chip);
    assert_eq!(
        *page.ivars().application_choice.borrow(),
        ApplicationChoice::Any
    );
    assert!(controls.application_chip.isHidden());
    assert!(!controls.delivery_chip.isHidden());
    assert_eq!(controls.delivery_chip.frame().origin.x, PAGE_MARGIN);
    assert_eq!(page.ivars().entries.borrow().len(), 8);
    assert_eq!(
        controls.position.stringValue().to_string(),
        "第 1 / 1 页  ·  共 8 条"
    );
    assert_eq!(
        controls.list.frame().size.height,
        page.bounds().size.height - FILTERED_LIST_TOP_INSET - LIST_BOTTOM_INSET
    );
    click(&controls.delivery_filter);
    assert_eq!(
        page.ivars().open_panel.get(),
        Some(FilterPanelKind::Delivery)
    );
    {
        let rows = &controls.delivery_rows;
        assert_option_row_selected(&rows[1].button, &rows[1].check, true, "confirmed delivery");
        let selected_pixels = render_control(&rows[1].button);
        let button = rows[1].button.clone();
        let check = rows[1].check.clone();
        click(&button);
        assert!(controls.panel.isHidden());
        assert_eq!(page.ivars().open_panel.get(), None);
        assert_eq!(
            page.ivars().delivery_choice.get(),
            DELIVERY_FILTERS[1].0,
            "clicking the selected delivery row must keep its filter"
        );
        assert_eq!(page.ivars().entries.borrow().len(), 8);
        assert_option_row_selected(&button, &check, true, "reclicked confirmed delivery");
        click(&controls.delivery_filter);
        assert_eq!(
            page.ivars().open_panel.get(),
            Some(FilterPanelKind::Delivery)
        );
        assert_option_row_selected(
            &rows[1].button,
            &rows[1].check,
            true,
            "reopened confirmed delivery",
        );
        assert_eq!(
            render_control(&rows[1].button),
            selected_pixels,
            "re-clicking the selected delivery row must keep its selected background"
        );
        click(&controls.delivery_filter);
        assert!(controls.panel.isHidden());
    }
    click(&controls.delivery_chip);
    assert_eq!(page.ivars().delivery_choice.get(), None);
    assert!(controls.delivery_chip.isHidden());
    assert_eq!(page.ivars().entries.borrow().len(), 14);
    assert_eq!(
        controls.position.stringValue().to_string(),
        "第 1 / 1 页  ·  共 14 条"
    );
    assert_eq!(
        controls.list.frame().size.height,
        page.bounds().size.height - LIST_TOP_INSET - LIST_BOTTOM_INSET
    );

    {
        // Simulate a stale resolved entry (for example an app installed or
        // renamed after it was first cached); opening the panel must refresh.
        let stale_bundle = "com.example.Notes";
        {
            let mut cache = page.ivars().application_cache.borrow_mut();
            let stale = cache
                .get_mut(stale_bundle)
                .expect("cached Notes application");
            stale.title = "STALE Notes".to_owned();
            stale.subtitle = Some("stale.bundle".to_owned());
            stale.icon = None;
        }
        click(&controls.application_filter);
        assert_eq!(
            page.ivars().open_panel.get(),
            Some(FilterPanelKind::Application)
        );
        let notes_index = {
            let options = page.ivars().application_options.borrow();
            let index = options
                .iter()
                .position(|option| option.subtitle.as_deref() == Some(stale_bundle))
                .expect("refreshed Notes option");
            assert_eq!(
                options[index].title, "Notes",
                "opening the application panel must refresh stale cached metadata"
            );
            let rows = page.ivars().application_rows.borrow();
            assert_eq!(rows[index].title.stringValue().to_string(), "Notes");
            index
        };
        assert!(notes_index > 0);
        let cache = page.ivars().application_cache.borrow();
        let refreshed = cache.get(stale_bundle).expect("refreshed Notes cache");
        assert_eq!(refreshed.title, "Notes");
        assert_eq!(refreshed.subtitle.as_deref(), Some(stale_bundle));
    }

    choose_application_title(page, "Notes");
    assert_eq!(
        controls.position.stringValue().to_string(),
        "第 1 / 1 页  ·  共 7 条"
    );
    assert_eq!(page.ivars().entries.borrow().len(), 7);
    click(&controls.rows[1]);
    let selected_body = controls.text.string().to_string();
    assert!(!selected_body.is_empty());
    assert!(controls.more.pullsDown());
    assert_eq!(
        controls.more.itemAtIndex(0).unwrap().title().to_string(),
        "更多"
    );
    assert_eq!(controls.clear.title().to_string(), "清空全部历史");
    assert_eq!(
        controls.clear.action(),
        Some(sel!(clearWorkbenchDictations:))
    );
    let menu = controls.more.menu().unwrap();
    let clear_index = menu.indexOfItem(&controls.clear);
    assert_eq!(clear_index, 1);
    let target: &AnyObject = page;
    assert!(
        controls
            .clear
            .target()
            .as_deref()
            .is_some_and(|actual| std::ptr::eq(actual, target))
    );
    let confirm = &page.ivars().fixture_clear_confirmation;
    confirm.set(Some(|alert| {
        let scope = alert.informativeText().to_string();
        assert!(scope.contains("所有页") && scope.contains("筛选条件以外"));
        let buttons = alert.buttons();
        assert_eq!(buttons.objectAtIndex(0).title().to_string(), "取消");
        assert_eq!(buttons.objectAtIndex(1).title().to_string(), "清空全部历史");
        NSAlertFirstButtonReturn
    }));
    menu.performActionForItemAtIndex(clear_index);
    assert!(confirm.get().is_none());
    assert_eq!(controls.text.string().to_string(), selected_body);
    assert_eq!(
        controls.position.stringValue().to_string(),
        "第 1 / 1 页  ·  共 7 条"
    );
    assert_eq!(
        *page.ivars().application_choice.borrow(),
        ApplicationChoice::Bundle("com.example.Notes".to_owned())
    );
    assert!(
        !controls.application_chip.isHidden()
            && controls
                .application_chip_label
                .stringValue()
                .to_string()
                .starts_with("应用：Notes")
    );
    assert_eq!(
        owner
            .ivars()
            .controller
            .borrow()
            .as_ref()
            .unwrap()
            .list_recent_dictations(20)
            .len(),
        14
    );
    confirm.set(Some(|_| NSAlertSecondButtonReturn));
    menu.performActionForItemAtIndex(clear_index);
    assert!(confirm.get().is_none());
    assert_eq!(controls.position.stringValue().to_string(), "共 0 条");
    assert_eq!(
        controls.retention.stringValue().to_string(),
        "已删除 14 条历史记录"
    );
    assert_eq!(
        *page.ivars().application_choice.borrow(),
        ApplicationChoice::Any
    );
    assert_eq!(page.ivars().delivery_choice.get(), None);
    assert!(controls.application_chip.isHidden() && controls.delivery_chip.isHidden());
    assert!(controls.panel.isHidden());
    {
        let options = page.ivars().application_options.borrow();
        assert_eq!(options.len(), 1);
        assert_eq!(options[0].title, ALL_APPLICATIONS);
        assert_eq!(options[0].count, 0);
        assert_eq!(page.ivars().application_rows.borrow().len(), 1);
    }
    assert!(!controls.next.isEnabled() && !controls.previous.isEnabled());
    assert!(controls.detail.isHidden() && page.ivars().entries.borrow().is_empty());
    assert!(
        owner
            .ivars()
            .controller
            .borrow()
            .as_ref()
            .unwrap()
            .list_recent_dictations(20)
            .is_empty()
    );
    assert!(!window.isVisible() && !window.isKeyWindow());
    window.close();
    println!("PASS native history one page of 13, selection after insertion and empty after clear");
}

pub(in crate::app) fn run(mtm: MainThreadMarker, output: &Path) {
    let owner = Delegate::new(mtm);
    let domain = NSString::from_str(&format!(
        "voiceport.history.fixture.{}",
        uuid::Uuid::new_v4()
    ));
    let defaults =
        NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&domain)).unwrap();
    struct RemoveDefaults<'a>(&'a NSUserDefaults, &'a NSString);
    impl Drop for RemoveDefaults<'_> {
        fn drop(&mut self) {
            self.0.removePersistentDomainForName(self.1);
        }
    }
    let _remove_defaults = RemoveDefaults(&defaults, &domain);
    let legacy_key = ns_string!("keepRecentDictations");
    assert!(defaults.objectForKey(legacy_key).is_none());
    let mut source =
        SyntheticDictations::with_controller(Delegate::load_controller_preferences(&defaults));
    *owner.ivars().controller.borrow_mut() = Some(Controller::new());
    let frame = rect(0., 0., 516., 408.);
    let page = HistoryPage::build(&owner, frame);
    let controls = page.controls();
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
    window.setInitialFirstResponder(Some(keys[0]));
    assert!(!window.isVisible() && !window.isKeyWindow());
    assert_eq!(controls.empty.stringValue().to_string(), "暂无听写记录");
    assert!(!controls.clear.isEnabled());
    assert!(controls.rows.iter().all(|row| row.isHidden()));

    source.set_focus_safe(false);
    let (unsafe_focus, _) = source.begin(true, false);
    page.refresh(&source.controller);
    assert!(!controls.clear.isEnabled());
    source.finish(unsafe_focus, "不符合保留条件");
    source.set_focus_safe(true);

    let (pending, target) = source.begin(true, true);
    page.refresh(&source.controller);
    assert!(!controls.empty.isHidden());
    assert!(controls.rows.iter().all(|row| row.isHidden()));
    assert!(
        controls.clear.isEnabled(),
        "clear must reach the first pending entry"
    );
    assert!(window.makeFirstResponder(Some(&controls.more)));
    with_controller(&owner, &mut source, || {
        page.clear_with(&controls.clear, |_| NSAlertSecondButtonReturn)
    });
    assert!(!page.has_focus(&controls.more));
    assert!(!controls.clear.isEnabled());
    source.finish(pending, "首轮清空后完成");
    page.refresh(&source.controller);
    assert_eq!(target.borrow().snapshot.text, "A首轮清空后完成B");
    assert_eq!(target.borrow().writes, 1);
    assert!(!controls.empty.isHidden() && !controls.clear.isEnabled());
    assert!(
        source
            .controller
            .list_recent_dictations(PAGE_SIZE)
            .is_empty()
    );
    println!(
        "workbench recent dictations: cleared first retention candidate without cancelling dictation or delivery"
    );

    let (first, target) = source.begin(true, true);
    target.borrow_mut().confirm = false;
    source.finish(first, "第一条🙂");
    page.refresh(&source.controller);
    let first_id = page.ivars().entries.borrow()[0].id.clone();
    let title = row_title(controls, 0);
    assert!(
        title.starts_with("第一条🙂") && title.contains("等待确认"),
        "{title:?}"
    );
    assert!(!controls.rows[0].isHidden() && controls.rows[1].isHidden());
    assert!(controls.detail.isHidden());
    assert!(window.makeFirstResponder(Some(&controls.rows[0])));
    with_controller(&owner, &mut source, || click(&controls.rows[0]));
    assert_eq!(controls.text.string().to_string(), "第一条🙂");
    assert!(
        controls
            .context
            .stringValue()
            .to_string()
            .starts_with(UNKNOWN_APPLICATION)
    );
    assert_eq!(
        page.ivars().selection.borrow().as_deref(),
        Some(first_id.as_str())
    );
    target.borrow_mut().confirm = true;
    source.poll();
    page.refresh(&source.controller);
    assert_eq!(page.ivars().entries.borrow()[0].id, first_id);
    let title = row_title(controls, 0);
    assert!(
        title.starts_with("第一条🙂") && title.contains("已写入"),
        "{title:?}"
    );
    assert_eq!(controls.text.string().to_string(), "第一条🙂");
    assert_eq!(target.borrow().writes, 1);

    for (from, to) in keys.iter().zip(keys.iter().cycle().skip(1)) {
        assert_eq!(unsafe { from.nextKeyView() }.as_deref(), Some(*to));
        assert_eq!(unsafe { to.previousKeyView() }.as_deref(), Some(*from));
    }
    assert_eq!(
        unsafe { controls.rows[0].nextValidKeyView() }.as_deref(),
        Some(&***controls.text)
    );
    assert!(window.makeFirstResponder(Some(&controls.text)));
    assert!(page.has_focus(&controls.text));
    let mut clipboard = Vec::new();
    for _ in 0..2 {
        page.copy_with(&source.controller, &controls.copy, |text| {
            clipboard.push(text.to_owned());
            true
        });
    }
    assert_eq!(clipboard, ["第一条🙂"]);
    assert_eq!(target.borrow().writes, 1);
    assert_eq!(controls.feedback.stringValue().to_string(), "已复制");
    assert_eq!(
        unsafe { controls.text.nextKeyView() }.as_deref(),
        Some(&***controls.copy)
    );

    with_controller(&owner, &mut source, || {
        controls.search.setStringValue(ns_string!("没有这段文字"));
        apply_filter(&controls.search);
        assert_eq!(
            controls.empty.stringValue().to_string(),
            "没有符合筛选条件的听写"
        );
        assert!(!controls.empty.isHidden() && controls.clear.isEnabled());
        assert!(controls.rows[0].isHidden() && controls.copy.isHidden());
        assert!(controls.text.string().is_empty());

        let cell = controls
            .search
            .cell()
            .unwrap()
            .downcast::<NSSearchFieldCell>()
            .unwrap();
        let cancel = cell.cancelButtonCell().unwrap();
        unsafe { cancel.performClick(Some(&controls.search)) };
        assert!(controls.search.stringValue().is_empty());
        assert_eq!(page.ivars().entries.borrow()[0].id, first_id);
        let title = row_title(controls, 0);
        assert!(
            title.starts_with("第一条🙂") && title.contains("已写入"),
            "{title:?}"
        );
        assert!(controls.detail.isHidden() && controls.copy.isHidden());

        choose_delivery(&page, 4);
        assert!(controls.rows[0].isHidden());
        choose_delivery(&page, 1);
        controls.search.setStringValue(ns_string!("  第一条🙂  "));
        apply_filter(&controls.search);
        assert_eq!(page.ivars().entries.borrow()[0].id, first_id);
        assert!(controls.detail.isHidden());
        click(&controls.rows[0]);
        assert_eq!(controls.text.string().to_string(), "第一条🙂");
        assert!(!controls.copy.isHidden() && controls.copy.isEnabled());
        if NSApplication::sharedApplication(mtm).isFullKeyboardAccessEnabled() {
            assert_eq!(
                unsafe { controls.text.nextValidKeyView() }.as_deref(),
                Some(&***controls.copy)
            );
        }
        unsafe { cancel.performClick(Some(&controls.search)) };
        choose_delivery(&page, 0);
    });
    println!(
        "workbench recent dictations: search and status filters, native cancellation, explicit selection and copy reachability"
    );

    for (count, text) in ["第二条", "第三条", "第四条", "第五条"]
        .into_iter()
        .enumerate()
    {
        let (generation, _) = source.begin(true, false);
        source.finish(generation, text);
        page.refresh(&source.controller);
        assert_eq!(
            controls.rows.iter().filter(|row| !row.isHidden()).count(),
            count + 2
        );
        assert_eq!(
            page.ivars().selection.borrow().as_deref(),
            Some(first_id.as_str())
        );
        assert_eq!(controls.text.string().to_string(), "第一条🙂");
    }
    for index in 6..=PAGE_SIZE {
        let (generation, _) = source.begin(true, false);
        source.finish(generation, &format!("第 {index} 条"));
        page.refresh(&source.controller);
        assert_eq!(
            controls.rows.iter().filter(|row| !row.isHidden()).count(),
            index
        );
        assert_eq!(
            page.ivars().selection.borrow().as_deref(),
            Some(first_id.as_str())
        );
        assert_eq!(controls.text.string().to_string(), "第一条🙂");
    }
    assert_eq!(
        controls.position.stringValue().to_string(),
        "第 1 / 1 页  ·  共 20 条"
    );
    assert!(!controls.previous.isEnabled() && !controls.next.isEnabled());
    let (overflow, _) = source.begin(true, false);
    source.finish(overflow, &"a".repeat(16 * 1024 + 1));
    page.refresh(&source.controller);
    assert_eq!(page.ivars().entries.borrow().len(), PAGE_SIZE);
    assert_eq!(
        controls.rows.iter().filter(|row| !row.isHidden()).count(),
        PAGE_SIZE
    );
    let title = row_title(controls, 0);
    let mut lines = title.lines();
    let preview = lines.next().unwrap();
    assert!(
        preview.ends_with('…') && preview.chars().count() < 256,
        "{preview:?}"
    );
    let label = NSAccessibility::accessibilityLabel(&*controls.rows[0])
        .unwrap()
        .to_string();
    assert!(
        label.starts_with(&format!("{}，", "a".repeat(PREVIEW_BYTES))),
        "{label:?}"
    );
    assert!(
        lines.next().is_some_and(|line| line.contains("未投递")),
        "{title:?}"
    );
    assert!(lines.next().is_none(), "{title:?}");
    assert_eq!(
        controls.position.stringValue().to_string(),
        "第 1 / 2 页  ·  共 21 条"
    );
    assert!(!controls.previous.isEnabled() && controls.next.isEnabled());
    assert!(
        source
            .controller
            .recent_dictation_metadata(&first_id)
            .is_some()
    );
    assert!(controls.detail.isHidden() && controls.text.string().is_empty());
    assert!(page.has_focus(&controls.search) || controls.search.currentEditor().is_some());
    with_controller(&owner, &mut source, || click(&controls.rows[0]));
    assert_eq!(
        controls.text.string().to_string(),
        "a".repeat(16 * 1024 + 1)
    );
    assert!(!controls.copy.isHidden());
    let long_body = "a".repeat(16 * 1024 + 1);
    let expected = page.ivars().selection.borrow().clone();
    page.setFrameSize(NSSize::new(800., 480.));
    assert_eq!(*page.ivars().selection.borrow(), expected);
    assert!(controls.list.frame().max().x < controls.detail.frame().min().x);
    assert!(
        page.copy_with(&source.controller, &controls.copy, |text| text == long_body)
            .is_some()
    );
    assert_eq!(controls.feedback.stringValue().to_string(), "已复制");
    page.setFrameSize(frame.size);
    assert!(!controls.copy.isEnabled());
    assert_eq!(controls.feedback.stringValue().to_string(), "已复制");
    assert_eq!(controls.text.string().to_string(), long_body);
    with_controller(&owner, &mut source, || {
        click(&controls.next);
        assert_eq!(page.ivars().page.get(), 1);
        assert_eq!(page.ivars().entries.borrow().len(), 1);
        assert_eq!(
            controls.position.stringValue().to_string(),
            "第 2 / 2 页  ·  共 21 条"
        );
        assert!(controls.previous.isEnabled() && !controls.next.isEnabled());
        assert!(controls.detail.isHidden() && controls.text.string().is_empty());
        assert!(controls.copy.isHidden() && controls.feedback.stringValue().is_empty());
        click(&controls.rows[0]);
        assert_eq!(controls.text.string().to_string(), "第一条🙂");
        assert!(controls.copy.isEnabled());
        click(&controls.previous);
        assert_eq!(page.ivars().page.get(), 0);
        assert_eq!(page.ivars().entries.borrow().len(), PAGE_SIZE);
        assert!(controls.detail.isHidden());
        click(&controls.next);
        assert_eq!(page.ivars().page.get(), 1);
        click(&controls.rows[0]);
        click(&controls.quick_filters[0]);
        assert_eq!(page.ivars().page.get(), 0);
        assert_eq!(page.ivars().entries.borrow().len(), PAGE_SIZE);
        assert!(controls.detail.isHidden() && controls.copy.isHidden());
        controls.search.setStringValue(ns_string!("第二条"));
        apply_filter(&controls.search);
        click(&controls.rows[0]);
        assert_eq!(controls.text.string().to_string(), "第二条");
        set_hovered(&controls.rows[0], true);
        page.setHidden(true);
    });
    assert!(!is_hovered(&controls.rows[0]));
    assert!(controls.text.string().is_empty() && controls.detail.isHidden());
    assert!(controls.search.stringValue().is_empty());
    assert_eq!(page.ivars().delivery_choice.get(), None);
    assert_eq!(
        *page.ivars().application_choice.borrow(),
        ApplicationChoice::Any
    );
    assert!(controls.application_chip.isHidden() && controls.delivery_chip.isHidden());
    assert!(controls.panel.isHidden());
    with_controller(&owner, &mut source, || page.setHidden(false));
    assert!(!controls.rows[0].isHidden() && controls.detail.isHidden());

    let (in_flight, _) = source.begin(true, false);
    assert!(window.makeFirstResponder(Some(&controls.more)));
    with_controller(&owner, &mut source, || {
        controls.search.setStringValue(ns_string!("无匹配"));
        apply_filter(&controls.search);
        choose_delivery(&page, 2);
        page.clear_with(&controls.clear, |_| NSAlertSecondButtonReturn);
    });
    assert!(!page.has_focus(&controls.more));
    assert!(
        !controls.clear.isEnabled()
            && !controls.search.isEnabled()
            && !controls.application_filter.isEnabled()
            && !controls.delivery_filter.isEnabled()
    );
    assert!(controls.search.stringValue().is_empty());
    assert_eq!(page.ivars().delivery_choice.get(), None);
    assert_eq!(
        *page.ivars().application_choice.borrow(),
        ApplicationChoice::Any
    );
    assert!(controls.application_chip.isHidden() && controls.delivery_chip.isHidden());
    assert!(controls.panel.isHidden());
    assert_eq!(controls.empty.stringValue().to_string(), "暂无听写记录");
    source.finish(in_flight, "清空前开始");
    assert!(
        source
            .controller
            .list_recent_dictations(PAGE_SIZE)
            .is_empty()
    );

    let (confirming, receiver) = source.begin(true, true);
    receiver.borrow_mut().confirm = false;
    source.finish(confirming, "清空前等待确认");
    page.refresh(&source.controller);
    assert!(row_title(controls, 0).contains("等待确认"));
    with_controller(&owner, &mut source, || {
        page.clear_with(&controls.clear, |_| NSAlertSecondButtonReturn)
    });
    receiver.borrow_mut().confirm = true;
    source.poll();
    page.refresh(&source.controller);
    assert_eq!(
        source
            .controller
            .gui_dictation_receipt()
            .unwrap()
            .delivery
            .state,
        voiceport_control::DeliveryState::Confirmed
    );
    assert_eq!(receiver.borrow().writes, 1);
    assert!(!controls.clear.isEnabled() && controls.rows.iter().all(|row| row.isHidden()));
    assert!(page.ivars().entries.borrow().is_empty());
    println!("workbench recent dictations: late confirmation did not restore cleared history");

    use crate::{
        local_models::{CHATGPT, Entry, SessionSource},
        plugin_runtime::Snapshot,
        plugins::{Source, Store},
    };
    let (editor, first_target) = source.begin_in_application("com.example.Editor", false);
    source.finish(editor, "两个应用的相同听写");
    let plugin = Source {
        id: "fixture-http".into(),
        name: "合成 HTTP 来源".into(),
        plugin_id: crate::plugins::HTTP.into(),
        plugin_version: "1".into(),
        enabled: true,
        config: [
            ("endpoint".into(), "http://127.0.0.1:9/transcribe".into()),
            ("model".into(), "fixture".into()),
        ]
        .into(),
        credential_refs: Default::default(),
    };
    let snapshot = Snapshot::configured(&Store::default(), &plugin).unwrap();
    source.controller.source_id = plugin.id.clone();
    source.controller.catalog.entries.push(Entry {
        id: plugin.id,
        title: plugin.name,
        detail: String::new(),
        source: Ok(SessionSource::Plugin(Box::new(snapshot))),
    });
    let (notes, second_target) = source.begin_in_application("com.example.Notes", false);
    source.controller.source_id = CHATGPT.into();
    source.finish(notes, "两个应用的相同听写");
    assert_eq!(
        (first_target.borrow().writes, second_target.borrow().writes),
        (0, 0)
    );
    page.refresh(&source.controller);
    {
        let options = page.ivars().application_options.borrow();
        assert_eq!(options.len(), 3);
        let summary: Vec<(&str, Option<&str>, usize)> = options
            .iter()
            .map(|option| {
                (
                    option.title.as_str(),
                    option.subtitle.as_deref(),
                    option.count,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (ALL_APPLICATIONS, None, 2),
                ("Notes", Some("com.example.Notes"), 1),
                ("Editor", Some("com.example.Editor"), 1),
            ]
        );
    }
    assert!(controls.context.isHidden());
    with_controller(&owner, &mut source, || {
        controls.search.setStringValue(ns_string!("相同听写"));
        apply_filter(&controls.search);
        click(&controls.quick_filters[0]);
        assert_eq!(
            page.ivars().delivery_choice.get(),
            Some(HistoryDelivery::NotSent)
        );
        assert!(controls.quick_filters[0].ivars().active.get());
        assert_eq!(page.ivars().entries.borrow().len(), 2);
        for (bundle, origin) in [
            ("com.example.Notes", "合成 HTTP 来源"),
            ("com.example.Editor", "ChatGPT"),
        ] {
            choose_application_bundle(&page, Some(bundle));
            assert!(controls.rows[1].isHidden() && controls.context.isHidden());
            click(&controls.rows[0]);
            let context = controls.context.stringValue().to_string();
            assert!(context.contains(bundle) && context.contains(origin));
            let slot = owner.ivars().controller.borrow();
            page.copy_with(slot.as_ref().unwrap(), &controls.copy, |text| {
                assert_eq!(text, "两个应用的相同听写");
                true
            });
        }
        page.clear_with(&controls.clear, |_| NSAlertSecondButtonReturn);
    });
    assert_eq!(
        *page.ivars().application_choice.borrow(),
        ApplicationChoice::Any
    );
    assert_eq!(page.ivars().delivery_choice.get(), None);
    assert!(controls.application_chip.isHidden() && controls.delivery_chip.isHidden());
    assert!(controls.panel.isHidden());
    {
        let options = page.ivars().application_options.borrow();
        assert_eq!(options.len(), 1);
        assert_eq!(options[0].title, ALL_APPLICATIONS);
        assert_eq!(options[0].count, 0);
    }
    assert!(controls.context.isHidden() && controls.context.stringValue().is_empty());
    assert!(controls.context.toolTip().is_none() && controls.text.string().is_empty());
    assert!(page.ivars().entries.borrow().is_empty());
    println!(
        "workbench recent dictations: same panel-only text by app, frozen source, in-memory copy and clear removes metadata"
    );

    page.refresh(&source.controller);
    let mut pending_receipt = None;
    for index in 0..9 {
        let bundle = format!("com.example.FilterApp{index}");
        if index == 8 {
            let (generation, target) = source.begin_in_application(&bundle, true);
            target.borrow_mut().confirm = false;
            source.finish(generation, &format!("长列表第 {index} 条"));
            pending_receipt = Some(target);
        } else {
            let (generation, _) = source.begin_in_application(&bundle, false);
            source.finish(generation, &format!("长列表第 {index} 条"));
        }
    }
    page.refresh(&source.controller);
    assert_eq!(page.ivars().application_options.borrow().len(), 10);
    with_controller(&owner, &mut source, || {
        assert!(window.makeFirstResponder(Some(&controls.search)));
        assert!(controls.search.currentEditor().is_some());
        click(&controls.application_filter);
        assert_eq!(
            page.ivars().open_panel.get(),
            Some(FilterPanelKind::Application)
        );
        assert!(
            controls.panel_search.currentEditor().is_some(),
            "opening the application panel must focus its search field editor"
        );
        assert!(page.panel_search_has_focus());
        assert!(page.ivars().panel_monitor.borrow().is_some());
        assert!(
            window
                .firstResponder()
                .is_none_or(|responder| responder.downcast::<NSWindow>().is_err()),
            "opening the panel must not leave NSWindow as first responder"
        );
        send_key(&window, KEY_CODE_ESCAPE, "\u{1b}");
        assert!(controls.panel.isHidden());
        assert_eq!(page.ivars().open_panel.get(), None);
        assert!(
            controls.search.currentEditor().is_some(),
            "Esc from the panel search editor must restore the previous search editor"
        );
        assert!(page.ivars().panel_monitor.borrow().is_none());
        window.makeFirstResponder(None);
        assert!(
            window
                .firstResponder()
                .is_some_and(|r| r.downcast::<NSWindow>().is_ok())
        );
        click(&controls.application_filter);
        assert_eq!(
            page.ivars().open_panel.get(),
            Some(FilterPanelKind::Application)
        );
        assert!(controls.panel_search.currentEditor().is_some());
        send_key(&window, KEY_CODE_ESCAPE, "\u{1b}");
        assert!(controls.panel.isHidden());
        assert!(
            page.has_focus(&controls.application_filter),
            "Esc with no prior view must focus the filter trigger"
        );
        click(&controls.application_filter);
        assert_eq!(
            page.ivars().open_panel.get(),
            Some(FilterPanelKind::Application)
        );
        assert_eq!(page.ivars().application_rows.borrow().len(), 10);
        assert_eq!(
            controls.application_document.frame().size.height,
            10. * APPLICATION_OPTION_PITCH
        );
        assert!(
            controls.application_document.frame().size.height
                > controls.application_scroll.frame().size.height
        );
        assert_eq!(
            controls.application_scroll.frame().size.height,
            APPLICATION_VISIBLE_ROWS as f64 * APPLICATION_OPTION_PITCH
        );
        let clip = controls.application_scroll.contentView();
        clip.scrollToPoint(NSPoint::new(0., 5. * APPLICATION_OPTION_PITCH));
        controls.application_scroll.reflectScrolledClipView(&clip);
        assert_eq!(clip.bounds().origin.y, 5. * APPLICATION_OPTION_PITCH);
    });
    {
        let clip = controls.application_scroll.contentView();
        let row_pointers: Vec<*const OptionRowButton> = page
            .ivars()
            .application_rows
            .borrow()
            .iter()
            .map(|row| &*row.button as *const OptionRowButton)
            .collect();
        let cache_len = page.ivars().application_cache.borrow().len();
        for index in 0..9 {
            assert!(
                page.ivars()
                    .application_cache
                    .borrow()
                    .contains_key(&format!("com.example.FilterApp{index}")),
                "resolved application FilterApp{index} must be cached"
            );
        }
        let revision_before = source.controller.history_revision();
        pending_receipt
            .take()
            .expect("pending receipt target")
            .borrow_mut()
            .confirm = true;
        source.poll();
        assert_ne!(source.controller.history_revision(), revision_before);
        page.refresh(&source.controller);
        assert_eq!(
            clip.bounds().origin.y,
            5. * APPLICATION_OPTION_PITCH,
            "receipt-only revision refresh must preserve panel scroll"
        );
        {
            let rows = page.ivars().application_rows.borrow();
            assert_eq!(rows.len(), 10);
            for (index, row) in rows.iter().enumerate() {
                assert!(
                    std::ptr::eq(&*row.button, row_pointers[index]),
                    "receipt-only refresh must reuse application row {index}"
                );
            }
        }
        assert_eq!(
            page.ivars().application_cache.borrow().len(),
            cache_len,
            "receipt-only refresh must not resolve applications again"
        );
        clip.scrollToPoint(NSPoint::new(0., 20.));
        controls.application_scroll.reflectScrolledClipView(&clip);
        assert_eq!(clip.bounds().origin.y, 20.);
        let (extra_generation, _) = source.begin_in_application("com.example.FilterApp8", false);
        source.finish(extra_generation, "长列表追加");
        page.refresh(&source.controller);
        assert_eq!(
            clip.bounds().origin.y,
            0.,
            "count refresh must keep a partially visible selected option fully visible"
        );
        assert_eq!(page.ivars().application_cache.borrow().len(), cache_len);
        {
            let options = page.ivars().application_options.borrow();
            assert_eq!(options.len(), 10);
            assert_eq!(
                options
                    .iter()
                    .find(|option| option.subtitle.as_deref() == Some("com.example.FilterApp8"))
                    .unwrap()
                    .count,
                2
            );
        }
        // Rebuild application rows while a row has keyboard focus; the rebuilt
        // row with the same choice must regain focus and keep handling keys.
        send_key(&window, KEY_CODE_DOWN, "\u{f701}");
        send_key(&window, KEY_CODE_DOWN, "\u{f701}");
        let (focused_choice, old_focused) = {
            let rows = page.ivars().application_rows.borrow();
            let options = page.ivars().application_options.borrow();
            assert!(
                page.has_focus(&rows[1].button),
                "two Down presses must focus the second application row"
            );
            (options[1].choice.clone(), rows[1].button.clone())
        };
        let (focus_generation, _) = source.begin_in_application("com.example.FilterApp8", false);
        source.finish(focus_generation, "聚焦重建追加");
        page.refresh(&source.controller);
        assert_eq!(
            page.ivars().open_panel.get(),
            Some(FilterPanelKind::Application)
        );
        assert!(!controls.panel.isHidden());
        assert!(
            window
                .firstResponder()
                .is_some_and(|responder| responder.downcast::<NSWindow>().is_err()),
            "row rebuild must not leave NSWindow as first responder"
        );
        {
            let rows = page.ivars().application_rows.borrow();
            let options = page.ivars().application_options.borrow();
            let index = options
                .iter()
                .position(|option| option.choice == focused_choice)
                .expect("focused application choice after rebuild");
            assert_eq!(options[index].count, 3);
            assert!(
                !std::ptr::eq(&*rows[index].button, &*old_focused),
                "count refresh must rebuild application rows"
            );
            assert!(
                page.has_focus(&rows[index].button),
                "row rebuild must restore focus to the matching application row"
            );
        }
        send_key(&window, KEY_CODE_DOWN, "\u{f701}");
        assert!(
            page.has_focus(&page.ivars().application_rows.borrow()[2].button),
            "Down must move focus after a row rebuild"
        );
        send_key(&window, KEY_CODE_UP, "\u{f700}");
        assert!(page.has_focus(&page.ivars().application_rows.borrow()[1].button));
        send_key(&window, KEY_CODE_UP, "\u{f700}");
        send_key(&window, KEY_CODE_UP, "\u{f700}");
        assert!(
            controls.panel_search.currentEditor().is_some(),
            "Up must return focus to the panel search editor"
        );
        // A row rebuild while the panel search is being edited must keep the
        // field editor and its insertion point instead of selecting all text.
        for ch in ["F", "i", "l", "t", "e", "r"] {
            send_key(&window, 0, ch);
        }
        assert_eq!(controls.panel_search.stringValue().to_string(), "Filter");
        let editor = controls
            .panel_search
            .currentEditor()
            .expect("panel search field editor")
            .downcast::<NSTextView>()
            .expect("panel search editor is a text view");
        assert_eq!(
            NSTextInputClient::selectedRange(&*editor),
            NSRange::new(6, 0)
        );
        let (edit_generation, _) = source.begin_in_application("com.example.FilterApp8", false);
        source.finish(edit_generation, "搜索编辑态重建追加");
        page.refresh(&source.controller);
        assert_eq!(
            page.ivars().open_panel.get(),
            Some(FilterPanelKind::Application)
        );
        assert!(controls.panel_search.currentEditor().is_some());
        let editor = controls
            .panel_search
            .currentEditor()
            .expect("panel search field editor after rebuild")
            .downcast::<NSTextView>()
            .expect("panel search editor is a text view after rebuild");
        assert_eq!(
            NSTextInputClient::selectedRange(&*editor),
            NSRange::new(6, 0),
            "row rebuild must preserve the panel search insertion range"
        );
        assert!(
            window
                .firstResponder()
                .is_some_and(|responder| responder.downcast::<NSWindow>().is_err()),
            "row rebuild must keep the panel search editor"
        );
        send_key(&window, 0, "Z");
        assert_eq!(
            controls.panel_search.stringValue().to_string(),
            "FilterZ",
            "typing after a row rebuild must append to the query"
        );
        controls.panel_search.setStringValue(ns_string!(""));
        apply_filter(&controls.panel_search);
    }
    with_controller(&owner, &mut source, || {
        let clip = controls.application_scroll.contentView();
        controls
            .panel_search
            .setStringValue(ns_string!("FilterApp7"));
        apply_filter(&controls.panel_search);
        assert_eq!(clip.bounds().origin.y, 0.);
        {
            let rows = page.ivars().application_rows.borrow();
            assert_eq!(rows.iter().filter(|row| !row.button.isHidden()).count(), 1);
            assert!(!rows[2].button.isHidden());
            assert_eq!(rows[2].button.frame().origin.y, 0.);
        }
        assert_eq!(
            controls.application_document.frame().size.height,
            APPLICATION_OPTION_PITCH
        );
        controls
            .panel_search
            .setStringValue(ns_string!("com.example.FilterApp3"));
        apply_filter(&controls.panel_search);
        {
            let rows = page.ivars().application_rows.borrow();
            assert!(!rows[6].button.isHidden());
            assert_eq!(rows.iter().filter(|row| !row.button.isHidden()).count(), 1);
        }
        controls.panel_search.setStringValue(ns_string!("不存在"));
        apply_filter(&controls.panel_search);
        assert!(!controls.panel_empty.isHidden());
        assert_eq!(controls.application_document.frame().size.height, 1.);
        controls.panel_search.setStringValue(ns_string!(""));
        apply_filter(&controls.panel_search);
        assert!(controls.panel_empty.isHidden());
        let row = page.ivars().application_rows.borrow()[2].button.clone();
        let row: &NSButton = &row;
        click(row);
        assert!(controls.panel.isHidden());
        assert_eq!(page.ivars().entries.borrow().len(), 1);
        assert_eq!(
            controls.application_chip_label.stringValue().to_string(),
            "应用：FilterApp7  ×"
        );
        assert_chip_label_fits(&controls.application_chip_label, "FilterApp7 application");
        assert_eq!(
            controls.position.stringValue().to_string(),
            "第 1 / 1 页  ·  共 1 条"
        );
        click(&controls.application_chip);
        assert_eq!(page.ivars().entries.borrow().len(), 12);
        assert_eq!(
            controls.position.stringValue().to_string(),
            "第 1 / 1 页  ·  共 12 条"
        );

        // Real key events and first-responder paths operate the panel without a mouse.
        window.makeFirstResponder(None);
        click(&controls.application_filter);
        assert_eq!(
            page.ivars().open_panel.get(),
            Some(FilterPanelKind::Application)
        );
        assert!(controls.panel_search.currentEditor().is_some());
        for ch in ["F", "i", "l", "t", "e", "r", "A", "p", "p", "7"] {
            send_key(&window, 0, ch);
        }
        assert_eq!(
            controls.panel_search.stringValue().to_string(),
            "FilterApp7",
            "character key events must reach the focused panel search editor"
        );
        {
            let rows = page.ivars().application_rows.borrow();
            assert_eq!(rows.iter().filter(|row| !row.button.isHidden()).count(), 1);
            assert!(!rows[2].button.isHidden());
        }
        send_key(&window, KEY_CODE_DOWN, "\u{f701}");
        assert!(
            page.has_focus(&page.ivars().application_rows.borrow()[2].button),
            "Down must move focus from search into the visible option"
        );
        send_key(&window, KEY_CODE_RETURN, "\r");
        assert!(controls.panel.isHidden());
        assert_eq!(
            *page.ivars().application_choice.borrow(),
            ApplicationChoice::Bundle("com.example.FilterApp7".to_owned())
        );
        assert!(page.has_focus(&controls.application_filter));
        click(&controls.application_chip);
        assert_eq!(page.ivars().entries.borrow().len(), 12);

        // Real Up/Down navigation between search and rows, and Escape back to the trigger.
        window.makeFirstResponder(None);
        click(&controls.application_filter);
        assert!(page.panel_search_has_focus());
        {
            let rows = page.ivars().application_rows.borrow();
            let first: &NSView = &rows[0].button;
            let second: &NSView = &rows[1].button;
            let last: &NSView = &rows[rows.len() - 1].button;
            let delivery_first: &NSView = &controls.delivery_rows[0].button;
            assert_eq!(
                unsafe { controls.panel_search.nextKeyView() }.as_deref(),
                Some(first),
                "panel search must tab into the first application option"
            );
            assert_eq!(
                unsafe { first.previousKeyView() }.as_deref(),
                Some(&*controls.panel_search as &NSView)
            );
            assert_eq!(unsafe { first.nextKeyView() }.as_deref(), Some(second));
            assert_eq!(
                unsafe { last.nextKeyView() }.as_deref(),
                Some(delivery_first)
            );
        }
        send_key(&window, KEY_CODE_DOWN, "\u{f701}");
        assert!(page.has_focus(&page.ivars().application_rows.borrow()[0].button));
        send_key(&window, KEY_CODE_DOWN, "\u{f701}");
        assert!(page.has_focus(&page.ivars().application_rows.borrow()[1].button));
        send_key(&window, KEY_CODE_UP, "\u{f700}");
        assert!(page.has_focus(&page.ivars().application_rows.borrow()[0].button));
        send_key(&window, KEY_CODE_UP, "\u{f700}");
        assert!(controls.panel_search.currentEditor().is_some());
        send_key(&window, KEY_CODE_ESCAPE, "\u{1b}");
        assert!(controls.panel.isHidden());
        assert!(page.has_focus(&controls.application_filter));
        let delivery_first: &NSView = &controls.delivery_rows[0].button;
        assert_eq!(
            unsafe { controls.panel_search.nextKeyView() }.as_deref(),
            Some(delivery_first),
            "closing the application panel must restore the original key loop"
        );

        // Switching from editing the app search to delivery must move focus into the delivery list.
        click(&controls.application_filter);
        assert!(controls.panel_search.currentEditor().is_some());
        click(&controls.delivery_filter);
        assert_eq!(
            page.ivars().open_panel.get(),
            Some(FilterPanelKind::Delivery)
        );
        assert!(
            page.has_focus(&controls.delivery_rows[0].button),
            "switching panels must focus the selected delivery option"
        );
        assert!(
            window
                .firstResponder()
                .is_none_or(|responder| responder.downcast::<NSWindow>().is_err()),
            "switching panels must not leave NSWindow as first responder"
        );
        for _ in 0..4 {
            send_key(&window, KEY_CODE_DOWN, "\u{f701}");
        }
        assert!(page.has_focus(&controls.delivery_rows[4].button));
        send_key(&window, KEY_CODE_RETURN, "\r");
        assert!(controls.panel.isHidden());
        assert_eq!(page.ivars().delivery_choice.get(), DELIVERY_FILTERS[4].0);
        assert!(!controls.delivery_chip.isHidden());
        assert_chip_label_fits(&controls.delivery_chip_label, "NotSent delivery");
        assert!(page.has_focus(&controls.application_filter));
        click(&controls.delivery_chip);
        assert_eq!(page.ivars().delivery_choice.get(), None);

        click(&controls.delivery_filter);
        assert!(page.has_focus(&controls.delivery_rows[0].button));
        send_key(&window, KEY_CODE_ESCAPE, "\u{1b}");
        assert!(controls.panel.isHidden());
        assert!(page.has_focus(&controls.application_filter));
        page.clear_with(&controls.clear, |_| NSAlertSecondButtonReturn);
    });
    assert!(page.ivars().entries.borrow().is_empty());
    assert_eq!(
        *page.ivars().application_choice.borrow(),
        ApplicationChoice::Any
    );

    let (failed, target) = source.begin(true, true);
    target.borrow_mut().snapshot.selection = crate::delivery::model::TextRange {
        location: 2,
        length: 0,
    };
    source.finish(failed, "写入前失败");
    assert_eq!(target.borrow().writes, 0);
    let (unknown, target) = source.begin(true, true);
    target.borrow_mut().confirm = false;
    source.finish(unknown, "等待中的写入");
    page.refresh(&source.controller);
    with_controller(&owner, &mut source, || {
        choose_delivery(&page, 5);
        assert!(row_title(controls, 0).contains("等待确认"));
        click(&controls.rows[0]);
        assert_eq!(controls.text.string().to_string(), "等待中的写入");
    });
    target.borrow_mut().failure = Some(crate::delivery::model::Failure::FocusElementChanged);
    target.borrow_mut().confirm = true;
    source.poll();
    page.refresh(&source.controller);
    assert_eq!(target.borrow().writes, 1);
    assert!(controls.rows[0].isHidden() && controls.detail.isHidden() && controls.copy.isHidden());
    with_controller(&owner, &mut source, || {
        click(&controls.quick_filters[1]);
        assert_eq!(
            page.ivars().delivery_choice.get(),
            Some(HistoryDelivery::Uncertain)
        );
        assert!(controls.quick_filters[1].ivars().active.get());
        assert_eq!(page.ivars().entries.borrow().len(), 1);
        assert!(row_title(controls, 0).contains("无法确认是否完整写入"));
        click(&controls.quick_filters[1]);
        assert_eq!(page.ivars().delivery_choice.get(), None);
        assert!(!controls.quick_filters[1].ivars().active.get());
        for (filter, label) in [(2, "未写入"), (3, "无法确认是否完整写入")] {
            choose_delivery(&page, filter);
            assert!(row_title(controls, 0).contains(label));
            assert!(!controls.rows[0].isHidden() && controls.rows[1].isHidden());
        }
    });

    with_controller(&owner, &mut source, || {
        page.clear_with(&controls.clear, |_| NSAlertSecondButtonReturn)
    });
    let (generation, _) = source.begin(true, false);
    source.finish(generation, "清空后新收录的听写");
    let retained = source.controller.list_recent_dictations(PAGE_SIZE);
    assert_eq!(retained.len(), 1);
    page.refresh(&source.controller);
    with_controller(&owner, &mut source, || {
        click(&controls.rows[0]);
        assert_eq!(controls.text.string().to_string(), "清空后新收录的听写");
        let app = NSApplication::sharedApplication(mtm);
        let reply: NSApplicationTerminateReply =
            unsafe { msg_send![&*owner, applicationShouldTerminate: &*app] };
        assert_eq!(reply, NSApplicationTerminateReply::TerminateNow);
    });
    page.refresh(&source.controller);
    assert_eq!(
        source.controller.list_recent_dictations(PAGE_SIZE),
        retained
    );
    assert!(controls.text.string().is_empty() && controls.detail.isHidden());
    assert!(controls.rows.iter().all(|row| row.isHidden()));
    assert!(!window.isVisible() && !window.isKeyWindow());
    window.close();
    assert!(defaults.objectForKey(legacy_key).is_none());
    defaults.setBool_forKey(false, legacy_key);
    unsafe { defaults.setObject_forKey(Some(ns_string!("en")), ns_string!("language")) };
    let saved_preferences = defaults.persistentDomainForName(&domain).unwrap();
    check_upgraded_workbench(mtm, &defaults, output);
    assert_eq!(
        defaults.persistentDomainForName(&domain).as_deref(),
        Some(&*saved_preferences)
    );
    assert!(defaults.objectForKey(legacy_key).is_some() && !defaults.boolForKey(legacy_key));
    assert_eq!(
        defaults.stringForKey(ns_string!("language")).as_deref(),
        Some(ns_string!("en"))
    );
    defaults.removePersistentDomainForName(&domain);
    assert!(defaults.persistentDomainForName(&domain).is_none());
    println!(
        "workbench recent dictations: fresh and legacy false preferences, five rows, receipt update, clear then recollect, quit hides retained history, local keyboard focus, isolated defaults removed"
    );
}
