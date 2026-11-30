//! Exercises the workbench's native history controls in an unshown AppKit window.
use super::*;
use crate::controller::recent_dictations::{MAX_ENTRY_BYTES, fixture::SyntheticDictations};
use objc2::AnyThread;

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

fn apply_filter(control: &NSControl) {
    assert!(unsafe { control.sendAction_to(control.action(), control.target().as_deref()) });
}

fn check_quick_panel_hide(mtm: MainThreadMarker) {
    let owner = Delegate::new(mtm);
    let mut source = SyntheticDictations::new();
    source.controller.set_recent_dictations_enabled(true);
    let (generation, _) = source.begin(true, false);
    let body = "快捷面板隐藏前展开的合成听写🙂";
    source.finish(generation, body);
    let id = source.controller.list_recent_dictations(1).remove(0).id;
    *owner.ivars().controller.borrow_mut() = Some(source.controller);

    let window = owner.prepare_workbench(Some(crate::app::workbench::Page::History));
    let page = owner.ivars().history_page.get().unwrap();
    let controls = page.controls();
    page.refresh_from_owner();
    assert!(!controls.rows[0].isHidden());
    click(&controls.rows[0]);
    let storage = unsafe { controls.text.textStorage() }.unwrap();
    assert_eq!(storage.string().to_string(), body);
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

pub(in crate::app) fn run(mtm: MainThreadMarker) {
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
    let _ = owner
        .ivars()
        .recent_dictations_fixture_defaults
        .set(defaults.clone());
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
    assert_eq!(controls.keep.state(), NSControlStateValueOff);
    assert!(!preference(&defaults));
    assert_eq!(controls.empty.stringValue().to_string(), "最近听写已关闭");
    assert!(!controls.clear.isEnabled());
    assert!(controls.rows.iter().all(|row| row.isHidden()));

    let mut source = SyntheticDictations::new();
    let (started_off, _) = source.begin(true, false);
    with_controller(&owner, &mut source, || click(&controls.keep));
    assert!(source.controller.recent_dictations_enabled() && preference(&defaults));
    source.finish(started_off, "开启前开始");
    page.refresh(&source.controller);
    assert_eq!(
        controls.empty.stringValue().to_string(),
        "本次运行暂无听写记录"
    );
    assert!(!controls.empty.isHidden() && !controls.clear.isEnabled());
    assert!(page.ivars().entries.borrow().is_empty());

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
    with_controller(&owner, &mut source, || click(&controls.clear));
    assert!(page.has_focus(&controls.keep));
    assert!(!controls.clear.isEnabled() && preference(&defaults));
    source.finish(pending, "首轮清空后完成");
    page.refresh(&source.controller);
    assert_eq!(target.borrow().snapshot.text, "A首轮清空后完成B");
    assert_eq!(target.borrow().writes, 1);
    assert!(!controls.empty.isHidden() && !controls.clear.isEnabled());
    assert!(
        source
            .controller
            .list_recent_dictations(MAX_ENTRIES)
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
    assert!(controls.rows[0].title().to_string().contains("等待确认"));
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
    assert!(controls.rows[0].title().to_string().contains("已确认"));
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
        assert!(!controls.rows[0].title().to_string().contains("第一条"));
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
    let (sixth, _) = source.begin(true, false);
    source.finish(sixth, &"a".repeat(MAX_ENTRY_BYTES + 1));
    page.refresh(&source.controller);
    assert_eq!(page.ivars().entries.borrow().len(), MAX_ENTRIES);
    assert_eq!(
        controls.rows.iter().filter(|row| !row.isHidden()).count(),
        MAX_ENTRIES
    );
    assert!(
        source
            .controller
            .recent_dictation_metadata(&first_id)
            .is_none()
    );
    assert!(controls.detail.isHidden() && controls.text.string().is_empty());
    assert!(page.has_focus(&controls.keep));
    with_controller(&owner, &mut source, || click(&controls.rows[0]));
    assert!(controls.text.string().to_string().contains("超过保留上限"));
    assert!(controls.copy.isHidden());
    with_controller(&owner, &mut source, || {
        controls.delivery.selectItemAtIndex(4);
        apply_filter(&controls.delivery);
        controls.search.setStringValue(ns_string!("第二条"));
        apply_filter(&controls.search);
        click(&controls.rows[0]);
        assert_eq!(controls.text.string().to_string(), "第二条");
        page.setHidden(true);
    });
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
        click(&controls.clear);
    });
    assert!(page.has_focus(&controls.keep));
    assert!(
        !controls.clear.isEnabled()
            && !controls.search.isEnabled()
            && !controls.delivery.isEnabled()
    );
    assert!(controls.search.stringValue().is_empty());
    assert_eq!(controls.delivery.indexOfSelectedItem(), 0);
    assert_eq!(
        controls.empty.stringValue().to_string(),
        "本次运行暂无听写记录"
    );
    source.finish(in_flight, "清空前开始");
    assert!(
        source
            .controller
            .list_recent_dictations(MAX_ENTRIES)
            .is_empty()
    );

    let (confirming, receiver) = source.begin(true, true);
    receiver.borrow_mut().confirm = false;
    source.finish(confirming, "清空前等待确认");
    page.refresh(&source.controller);
    assert!(controls.rows[0].title().to_string().contains("等待确认"));
    with_controller(&owner, &mut source, || click(&controls.clear));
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
    let (editor, _) = source.begin_in_application("com.example.Editor");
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
    let (notes, _) = source.begin_in_application("com.example.Notes");
    source.controller.source_id = CHATGPT.into();
    source.finish(notes, "两个应用的相同听写");
    source.set_focus_safe(false);
    let (blocked, _) = source.begin_in_application("com.example.Private");
    source.finish(blocked, "不能保留");
    source.set_focus_safe(true);
    page.refresh(&source.controller);
    assert_eq!(controls.application.numberOfItems(), 3);
    assert!(controls.context.isHidden());
    with_controller(&owner, &mut source, || {
        controls.search.setStringValue(ns_string!("相同听写"));
        controls.delivery.selectItemAtIndex(1);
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
        click(&controls.clear);
    });
    assert_eq!(controls.application.numberOfItems(), 1);
    assert!(controls.context.isHidden() && controls.context.stringValue().is_empty());
    assert!(controls.context.toolTip().is_none() && controls.text.string().is_empty());
    assert!(page.ivars().entries.borrow().is_empty());
    println!(
        "workbench recent dictations: same text by app, frozen source, in-memory copy, unsafe focus excluded and clear removes metadata"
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
        assert!(controls.rows[0].title().to_string().contains("等待确认"));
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
            assert!(controls.rows[0].title().to_string().contains(label));
            assert!(!controls.rows[0].isHidden() && controls.rows[1].isHidden());
        }
    });

    let (generation, _) = source.begin(true, false);
    source.finish(generation, "关闭前完成");
    page.refresh(&source.controller);
    with_controller(&owner, &mut source, || {
        controls.delivery.selectItemAtIndex(4);
        apply_filter(&controls.delivery);
        click(&controls.rows[0]);
        assert_eq!(controls.text.string().to_string(), "关闭前完成");
        click(&controls.keep);
    });
    assert!(!source.controller.recent_dictations_enabled() && !preference(&defaults));
    assert!(controls.text.string().is_empty() && controls.detail.isHidden());
    assert_eq!(controls.empty.stringValue().to_string(), "最近听写已关闭");
    with_controller(&owner, &mut source, || click(&controls.keep));
    assert!(
        source
            .controller
            .list_recent_dictations(MAX_ENTRIES)
            .is_empty()
    );
    assert_eq!(
        controls.empty.stringValue().to_string(),
        "本次运行暂无听写记录"
    );

    let (generation, _) = source.begin(true, false);
    source.finish(generation, "退出前完成");
    page.refresh(&source.controller);
    with_controller(&owner, &mut source, || {
        click(&controls.rows[0]);
        let app = NSApplication::sharedApplication(mtm);
        let reply: NSApplicationTerminateReply =
            unsafe { msg_send![&*owner, applicationShouldTerminate: &*app] };
        assert_eq!(reply, NSApplicationTerminateReply::TerminateNow);
    });
    page.refresh(&source.controller);
    assert!(
        source
            .controller
            .list_recent_dictations(MAX_ENTRIES)
            .is_empty()
    );
    assert!(controls.text.string().is_empty() && controls.detail.isHidden());
    assert!(controls.rows.iter().all(|row| row.isHidden()));
    assert!(!window.isVisible() && !window.isKeyWindow());
    window.close();
    check_quick_panel_hide(mtm);
    println!(
        "workbench recent dictations: opt-in, empty state, five rows, receipt update, in-memory copy, clear, disable, quit and local keyboard focus"
    );
}
