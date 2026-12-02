use super::*;
use crate::delivery::model::ApplicationTarget;
use voiceport_control::readiness::Hotkey;

pub(super) fn run(panel: &QuickPanel, d: &Delegate, window: &NSWindow) {
    let evidence = std::env::var_os("VOICEPORT_QUICK_PANEL_READINESS_DIR");
    let mut c = Controller::new();
    c.automatic = false;
    c.catalog.entries[0].title = "合成来源".into();
    panel.screen_height.set(f64::INFINITY);
    set_label_text(&panel.device, "麦克风：跟随系统输入");
    let check = |c: &Controller, frame: &str, status, action: Option<Action>, trusted, target| {
        let snapshot = menu_surface::Snapshot::read(d, c, trusted);
        let readiness = Readiness::project(c, &snapshot, || "authorized", || (false, target));
        panel.refresh_contents(d, c, &snapshot, &readiness);
        assert_eq!(panel.status.stringValue().to_string(), status);
        assert_eq!(
            panel.status.accessibilityLabel().unwrap().to_string(),
            status
        );
        assert!(panel.status.isAccessibilityElement());
        let shown = panel.primary.borrow().clone();
        assert_eq!(shown.as_ref().map(|(action, _)| *action), action);
        if let Some((action, button)) = shown {
            assert!(button.isEnabled() && !button.isHidden() && button.isAccessibilityElement());
            assert_eq!(button.title().to_string(), action.title());
            assert_eq!(
                NSAccessibility::accessibilityLabel(&*button)
                    .unwrap()
                    .to_string(),
                action.title()
            );
            assert_eq!(button.action(), Some(sel!(activateQuickPrimary:)));
            assert_eq!(
                NSAccessibility::accessibilityRole(&*button)
                    .unwrap()
                    .to_string(),
                "AXButton"
            );
            assert!(button.cell().unwrap().cellSize().width <= button.frame().size.width);
            assert_eq!(window.initialFirstResponder().as_deref(), Some(&***button));
        }
        if let Some(path) = &evidence {
            panel.scroll_to_top();
            capture(panel, window, Path::new(path), &format!("{frame}.png"));
        }
    };
    let selected = c.catalog.entries.pop().unwrap();
    check(
        &c,
        "missing",
        "待设置 · 请选择转写来源",
        Some(Action::Add),
        true,
        None,
    );
    assert!(panel.manage.isHidden() && panel.files.isEnabled());
    c.catalog.entries.push(selected.clone());
    check(&c, "ready", "就绪", Some(Action::Start), true, None);
    let start = primary(panel).1;
    assert!(window.makeFirstResponder(Some(&start)));
    let reply = c.fixture_catalog_refresh();
    check(&c, "refreshing", "正在检查来源…", None, true, None);
    assert_eq!(window.firstResponder().as_deref(), Some(&****panel.open));
    assert!(!start.isEnabled() && !panel.manage.isEnabled());
    drop(reply);
    c.poll_with_start_gate(|_| false);
    let snapshot = menu_surface::Snapshot::read(d, &c, true);
    let failed = Readiness::project(&c, &snapshot, || "authorized", || (false, None));
    panel.refresh_contents(d, &c, &snapshot, &failed);
    assert_eq!(failed.state, "来源检查未完成");
    assert_eq!(primary(panel).0, Action::Refresh);
    assert!(!panel.manage.isEnabled());

    let reply = c.fixture_catalog_refresh();
    let mut unavailable = c.catalog.clone();
    unavailable.entries[0].source = Err("合成来源的配置已停用。".into());
    reply.send(unavailable).unwrap();
    c.poll_with_start_gate(|_| false);
    check(
        &c,
        "unavailable",
        "当前来源不可用",
        Some(Action::Source),
        true,
        None,
    );
    assert_eq!(
        panel.reason.stringValue().to_string(),
        "合成来源的配置已停用。"
    );
    assert_eq!(window.firstResponder().as_deref(), Some(&****panel.open));

    c.catalog.entries[0] = selected;
    c.automatic = true;
    check(
        &c,
        "permission",
        "权限待检查 · 辅助功能",
        Some(Action::Checks),
        false,
        None,
    );
    let snapshot = menu_surface::Snapshot::read(d, &c, true);
    for (mic, own_app, state) in [
        ("denied", false, "权限待检查 · 麦克风"),
        ("notDetermined", false, "权限待检查 · 麦克风"),
        ("authorized", true, "待定位 · 请先回到输入应用"),
    ] {
        let readiness = Readiness::project(&c, &snapshot, || mic, || (own_app, None));
        assert_eq!(
            (readiness.state, readiness.action),
            (state, Some(Action::Checks))
        );
    }
    c.automatic = false;
    d.ivars()
        .hotkey_registration_failure
        .set(Some(Hotkey::Conflict));
    d.ivars()
        .hotkey_error
        .replace(Some("合成快捷键冲突".into()));
    check(
        &c,
        "shortcut-conflict",
        "就绪",
        Some(Action::Start),
        true,
        None,
    );
    assert!(panel.shortcut.stringValue().to_string().contains("未注册"));

    window.setAppearance(
        NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }).as_deref(),
    );
    let generation = c.state.begin().unwrap();
    assert!(c.state.permissions(generation, true));
    check(&c, "recording", "正在听写", Some(Action::Stop), true, None);
    assert!(!panel.cancel.isHidden() && panel.cancel.isEnabled());
    let stop = primary(panel).1;
    assert_eq!(
        unsafe { stop.nextKeyView() }.as_deref(),
        Some(&***panel.cancel)
    );
    assert_eq!(
        unsafe { panel.cancel.previousKeyView() }.as_deref(),
        Some(&***stop)
    );
    assert!(c.state.transcribe());
    check(&c, "transcribing", "正在转写", None, true, None);
    assert_eq!(
        window.initialFirstResponder().as_deref(),
        Some(&***panel.cancel)
    );

    #[cfg(target_arch = "aarch64")]
    {
        let root = tempfile::tempdir().unwrap();
        c.state.phase = Phase::Idle;
        c.catalog = crate::local_runtime::fixture_catalog(root.path()).0;
        c.catalog.entries[0].source = Err("合成全局来源已停用。".into());
        c.workflows = crate::dictation_workflows::Workflows::load(Some(
            r#"{"presets":[{"name":"写作","source_id":"orca:paraformer-bilingual-zh-en","language":"zh","dictionary_enabled":false}],"app_rules":{"enabled":true,"bindings":{"com.example.Editor":"写作"},"local_sources":["com.example.Editor"]}}"#,
        )).unwrap();
        let target = ApplicationTarget {
            pid: 42,
            bundle: "com.example.Editor".into(),
        };
        check(
            &c,
            "app-local",
            "就绪",
            Some(Action::Start),
            true,
            Some(target.clone()),
        );
        assert!(
            panel
                .current
                .stringValue()
                .to_string()
                .starts_with("应用规则来源：")
        );
        check(
            &c,
            "global-unavailable",
            "当前来源不可用",
            Some(Action::Source),
            true,
            None,
        );
        c.catalog.entries[1].source = Err("合成本机模型不可用".into());
        let snapshot = menu_surface::Snapshot::read(d, &c, true);
        let readiness =
            Readiness::project(&c, &snapshot, || "authorized", || (false, Some(target)));
        assert_eq!(readiness.action, Some(Action::AppRule));
    }
    guarded_dispatch(panel, d);
    println!(
        "quick-panel readiness: AppKit state, primary/secondary actions, guarded dispatch, key-view links, refresh focus, local routing and shortcut separation passed; keyboard_navigation={}",
        NSApplication::sharedApplication(d.mtm()).isFullKeyboardAccessEnabled()
    );
}

