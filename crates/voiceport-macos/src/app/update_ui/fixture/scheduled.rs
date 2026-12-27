use super::*;
use crate::app::control::FixtureDefaults;
use voiceport_control::UpdateRequest;

const WAIT: Duration = Duration::from_secs(2);
const NEWER: &str = "9000.1.0";
const HOUR: Duration = Duration::from_secs(3600);

pub(super) fn verify(mtm: MainThreadMarker) {
    let defaults = FixtureDefaults::new();
    let home = tempfile::tempdir_in("/private/tmp").unwrap();
    let installed = home.path().join("Applications/VoicePort.app");
    std::fs::create_dir_all(&installed).unwrap();
    let (requests, checks) = mpsc::channel();
    let new_owner = || {
        let owner = Delegate::new(mtm);
        owner.configure_update_fixture(home.path().to_owned(), installed.clone(), requests.clone());
        let downloads = owner.configure_cli_update_fixture(defaults.store.clone());
        (owner, downloads)
    };
    let base = schedule::now();
    let (owner, _) = new_owner();
    let config = |owner: &Delegate| {
        owner
            .control_update(UpdateRequest::AutoCheck { enabled: None })
            .data["automatic_checks"]
            .clone()
    };
    assert_eq!(
        config(&owner),
        json!({"enabled":false,"supported":true,"interval_hours":12})
    );
    owner.update_tick_at(base);
    owner.update_tick_at(base + 24 * HOUR);
    assert!(checks.try_recv().is_err());

    // A legacy saved switch, without a saved interval, keeps its old cadence.
    defaults
        .store
        .setBool_forKey(true, ns_string!("automaticallyCheckForUpdates"));
    let (owner, downloads) = new_owner();
    assert_eq!(
        config(&owner),
        json!({"enabled":true,"supported":true,"interval_hours":12})
    );
    owner.build_context_menu();
    owner.prepare_context_menu();
    let iv = owner.ivars();
    let menu = iv.context_menu.get().unwrap();
    let prompt = iv.update_install_item.get().unwrap();
    assert!(prompt.isHidden());
    let (page, _) = owner.build_update_page(rect(0., 0., 570., 410.));
    let host = NSView::initWithFrame(NSView::alloc(mtm), page.bounds());
    host.addSubview(&page);
    let (switch, interval) = {
        let update = iv.update.borrow();
        let page = update.page.as_ref().unwrap();
        (page.auto_check.clone(), page.interval.clone())
    };
    assert_eq!(switch.state(), NSControlStateValueOn);
    assert_eq!(interval.indexOfSelectedItem(), 2);

    owner.update_tick_at(base);
    let first = base + Duration::from_secs(15);
    owner.update_tick_at(first - Duration::from_secs(1));
    assert!(checks.try_recv().is_err());
    owner.update_tick_at(first);
    let pending = checks.recv_timeout(WAIT).unwrap();
    owner.update_tick_at(first);
    assert_eq!(owner.control_update_check().exit_code(), 4);
    assert!(checks.try_recv().is_err());
    pending.send(Ok(release(NEWER, true))).unwrap();
    owner.wait_for_fixture_update(UpdateViewPhase::Available);
    owner.prepare_context_menu();
    assert_eq!(
        prompt.title().to_string(),
        "发现新版 v9000.1.0 · 下载并重启"
    );
    assert!(prompt.isEnabled() && !prompt.isHidden());
    assert!(downloads.try_recv().is_err());

    interval.selectItemAtIndex(0);
    assert!(unsafe { interval.sendAction_to(interval.action(), interval.target().as_deref()) });
    assert_eq!(config(&owner)["interval_hours"], 1);
    assert_eq!(config(&new_owner().0)["interval_hours"], 1);
    owner.update_tick_at(first + HOUR - Duration::from_secs(1));
    assert!(checks.try_recv().is_err());

    // Advance past several deadlines without ticking, as on resume. Only
    // one check starts, and a menu already open cannot adopt its new ID.
    iv.context_menu_visible.set(true);
    let wake = first + 5 * HOUR;
    owner.update_tick_at(wake);
    checks
        .recv_timeout(WAIT)
        .unwrap()
        .send(Ok(release(NEWER, true)))
        .unwrap();
    owner.wait_for_fixture_update(UpdateViewPhase::Available);
    assert!(prompt.isHidden() && !prompt.isEnabled());
    owner.install_offered_update(prompt);
    assert!(downloads.try_recv().is_err());
    iv.context_menu_visible.set(false);
    owner.update_tick_at(wake);
    assert!(checks.try_recv().is_err());
    owner.prepare_context_menu();
    assert!(!prompt.isHidden());

    let refresh = |when, reply| {
        owner.update_tick_at(when);
        checks.recv_timeout(WAIT).unwrap().send(reply).unwrap();
        let deadline = Instant::now() + WAIT;
        while owner.update_view_snapshot().phase == UpdateViewPhase::Checking {
            owner.update_tick_at(when);
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        owner.prepare_context_menu();
    };
    refresh(wake + HOUR, Err("合成网络故障。"));
    assert!(prompt.isHidden());
    let failed = owner.update_snapshot();
    assert_eq!(failed["last_check_state"], "failed");
    assert_eq!(failed["latest_version_stale"], true);
    owner.update_tick_at(wake + 2 * HOUR - Duration::from_secs(1));
    assert!(checks.try_recv().is_err());
    refresh(wake + 2 * HOUR, Ok(release(NEWER, false)));
    let recovered = owner.update_snapshot();
    assert_eq!(recovered["last_check_state"], "incompatible");
    assert_eq!(recovered["latest_version_stale"], false);
    assert_ne!(recovered["trace"]["trace_id"], failed["trace"]["trace_id"]);
    assert!(prompt.isHidden());
    refresh(
        wake + 3 * HOUR,
        Ok(release(env!("CARGO_PKG_VERSION"), true)),
    );
    assert!(prompt.isHidden());
    refresh(wake + 4 * HOUR, Ok(release(NEWER, true)));
    assert!(!prompt.isHidden());

    unsafe { switch.performClick(None) };
    assert_eq!(config(&owner)["enabled"], false);
    owner.install_offered_update(prompt); // The old AppKit selection cannot start a download.
    assert!(downloads.try_recv().is_err());
    owner.update_tick_at(wake + 6 * HOUR);
    assert!(checks.try_recv().is_err());
    assert_eq!(owner.control_update_check().exit_code(), 0);
    checks
        .recv_timeout(WAIT)
        .unwrap()
        .send(Ok(release(NEWER, true)))
        .unwrap();
    owner.wait_for_fixture_update(UpdateViewPhase::Available);
    owner.prepare_context_menu();
    assert!(prompt.isHidden());
    unsafe { switch.performClick(None) };
    let click_time = schedule::now();
    refresh(click_time, Ok(release(NEWER, true)));
    assert!(!prompt.isHidden());
    assert!(downloads.try_recv().is_err());

    page.removeFromSuperview();
    iv.context_menu_visible.set(true);
    menu.performActionForItemAtIndex(menu.indexOfItem(prompt));
    let staged = downloads.recv_timeout(WAIT).unwrap();
    let downloading = owner.update_view_snapshot();
    assert_eq!(downloading.phase, UpdateViewPhase::Connecting);
    assert!(downloading.trace_id.is_some());
    assert!(downloading.auto_install);
    assert!(prompt.isHidden());
    owner.install_offered_update(prompt);
    assert!(downloads.try_recv().is_err());
    assert_eq!(
        iv.workbench.get().unwrap().selected_page(),
        Some(workbench::Page::Updates)
    );
    staged.send(Ok(Staged::fixture(NEWER))).unwrap();
    owner.wait_for_fixture_update(UpdateViewPhase::Ready);
    assert!(owner.update_view_snapshot().auto_install);
    assert_eq!(iv.update.borrow().fixture_handoffs, Some(0));
    owner.cancel_auto_install();
    owner.update_tick_at(click_time);
    let retained = owner.update_view_snapshot();
    assert_eq!(retained.phase, UpdateViewPhase::Ready);
    assert_eq!(retained.trace_id, downloading.trace_id);
    assert!(!retained.auto_install);
    assert_eq!(iv.update.borrow().fixture_handoffs, Some(0));
    iv.window.get().unwrap().close();
    println!(
        "scheduled_update: isolated AppKit controls, sleep/resume, stale selection and one-click install authorization passed"
    );
}
