//! Exercises the workbench's native history controls in an unshown AppKit window.
use super::*;
use crate::app::{quick_panel::fixture::capture_view, workbench::Page};
use crate::controller::recent_dictations::fixture::SyntheticDictations;
use objc2::AnyThread;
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
    let retries: [&NSControl; 3] = [&controls.search, &controls.delivery, &controls.application];
    for (attempt, retry) in retries.into_iter().enumerate() {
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
        if attempt == 1 {
            controls.delivery.selectItemAtIndex(1);
        } else if attempt == 2 {
            controls
                .application
                .selectItemWithTitle(ns_string!("com.example.VoicePortFixture"));
        }
        apply_filter(retry);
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
            && confirmed_title.contains("已确认"),
        "{confirmed_title:?}"
    );
    let long_title = row_title(controls, 1);
    assert!(
        long_title.starts_with("长篇听写，逐字核对🙂") && long_title.contains("未投递"),
        "{long_title:?}"
    );
    let oldest_title = row_title(controls, 12);
    assert!(
        oldest_title.starts_with("Restart fixture 0") && oldest_title.contains("已确认"),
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
    controls
        .application
        .selectItemWithTitle(ns_string!("com.example.Old"));
    apply_filter(&controls.application);
    assert_eq!(page.ivars().page.get(), 0);
    controls.delivery.selectItemAtIndex(1);
    apply_filter(&controls.delivery);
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
    assert!(!controls.previous.isEnabled() && !controls.next.isEnabled());
    assert_eq!(
        controls.position.stringValue().to_string(),
        "第 1 / 1 页  ·  共 6 条"
    );
    click(&controls.rows[5]);
    assert_eq!(controls.text.string().to_string(), "Restart fixture 0");
    controls.search.setStringValue(ns_string!(""));
    apply_filter(&controls.search);
    controls.application.selectItemAtIndex(0);
    apply_filter(&controls.application);
    controls.delivery.selectItemAtIndex(0);
    apply_filter(&controls.delivery);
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
    page.refresh_from_owner();
    assert!(!controls.previous.isEnabled() && !controls.next.isEnabled());
    assert_eq!(&*page.ivars().entries.borrow(), &expected);
    assert!(controls.rows.iter().take(13).all(|row| !row.isHidden()));
    assert!(controls.rows.iter().skip(13).all(|row| row.isHidden()));
    assert_eq!(
        controls.position.stringValue().to_string(),
        "第 1 / 1 页  ·  共 13 条"
    );
    assert_eq!(controls.list.frame().size.height, 290.);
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
    assert_eq!(controls.list.frame().size.height, 182.);
    assert_eq!(controls.detail.frame().size.height, 66.);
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
    assert_eq!(controls.list.frame().size.height, 182.);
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
    assert_eq!(controls.list.frame().size.height, 290.);
    set_hovered(&controls.rows[10], true);
    page.scroll_list_to_top();
    assert!(
        !is_hovered(&controls.rows[10]),
        "returning to the top must clear stale hover"
    );
    capture_view(window, &content, &output.join("history-3.png"));
    controls
        .application
        .selectItemWithTitle(ns_string!("com.example.Notes"));
    apply_filter(&controls.application);
    assert_eq!(
        controls.position.stringValue().to_string(),
        "第 1 / 1 页  ·  共 7 条"
    );
    assert_eq!(page.ivars().entries.borrow().len(), 7);
    click(&controls.rows[1]);
    let selected_body = controls.text.string().to_string();
    assert!(!selected_body.is_empty());
    assert_eq!(controls.clear.title().to_string(), "清空全部历史");
    page.clear_with(&controls.clear, |alert| {
        let scope = alert.informativeText().to_string();
        assert!(scope.contains("所有页") && scope.contains("筛选条件以外"));
        let buttons = alert.buttons();
        assert_eq!(buttons.objectAtIndex(0).title().to_string(), "取消");
        assert_eq!(buttons.objectAtIndex(1).title().to_string(), "清空全部历史");
        NSAlertFirstButtonReturn
    });
    assert_eq!(controls.text.string().to_string(), selected_body);
    assert_eq!(
        controls.position.stringValue().to_string(),
        "第 1 / 1 页  ·  共 7 条"
    );
    assert_eq!(
        controls
            .application
            .titleOfSelectedItem()
            .unwrap()
            .to_string(),
        "com.example.Notes"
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
    page.clear_with(&controls.clear, |_| NSAlertSecondButtonReturn);
    assert_eq!(controls.position.stringValue().to_string(), "共 0 条");
    assert_eq!(
        controls.retention.stringValue().to_string(),
        "已删除 14 条历史记录"
    );
    assert_eq!(controls.application.indexOfSelectedItem(), 0);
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
    assert!(window.makeFirstResponder(Some(&controls.clear)));
    with_controller(&owner, &mut source, || {
        page.clear_with(&controls.clear, |_| NSAlertSecondButtonReturn)
    });
    assert!(!page.has_focus(&controls.clear));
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
        title.starts_with("第一条🙂") && title.contains("已确认"),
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
            title.starts_with("第一条🙂") && title.contains("已确认"),
            "{title:?}"
        );
        assert!(controls.detail.isHidden() && controls.copy.isHidden());

        controls.delivery.selectItemAtIndex(4);
        apply_filter(&controls.delivery);
        assert!(controls.rows[0].isHidden());
        controls.delivery.selectItemAtIndex(1);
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
        controls.delivery.selectItemAtIndex(0);
        apply_filter(&controls.delivery);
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
        click(&controls.rows[0]);
        assert_eq!(controls.text.string().to_string(), "第一条🙂");
        click(&controls.previous);
        assert_eq!(page.ivars().page.get(), 0);
        assert_eq!(page.ivars().entries.borrow().len(), PAGE_SIZE);
        assert!(controls.detail.isHidden());
        controls.delivery.selectItemAtIndex(4);
        apply_filter(&controls.delivery);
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
    assert_eq!(controls.delivery.indexOfSelectedItem(), 0);
    with_controller(&owner, &mut source, || page.setHidden(false));
    assert!(!controls.rows[0].isHidden() && controls.detail.isHidden());

    let (in_flight, _) = source.begin(true, false);
    assert!(window.makeFirstResponder(Some(&controls.clear)));
    with_controller(&owner, &mut source, || {
        controls.search.setStringValue(ns_string!("无匹配"));
        apply_filter(&controls.search);
        controls.delivery.selectItemAtIndex(2);
        apply_filter(&controls.delivery);
        page.clear_with(&controls.clear, |_| NSAlertSecondButtonReturn);
    });
    assert!(!page.has_focus(&controls.clear));
    assert!(
        !controls.clear.isEnabled()
            && !controls.search.isEnabled()
            && !controls.delivery.isEnabled()
    );
    assert!(controls.search.stringValue().is_empty());
    assert_eq!(controls.delivery.indexOfSelectedItem(), 0);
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
    assert_eq!(controls.application.numberOfItems(), 3);
    assert!(controls.context.isHidden());
    with_controller(&owner, &mut source, || {
        controls.search.setStringValue(ns_string!("相同听写"));
        controls.delivery.selectItemAtIndex(4);
        for (bundle, origin) in [
            ("com.example.Notes", "合成 HTTP 来源"),
            ("com.example.Editor", "ChatGPT"),
        ] {
            controls
                .application
                .selectItemWithTitle(&NSString::from_str(bundle));
            apply_filter(&controls.application);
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
    assert_eq!(controls.application.numberOfItems(), 1);
    assert!(controls.context.isHidden() && controls.context.stringValue().is_empty());
    assert!(controls.context.toolTip().is_none() && controls.text.string().is_empty());
    assert!(page.ivars().entries.borrow().is_empty());
    println!(
        "workbench recent dictations: same panel-only text by app, frozen source, in-memory copy and clear removes metadata"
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
        controls.delivery.selectItemAtIndex(5);
        apply_filter(&controls.delivery);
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
        for (filter, label) in [(2, "明确失败"), (3, "结果不明")] {
            controls.delivery.selectItemAtIndex(filter);
            apply_filter(&controls.delivery);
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
