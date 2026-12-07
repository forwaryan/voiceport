use super::*;
use crate::app::update_ui::{UpdateViewPhase, fixture_release};
use std::sync::mpsc;

const WAIT: Duration = Duration::from_secs(2);
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const NEWER: &str = "9000.1.0";

pub(super) fn run(panel: &QuickPanel, d: &Delegate, window: &NSWindow, output: &Path) {
    let home = tempfile::tempdir_in("/private/tmp").unwrap();
    let bundle = home.path().join("Applications/VoicePort.app");
    std::fs::create_dir_all(&bundle).unwrap();
    let (requests, replies) = mpsc::channel();
    d.configure_update_fixture(home.path().to_owned(), bundle, requests);
    assert!(replies.try_recv().is_err());

    panel.set_device("系统默认");
    let height = panel.document.frame().size.height;
    let check_badge = |title: &str| {
        assert!(!panel.update.isHidden());
        assert!(panel.update.isEnabled());
        assert_eq!(panel.update.title().to_string(), title);
        assert_eq!(
            NSAccessibility::accessibilityLabel(&*panel.update)
                .unwrap()
                .to_string(),
            format!("软件更新：{title}")
        );
        let frame = panel.update.frame();
        assert!(frame.origin.x + frame.size.width <= panel.open.frame().origin.x);
        let label_width = panel.update.cell().unwrap().cellSize().width;
        assert!(
            label_width <= frame.size.width,
            "{title} needs {label_width} pt"
        );
        assert_eq!(panel.document.frame().size.height, height);
        assert_eq!(
            window.initialFirstResponder().as_deref(),
            Some(&***primary(panel).1)
        );
        assert_eq!(
            unsafe { panel.update.nextKeyView() }.as_deref(),
            Some(&***panel.open)
        );
    };
    let refresh = |opening| {
        let due = panel.next_update_refresh.get().unwrap();
        panel.refresh_update(d, opening, due);
    };
    let manual_check = || {
        d.click_fixture_update_check();
        assert_eq!(d.update_view_snapshot().phase, UpdateViewPhase::Checking);
        refresh(false);
        check_badge("检查中");
        replies.recv_timeout(WAIT).unwrap()
    };

    d.build_context_menu();
    d.prepare_context_menu();
    let menu = d.ivars().context_menu.get().unwrap();
    let item = d.ivars().update_item.get().unwrap();
    assert!(!item.isHidden() && item.isEnabled());
    assert_eq!(item.title().to_string(), "软件更新…");
    menu.performActionForItemAtIndex(menu.indexOfItem(item));
    let workbench = d
        .ivars()
        .window
        .get()
        .expect("updates entry opened the workbench");
    assert!(!workbench.isVisible() && !workbench.isKeyWindow());
    assert!(replies.try_recv().is_err()); // Navigation does not start a check.
    manual_check().send(Err("合成检查失败。")).unwrap();
    d.wait_for_fixture_update(UpdateViewPhase::CheckFailed);
    refresh(false);
    check_badge("检查失败");
    let complete = manual_check();
    assert!(window.makeFirstResponder(Some(&panel.update)));
    complete.send(Ok(fixture_release(CURRENT, true))).unwrap();
    d.wait_for_fixture_update(UpdateViewPhase::Current);
    refresh(false);
    assert!(panel.update.isHidden());
    assert_eq!(panel.document.frame().size.height, height);
    assert_eq!(window.firstResponder().as_deref(), Some(&****panel.open));
    assert_eq!(
        window.initialFirstResponder().as_deref(),
        Some(&***primary(panel).1)
    );
    capture(panel, window, output, "light-update-current.png");

    manual_check()
        .send(Ok(fixture_release(NEWER, true)))
        .unwrap();
    d.wait_for_fixture_update(UpdateViewPhase::Available);
    refresh(true);
    check_badge("有新版");
    check_viewport(panel, &panel.update);
    capture(panel, window, output, "light-update-available.png");

    if NSApplication::sharedApplication(d.mtm()).isFullKeyboardAccessEnabled() {
        assert!(window.makeFirstResponder(Some(&panel.update)));
        window.selectNextKeyView(None);
        assert_eq!(window.firstResponder().as_deref(), Some(&****panel.open));
        window.selectPreviousKeyView(None);
        assert_eq!(window.firstResponder().as_deref(), Some(&****panel.update));
    }
    d.prepare_workbench(Some(workbench::Page::Result));
    unsafe { panel.update.performClick(None) };
    assert!(!workbench.isVisible() && !workbench.isKeyWindow());
    assert!(replies.try_recv().is_err());
    // The existing offer stays available after a failed recheck.
    manual_check().send(Err("合成检查中断。")).unwrap();
    d.wait_for_fixture_update(UpdateViewPhase::Available);

    let light = window.appearance();
    let dark = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }).unwrap();
    window.setAppearance(Some(&dark));
    panel.screen_height.set(200.);
    panel.position(panel.layout_for(0, 0., 0.));
    assert_eq!(panel.scroll.bounds().size.height, 176.);
    panel.scroll_to_top();
    let (done, progress) = d.begin_fixture_download();
    progress.set_total(Some(1_234));
    progress.received(520);
    refresh(false);
    check_badge("下载中");
    assert_eq!(panel.header.effectiveAppearance().name(), dark.name());
    check_viewport(panel, &panel.update);
    check_viewport(panel, &panel.device);
    capture(panel, window, output, "dark-update-downloading.png");

    progress.received(1_234);
    progress.verifying();
    refresh(false);
    check_badge("校验中");
    let mut busy = Controller::new();
    busy.state.phase = Phase::Transcribing;
    let previous_controller = d.ivars().controller.borrow_mut().replace(busy);
    done.send(Ok(crate::app_update::Staged::fixture(NEWER)))
        .unwrap();
    d.wait_for_fixture_update(UpdateViewPhase::Ready);
    assert_eq!(
        d.update_view_snapshot().reason,
        Some("正在转写。请等转写完成或取消听写。")
    );
    assert!(d.update_view_snapshot().auto_install);
    refresh(false);
    check_badge("待重启");
    capture(panel, window, output, "dark-update-ready.png");

    d.with_controller(|c| {
        c.state.phase = Phase::Ready;
        c.transcript = "synthetic retained result".into();
    });
    d.update_tick();
    assert!(d.update_view_snapshot().auto_install);
    assert!(
        d.update_view_snapshot()
            .reason
            .unwrap()
            .contains("保留在 VoicePort")
    );
    assert!(d.ivars().update_commit.borrow().is_none());

    d.with_controller(|c| c.transcript.clear());
    d.update_tick();
    let failed_handoff = d.update_view_snapshot();
    assert_eq!(failed_handoff.phase, UpdateViewPhase::Ready);
    assert!(failed_handoff.reason.unwrap().contains("不能在应用内安装"));
    assert!(!failed_handoff.auto_install);
    d.update_tick();
    assert_eq!(d.update_view_snapshot(), failed_handoff);
    assert!(d.ivars().update_commit.borrow().is_none());
    *d.ivars().controller.borrow_mut() = previous_controller;

    manual_check()
        .send(Ok(fixture_release(CURRENT, true)))
        .unwrap();
    d.wait_for_fixture_update(UpdateViewPhase::Current);
    refresh(false);
    assert!(panel.update.isHidden());
    assert_eq!(d.update_snapshot()["state"], "up_to_date");
    window.setAppearance(light.as_deref());
    panel.set_device("");
    panel.screen_height.set(f64::INFINITY);
    panel.position(panel.layout_for(0, 0., 0.));
    assert!(window.makeFirstResponder(Some(window)));
    workbench.close();
    println!(
        "update badge: native routes, manual check, focus order, idle/latest collapse, active phases and staged-to-current refresh"
    );
}
