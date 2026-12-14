//! Verify that repeated AppKit actions cannot cross update commands as the state changes.
use super::*;
use objc2_foundation::NSPoint;

pub(in crate::app::update_ui) struct WorkbenchActions {
    pub(in crate::app::update_ui) downloads: mpsc::Sender<mpsc::Sender<app_update::Result<Staged>>>,
}

pub(super) fn verify(mtm: MainThreadMarker) {
    for narrow in [false, true] {
        for theme in unsafe { [NSAppearanceNameAqua, NSAppearanceNameDarkAqua] } {
            verify_transitions(mtm, narrow, theme);
        }
    }
    println!(
        "workbench_update_repeat: native menu, download, retry, cancel and isolated install dispatch passed at old hit points and with keyboard focus in both sizes and appearances"
    );
}

fn verify_transitions(mtm: MainThreadMarker, narrow: bool, theme: &NSString) {
    use UpdateViewPhase::*;
    const NEWER: &str = "9000.1.0";
    const WAIT: Duration = Duration::from_secs(2);

    let owner = Delegate::new(mtm);
    let home = tempfile::tempdir_in("/private/tmp").unwrap();
    let installed = home.path().join("Applications/VoicePort.app");
    std::fs::create_dir_all(&installed).unwrap();
    let (checks, check_reply) = mpsc::channel();
    let (downloads, download_reply) = mpsc::channel();
    owner.configure_update_fixture(home.path().to_owned(), installed, checks);
    owner.ivars().update.borrow_mut().workbench_fixture = Some(WorkbenchActions { downloads });

    owner.build_context_menu();
    owner.prepare_context_menu();
    let menu = owner.ivars().context_menu.get().unwrap();
    let item = owner.ivars().update_item.get().unwrap();
    menu.performActionForItemAtIndex(menu.indexOfItem(item));
    let window = owner.ivars().window.get().unwrap();
    assert!(!window.isVisible() && !window.isKeyWindow());
    assert_eq!(
        owner.ivars().workbench.get().unwrap().selected_page(),
        Some(crate::app::workbench::Page::Updates)
    );
    assert!(check_reply.try_recv().is_err());
    if narrow {
        window.setContentSize(window.contentMinSize());
    }
    let appearance = NSAppearance::appearanceNamed(theme).unwrap();
    window.setAppearance(Some(&appearance));

    let [check, download, install, cancel, _release] = {
        let update = owner.ivars().update.borrow();
        update.page.as_ref().unwrap().actions().map(Clone::clone)
    };
    let root = unsafe { check.superview() }.unwrap();
    assert_eq!(root.effectiveAppearance().name(), appearance.name());
    let sidebar = window.initialFirstResponder().unwrap();
    let sidebar: &NSResponder = &sidebar;
    let full_keyboard = NSApplication::sharedApplication(mtm).isFullKeyboardAccessEnabled();
    let current = || owner.update_view_snapshot();
    let hit = |point| {
        root.hitTest(point)
            .and_then(|view| view.downcast::<NSButton>().ok())
            .filter(|button| !button.isHidden() && button.isEnabled())
    };
    let press = |point| {
        let activated = hit(point);
        if let Some(button) = &activated {
            unsafe { button.performClick(None) };
        }
        activated
    };
    let center = |button: &NSButton| {
        let frame = button.frame();
        root.convertPoint_toView(
            NSPoint::new(
                frame.origin.x + frame.size.width / 2.,
                frame.origin.y + frame.size.height / 2.,
            ),
            unsafe { root.superview() }.as_deref(),
        )
    };
    let focus = |button: &NSButton| {
        let responder: &NSResponder = button;
        assert!(window.makeFirstResponder(Some(responder)));
        assert_eq!(window.firstResponder().as_deref(), Some(responder));
    };
    let assert_next = |button: &NSButton| {
        assert_eq!(window.firstResponder().as_deref(), Some(sidebar));
        if full_keyboard {
            window.selectNextKeyView(None);
            let responder: &NSResponder = button;
            assert_eq!(window.firstResponder().as_deref(), Some(responder));
        }
    };

    assert_eq!(current().phase, Idle);
    assert_eq!(press(center(&check)).as_deref(), Some(&*check));
    check_reply
        .recv_timeout(WAIT)
        .unwrap()
        .send(Ok(release(NEWER, true)))
        .unwrap();
    owner.wait_for_fixture_update(Available);
    let download_point = center(&download);
    let start_download = |phase, title| {
        assert_eq!(current().phase, phase);
        assert_eq!(download.title().to_string(), title);
        assert_eq!(center(&download), download_point);
        focus(&download);
        assert_eq!(press(download_point).as_deref(), Some(&*download));
        let finish = download_reply.recv_timeout(WAIT).unwrap();
        let connecting = current();
        assert_eq!(connecting.phase, Connecting);
        assert!(connecting.auto_install);
        assert!(
            press(download_point).is_none(),
            "a second press hit another action"
        );
        assert!(current().auto_install);
        assert_eq!(
            current().trace_operation,
            Some(diagnostics::Operation::Download)
        );
        assert_next(&cancel);
        finish
    };
    start_download(Available, "下载并重启")
        .send(Err("合成夹具下载失败。"))
        .unwrap();
    owner.wait_for_fixture_update(DownloadFailed);
    start_download(DownloadFailed, "重试并重启")
        .send(Ok(Staged::fixture(NEWER)))
        .unwrap();
    owner.wait_for_fixture_update(Ready);
    assert!(current().auto_install);

    let cancel_point = center(&cancel);
    focus(&cancel);
    assert_eq!(press(cancel_point).as_deref(), Some(&*cancel));
    assert!(!current().auto_install);
    assert!(
        press(cancel_point).is_none(),
        "a second press hit another action"
    );
    assert_eq!(current().phase, Ready);
    assert_eq!(
        current().trace_operation,
        Some(diagnostics::Operation::Download)
    );
    assert_next(&check);
    if full_keyboard {
        window.selectNextKeyView(None);
        let responder: &NSResponder = &install;
        assert_eq!(window.firstResponder().as_deref(), Some(responder));
    }
    assert_eq!(press(center(&install)).as_deref(), Some(&*install));
    // The controller isn't ready yet. A single explicit install must wait,
    // ignore a duplicate callback, and remain cancellable.
    let waiting = current();
    assert_eq!(
        waiting.trace_operation,
        Some(diagnostics::Operation::Install)
    );
    assert!(waiting.auto_install && waiting.reason.is_some());
    owner.install_staged_update(false);
    owner.update_tick();
    assert_eq!(current(), waiting);
    assert_eq!(press(cancel_point).as_deref(), Some(&*cancel));
    owner.update_tick();
    assert!(!current().auto_install);
    assert_eq!(current().trace_id, waiting.trace_id);
    assert!(owner.ivars().update_commit.borrow().is_none());
    window.close();
}