fn guarded_dispatch(panel: &QuickPanel, d: &Delegate) {
    let dir = tempfile::tempdir().unwrap();
    let storage = crate::storage::Storage::at(dir.path().join(crate::storage::NAMESPACE));
    let mut c = Controller::new();
    c.automatic = false;
    let _asr = c.install_audio_fixture(crate::audio::devices::fixture::Backend::new(storage));
    let generation = c.state.generation();
    render(panel, d, &c);
    let (action, start) = primary(panel);
    assert_eq!(action, Action::Start);
    let reply = c.fixture_catalog_refresh();
    assert!(d.ivars().controller.replace(Some(c)).is_none());
    d.ivars().audio_fixture_stroke.set(Some(None));

    // The visible button has not been repainted since discovery started.
    d.activate_quick_primary(panel, &start);
    d.with_controller(|c| {
        assert_eq!(c.state.generation(), generation);
        render(panel, d, c);
        reply.send(c.catalog.clone()).unwrap();
        c.poll_with_start_gate(|_| false);
        render(panel, d, c);
    });
    let (action, current) = primary(panel);
    assert_eq!(action, Action::Start);
    assert!(!std::ptr::eq(&*start, &*current));
    d.activate_quick_primary(panel, &start);
    d.with_controller(|c| assert_eq!(c.state.generation(), generation));
    d.activate_quick_primary(panel, &current);
    let c = d.ivars().controller.take().unwrap();
    assert_ne!(c.state.generation(), generation);
    assert_eq!(c.state.phase, Phase::Permissions);
}
