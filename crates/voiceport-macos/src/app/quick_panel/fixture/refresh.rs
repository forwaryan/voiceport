//! Offscreen native views and a real CLI on a fixture-owned, same-UID socket.
use super::*;
use std::{
    fs::Permissions,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const SLOW: Duration = Duration::from_secs(2);
const DEADLINE: Duration = Duration::from_secs(7);

fn cli_call(
    d: &Delegate,
    cli: &Path,
    socket: &Path,
    args: &[&str],
    exit: i32,
) -> serde_json::Value {
    let mut child = Command::new(cli)
        .args(["--json", "--socket"])
        .arg(socket)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let until = Instant::now() + DEADLINE;
    while child.try_wait().unwrap().is_none() {
        d.poll_control();
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            panic!("private CLI {args:?} timed out");
        }
        thread::sleep(Duration::from_millis(2));
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(exit), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

pub(super) fn run(mtm: MainThreadMarker, cli: &Path) {
    let d = Delegate::new(mtm);
    // The production transport rejects linked ancestors, including macOS /tmp.
    let dir = tempfile::Builder::new()
        .prefix("vp-menu-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let socket = dir.path().join("ipc/control.sock");
    let bundle = dir.path().join("Applications/VoicePort.app");
    std::fs::create_dir_all(&bundle).unwrap();
    let (requests, update_requests) = mpsc::channel();
    d.configure_update_fixture(dir.path().to_owned(), bundle, requests);
    d.ivars().control.borrow_mut().server =
        Some(voiceport_control::transport::Server::bind(&socket).unwrap());
    let mut controller = Controller::new();
    let _asr = controller.install_audio_fixture(crate::audio::devices::fixture::Backend::new(
        crate::storage::Storage::at(dir.path().join(crate::storage::NAMESPACE)),
    ));
    d.ivars().controller.replace(Some(controller));
    d.build_context_menu();
    let menu = d.ivars().context_menu.get().unwrap();
    assert!(menu.itemArray().iter().all(|item| {
        item.action() != Some(sel!(refreshVoicePortUpdate:))
            && !item.title().to_string().contains("重贴")
    }));
    assert_eq!(
        d.ivars().update_item.get().unwrap().action(),
        Some(sel!(updateVoicePort:))
    );
    if !test_build::active() {
        assert_eq!(
            d.ivars().update_auto_item.get().unwrap().action(),
            Some(sel!(toggleAutoUpdate:))
        );
    }
    let panel = d.ivars().quick_panel.get_or_init(|| d.build_quick_panel());
    d.with_controller(|c| {
        c.automatic = false;
        c.microphone_uid = Some("fixture-a".into());
        d.refresh_menu_snapshot(c, false);
    });
    assert!(panel.device.stringValue().is_empty());
    d.with_controller(|c| d.refresh_quick_panel(c, false));
    assert!(panel.device.stringValue().is_empty());
    d.prepare_quick_panel();
    assert_eq!(primary(panel).0, Action::Start);
    assert_eq!(panel.device.stringValue().to_string(), "指定输入");
    assert!(panel.update.isHidden());
    assert!(!panel.is_shown());

    let started = cli_call(&d, cli, &socket, &["app", "update", "check"], 0);
    assert_eq!(started["data"]["state"], "checking");
    let release = update_requests.recv_timeout(DEADLINE).unwrap();
    let update = thread::spawn(move || {
        thread::sleep(SLOW);
        release.send(Err("合成更新读取结束")).unwrap();
    });
    let before = Instant::now();
    let mut device_worker = None;
    d.ivars()
        .menu_device
        .borrow_mut()
        .poll(Some("fixture-a"), true, before, |uid| {
            assert_eq!(uid.as_deref(), Some("fixture-a"));
            let (old, receive) = mpsc::channel();
            device_worker = Some(thread::spawn(move || {
                thread::sleep(SLOW);
                old.send(menu_surface::DeviceResult {
                    label: Ok(Some("旧设备".into())),
                    inputs: Ok(Vec::new()),
                })
                .unwrap();
            }));
            Ok(receive)
        });
    d.with_controller(|c| c.microphone_uid = Some("fixture-b".into()));
    let no_query = |_| panic!("unexpected duplicate or hidden device query");
    d.ivars()
        .menu_device
        .borrow_mut()
        .poll(Some("fixture-b"), true, Instant::now(), no_query);
    d.ivars().context_menu_visible.set(true);
    d.prepare_context_menu();
    let item = d.ivars().update_item.get().unwrap();
    assert!(item.title().to_string().starts_with("正在检查更新"));
    assert!(item.isEnabled()); // The update page remains reachable during an update.

    let mut open = Vec::new();
    for _ in 0..24 {
        let start = Instant::now();
        d.prepare_quick_panel();
        assert_eq!(primary(panel).0, Action::Start);
        assert!(panel.files.isEnabled());
        open.push(start.elapsed());
    }
    open.sort_unstable();
    let p95 = open[(open.len() * 95).div_ceil(100) - 1];
    assert!(p95 <= Duration::from_millis(100), "open prep p95 {p95:?}");
    assert_eq!(panel.device.stringValue().to_string(), "指定输入");
    assert!(!panel.update.isHidden());
    assert_eq!(panel.update.title().to_string(), "检查中");
    let mut queries = Vec::new();
    for _ in 0..16 {
        let start = Instant::now();
        assert_eq!(
            cli_call(&d, cli, &socket, &["app", "update", "status"], 0)["data"]["state"],
            "checking"
        );
        queries.push(start.elapsed());
    }
    queries.sort_unstable();
    let query = queries[(queries.len() * 95).div_ceil(100) - 1];
    assert!(
        query <= Duration::from_millis(250),
        "private status p95 {query:?}"
    );
    assert_eq!(
        cli_call(&d, cli, &socket, &["app", "update", "check"], 4)["error"]["code"],
        "busy"
    );
    assert!(update_requests.try_recv().is_err());
    assert!(
        before.elapsed() < SLOW,
        "open preparation and IPC outlasted slow query"
    );

    // The old device and update workers both finish with the UI tracking state
    // explicitly controlled by the fixture. No global menu or window is opened.
    device_worker.unwrap().join().unwrap();
    update.join().unwrap();
    d.ivars()
        .menu_device
        .borrow_mut()
        .poll(Some("fixture-b"), false, Instant::now(), no_query);
    let hidden = d.ivars().menu_device.borrow().label(Some("fixture-b"));
    assert_eq!(hidden, "指定输入");
    let (fresh, receive) = mpsc::channel();
    d.ivars()
        .menu_device
        .borrow_mut()
        .poll(Some("fixture-b"), true, Instant::now(), |uid| {
            assert_eq!(uid.as_deref(), Some("fixture-b"));
            Ok(receive)
        });
    fresh
        .send(menu_surface::DeviceResult {
            label: Ok(Some("新设备".into())),
            inputs: Ok(Vec::new()),
        })
        .unwrap();
    d.ivars()
        .menu_device
        .borrow_mut()
        .poll(Some("fixture-b"), false, Instant::now(), no_query);
    d.with_controller(|c| d.refresh_quick_panel(c, false));
    assert_eq!(panel.device.stringValue().to_string(), "指定输入");
    d.prepare_quick_panel();
    assert_eq!(panel.device.stringValue().to_string(), "指定输入 · 新设备");
    assert_eq!(
        panel.device.accessibilityLabel().unwrap().to_string(),
        "麦克风：指定输入 · 新设备"
    );

    let until = Instant::now() + DEADLINE;
    while d.update_snapshot()["state"] == "checking" {
        assert!(Instant::now() < until);
        d.update_tick();
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(d.update_snapshot()["state"], "failed");
    assert!(item.title().to_string().starts_with("无法检查更新"));
    assert!(item.isEnabled());
    let previous = panel.update.title();
    d.with_controller(|c| d.refresh_quick_panel(c, false));
    assert_eq!(panel.update.title(), previous);
    let due = panel.next_update_refresh.get().unwrap();
    panel.refresh_update(&d, false, due - Duration::from_millis(1));
    assert_eq!(panel.update.title(), previous);
    panel.refresh_update(&d, false, due);
    assert_eq!(panel.update.title().to_string(), "检查失败");
    let toggle = d.ivars().menu_toggle.get().unwrap();
    d.with_controller(|c| {
        let generation = c.state.begin().unwrap();
        assert!(c.state.permissions(generation, true));
        d.refresh_menu_snapshot(c, false);
    });
    assert_eq!(toggle.title().to_string(), "停止并转写");
    assert!(d.ivars().context_menu_visible.replace(false));
    d.with_controller(|c| {
        c.state.cancel(false);
        d.refresh_menu_snapshot(c, false);
    });
    assert_eq!(toggle.title().to_string(), "停止并转写");
    d.prepare_context_menu();
    assert_eq!(toggle.title().to_string(), "开始听写");
    #[cfg(target_arch = "aarch64")]
    source_switch(&d, panel, &_asr, dir.path(), cli, &socket);
    d.ivars().control.borrow_mut().server.take();
    assert!(!socket.exists());
    println!(
        "silent refresh: 24 offscreen opens p95={p95:?}, private CLI status={query:?}; 2 s independent device/update reads, stale device rejected, visible menu item updated, hidden panel unchanged"
    );
}

#[cfg(target_arch = "aarch64")]
fn source_switch(
    d: &Delegate,
    panel: &QuickPanel,
    asr: &crate::controller::AudioFixtureAsr,
    root: &Path,
    cli: &Path,
    socket: &Path,
) {
    use crate::local_models::{CHATGPT, PARAFORMER, title};

    let defaults = control::FixtureDefaults::new();
    assert!(
        d.ivars()
            .source_defaults_fixture
            .set(defaults.store.clone())
            .is_ok()
    );
    let (catalog, _) = crate::local_runtime::fixture_catalog(root);
    d.with_controller(|c| {
        c.catalog = catalog;
        c.language = "zh".into();
        c.microphone_uid = None;
    });
    d.prepare_quick_panel();
    assert_eq!(panel.disclosure.title().to_string(), "切换来源：ChatGPT");
    d.with_controller(|c| {
        c.automatic = true;
        let snapshot = menu_surface::Snapshot::read(d, c, true);
        let readiness = panel.dictation.readiness(c, &snapshot);
        panel.refresh_contents(d, c, &snapshot, &readiness);
        assert_eq!(
            panel.reason.stringValue().to_string(),
            "无法确认原输入位置，文字将保留在面板。"
        );
        assert!(!panel.disclosure.isHidden() && panel.disclosure.isEnabled());
        c.automatic = false;
    });
    let render_open = || d.with_controller(|c| d.refresh_quick_panel(c, true));
    let draw_menu = || {
        let slot = d.ivars().controller.borrow();
        SourceMenu::new(panel, d, slot.as_ref().unwrap())
    };
    panel.source_menu.replace(Some(draw_menu()));
    render_open();
    {
        let tracking = panel.source_menu.borrow();
        let menu = tracking.as_ref().unwrap();
        menu.choose(&menu.menu.itemArray().objectAtIndex(0));
        assert_eq!(menu.chosen.take().as_deref(), Some(CHATGPT));
        menu.choose(&menu.menu.itemArray().objectAtIndex(0));
    }
    assert_eq!(
        cli_call(d, cli, socket, &["sources", "select", PARAFORMER], 0)["data"]["source"],
        PARAFORMER
    );
    render_open();
    {
        let tracking = panel.source_menu.borrow();
        let old = tracking.as_ref().unwrap();
        let current_when_opened = old.menu.itemArray().objectAtIndex(0);
        assert!(
            old.chosen.take().is_none(),
            "queued choice survived CLI selection"
        );
        assert_eq!(current_when_opened.state(), status_overlay::checked(true));
        old.choose(&current_when_opened);
        assert!(
            old.chosen.take().is_none(),
            "old current item remained selectable after CLI selection"
        );
    }
    panel.source_menu.take();
    assert_eq!(
        cli_call(d, cli, socket, &["status"], 0)["data"]["source"],
        PARAFORMER
    );
    assert_eq!(
        Delegate::load_controller_preferences(&defaults.store).source_id,
        PARAFORMER
    );
    assert_eq!(
        cli_call(d, cli, socket, &["sources", "select", CHATGPT], 0)["data"]["source"],
        CHATGPT
    );
    render_open();

    panel.source_menu.replace(Some(draw_menu()));
    let (mut catalog, reply) = {
        let mut slot = d.ivars().controller.borrow_mut();
        let c = slot.as_mut().unwrap();
        (c.catalog.clone(), c.fixture_catalog_refresh())
    };
    render_open();
    {
        let tracking = panel.source_menu.borrow();
        let old = tracking.as_ref().unwrap();
        old.choose(&old.menu.itemArray().objectAtIndex(1));
        assert!(
            old.chosen.take().is_none(),
            "old menu accepted a choice during discovery"
        );
    }
    let available = std::mem::replace(&mut catalog.entries[1].source, Err("模型已失效".into()));
    reply.send(catalog).unwrap();
    d.with_controller(|c| c.poll_with_start_gate(|_| false));
    render_open();
    {
        let tracking = panel.source_menu.borrow();
        let old = tracking.as_ref().unwrap();
        let formerly_available = old.menu.itemArray().objectAtIndex(1);
        assert!(formerly_available.isEnabled());
        old.choose(&formerly_available);
        assert!(
            old.chosen.take().is_none(),
            "old alternative remained selectable after catalog refresh"
        );
    }
    panel.source_menu.take();
    assert!(!draw_menu().menu.itemArray().objectAtIndex(1).isEnabled());
    assert_eq!(
        cli_call(d, cli, socket, &["status"], 0)["data"]["source"],
        CHATGPT
    );
    assert_eq!(
        Delegate::load_controller_preferences(&defaults.store).source_id,
        CHATGPT
    );
    d.with_controller(|c| c.catalog.entries[1].source = available);
    render_open();
    println!(
        "source menu invalidation: the same menu rejected its stale items after CLI selection or catalog refresh; CLI and preferences retained the expected source"
    );

    let before = draw_menu();
    before.choose(&before.menu.itemArray().objectAtIndex(1));
    let model = before.chosen.take().unwrap();
    assert_eq!(model, PARAFORMER);

    // A choice dispatched before the next paint must recheck catalog availability.
    let mut saved = None;
    d.with_controller(|c| {
        saved = Some(std::mem::replace(
            &mut c.catalog.entries[1].source,
            Err("模型已失效".into()),
        ));
    });
    d.apply_quick_source(&model);
    assert_eq!(
        Delegate::load_controller_preferences(&defaults.store).source_id,
        CHATGPT
    );
    assert!(!draw_menu().menu.itemArray().objectAtIndex(1).isEnabled());
    d.with_controller(|c| c.catalog.entries[1].source = saved.take().unwrap());
    d.apply_quick_source(&model);
    d.prepare_quick_panel();
    assert_eq!(
        panel.disclosure.title().to_string(),
        format!("切换来源：{}", title(PARAFORMER))
    );
    assert_eq!(
        draw_menu().menu.itemArray().objectAtIndex(1).state(),
        status_overlay::checked(true)
    );
    assert_eq!(
        Delegate::load_controller_preferences(&defaults.store).source_id,
        PARAFORMER
    );
    let settings_window = d.prepare_workbench(Some(workbench::Page::Settings));
    assert!(!settings_window.isVisible());
    let iv = d.ivars();
    let current = iv.source_current.get().unwrap().stringValue();
    assert!(current.to_string().contains(title(PARAFORMER)));
    let source_link = iv.open_sources.get().unwrap();
    assert!(settings_window.makeFirstResponder(Some(source_link)));
    unsafe { source_link.performClick(None) };
    assert_eq!(
        iv.workbench.get().unwrap().selected_page(),
        Some(workbench::Page::Sources)
    );
    let keys = iv.source_page.get().unwrap().key_views();
    for pair in keys.windows(2) {
        assert_eq!(unsafe { pair[0].nextKeyView() }.as_deref(), Some(pair[1]));
    }
    let picker = keys[0].retain().downcast::<NSPopUpButton>().unwrap();
    assert_eq!(picker::selected_id(&picker).as_deref(), Some(PARAFORMER));
    assert_eq!(
        cli_call(d, cli, socket, &["status"], 0)["data"]["source"],
        PARAFORMER
    );

    let wait = |condition: &dyn Fn(&Controller) -> bool| {
        let until = Instant::now() + DEADLINE;
        loop {
            let mut done = false;
            d.with_controller(|c| {
                c.poll_with_start_gate(|_| true);
                done = condition(c);
            });
            if done {
                break;
            }
            assert!(Instant::now() < until, "synthetic dictation timed out");
            thread::sleep(Duration::from_millis(2));
        }
    };
    d.activate_quick_primary(panel, &primary(panel).1, |c, snapshot| {
        panel.dictation.readiness(c, snapshot).action
    });
    wait(&|c| c.state.phase == Phase::Recording && c.capture_level().is_some());
    render_open();
    assert!(
        draw_menu()
            .menu
            .itemArray()
            .iter()
            .all(|item| !item.isEnabled())
    );
    let mut generation = 0;
    d.with_controller(|c| {
        generation = c.state.generation();
        c.stop();
    });
    wait(&|c| c.state.phase == Phase::Transcribing && !c.finalizing_capture());
    // Paraformer is the sole local fixture model. The ASR probe checks local routing,
    // matching language, synthetic PCM and finalized capture.
    asr.take_local_with_retry(generation, true, true);
    asr.send_result(generation, Ok("合成模型切换结果"));
    wait(&|c| c.state.phase == Phase::Ready && c.transcript == "合成模型切换结果");

    assert_eq!(
        cli_call(d, cli, socket, &["sources", "select", CHATGPT], 0)["data"]["source"],
        CHATGPT
    );
    assert_eq!(
        Delegate::load_controller_preferences(&defaults.store).source_id,
        CHATGPT
    );
    d.prepare_quick_panel();
    assert_eq!(panel.disclosure.title().to_string(), "切换来源：ChatGPT");
    println!(
        "source switch: native menu item, stale selection, isolated preferences, settings summary and link, sidebar picker, CLI parity and next synthetic dictation passed"
    );
}
