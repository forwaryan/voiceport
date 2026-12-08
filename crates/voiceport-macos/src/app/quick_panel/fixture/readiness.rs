use super::*;
use voiceport_control::readiness::Hotkey;

pub(super) fn run(panel: &QuickPanel, d: &Delegate, window: &NSWindow) {
    let evidence = std::env::var_os("VOICEPORT_QUICK_PANEL_READINESS_DIR");
    let mut c = Controller::new();
    c.automatic = false;
    c.catalog.entries[0].title = "合成来源".into();
    panel.screen_height.set(f64::INFINITY);
    panel.set_device("跟随系统输入");
    let check =
        |c: &Controller, frame: &str, status: &str, action: Option<Action>, trusted, target| {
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
                assert!(
                    button.isEnabled() && !button.isHidden() && button.isAccessibilityElement()
                );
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
    let short_reason = panel.reason.frame().size.height;
    let long_reason = "合成来源需要修复，检查已选择的本机模型是否可用。".repeat(8);
    c.catalog.entries[0].source = Err(long_reason.clone());
    check(
        &c,
        "unavailable-long",
        "当前来源不可用",
        Some(Action::Source),
        true,
        None,
    );
    assert!(panel.reason.frame().size.height > 4. * short_reason);
    assert_eq!(
        panel.reason.accessibilityLabel().unwrap().to_string(),
        long_reason
    );
    assert_eq!(panel.reason.stringValue().to_string(), long_reason);
    assert!(panel.reason.frame().max().y <= panel.status.frame().min().y);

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
    automatic_input(panel, d, window, evidence.as_deref());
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
        use crate::{
            audio::devices::fixture::Backend, delivery::model::ApplicationTarget,
            local_models::PARAFORMER, storage::Storage,
        };
        use voiceport_control::{DictationBlockReason, TranscriptionState};

        let root = tempfile::tempdir().unwrap();
        let (catalog, [_, engine]) = crate::local_runtime::fixture_catalog(root.path());
        c.state.phase = Phase::Idle;
        c.catalog = catalog;
        c.catalog.entries[0].source = Err("合成全局来源已停用。".into());
        c.workflows = crate::dictation_workflows::Workflows::load(Some(
            r#"{
                "presets":[
                    {"name":"写作","source_id":"orca:paraformer-bilingual-zh-en","language":"zh","dictionary_enabled":false},
                    {"name":"笔记","source_id":"fixture:notes-model","language":"en","dictionary_enabled":false}
                ],
                "app_rules":{
                    "enabled":true,
                    "bindings":{"com.example.Editor":"写作","com.example.Notes":"笔记"},
                    "local_sources":["com.example.Editor","com.example.Notes"]
                }
            }"#,
        ))
        .unwrap();
        let target = ApplicationTarget {
            pid: i32::MAX,
            bundle: "com.example.Editor".into(),
        };
        let notes = ApplicationTarget {
            pid: i32::MAX - 1,
            bundle: "com.example.Notes".into(),
        };
        let frontmost = || (false, Some(target.clone()));
        let project = |c: &Controller, snapshot: &menu_surface::Snapshot| {
            Readiness::project(c, snapshot, || "authorized", frontmost).action
        };
        let check_local = |c: &Controller, frame: &str, status: &str, action: Action| {
            check(c, frame, status, Some(action), true, Some(target.clone()));
        };
        let start_from_shortcut = |c: &mut Controller| {
            c.start_from_shortcut(Some(&target));
            assert_eq!(c.state.phase, Phase::Permissions);
            assert_eq!(
                c.active_app_source(),
                Some((crate::local_models::title(PARAFORMER), "zh"))
            );
            c.cancel();
        };
        check(
            &c,
            "global-unavailable",
            "当前来源不可用",
            Some(Action::Source),
            true,
            None,
        );
        let local_source = c.catalog.entries[1].source.clone();
        c.catalog.entries[1].source = Err("合成本机模型不可用".into());
        assert_eq!(
            project(&c, &menu_surface::Snapshot::read(d, &c, true)),
            Some(Action::AppRule)
        );
        c.catalog.entries[1].source = local_source;
        check_local(&c, "app-local", "就绪", Action::Start);
        assert!(panel.disclosure.isHidden() && panel.sources.isHidden());
        assert!(
            panel
                .current
                .stringValue()
                .to_string()
                .starts_with("应用规则来源：")
        );
        let start = primary(panel).1;
        assert!(window.makeFirstResponder(Some(&start)));

        let backend = Backend::new(Storage::at(root.path().join("support")));
        let asr = c.install_audio_fixture(backend.clone());
        start_from_shortcut(&mut c);

        let removed_engine = engine.with_extension("fixture-disabled");
        std::fs::rename(&engine, &removed_engine).unwrap();
        assert!(c.catalog.snapshot(PARAFORMER).is_ok() && !c.discovering());
        c.start_from_shortcut(Some(&target));
        let receipt = c.gui_dictation_receipt().unwrap();
        assert_eq!(c.state.phase, Phase::Failed);
        assert_eq!(receipt.transcription, TranscriptionState::NotStarted);
        assert_eq!(
            receipt.block_reason,
            Some(DictationBlockReason::SourceUnavailable)
        );
        let failure = c.failed_app_rule().unwrap();
        assert_eq!(
            (failure.bundle_id.as_str(), failure.scene.as_str()),
            (target.bundle.as_str(), "写作")
        );
        let generation = c.state.generation();
        assert!(d.ivars().controller.replace(Some(c)).is_none());
        d.ivars().audio_fixture_stroke.set(Some(None));

        let check_reason = |case: &str, expected: Option<&str>| {
            let reason: &objc2::runtime::AnyObject = &panel.reason;
            let unignored =
                unsafe { objc2_app_kit::NSAccessibilityUnignoredChildrenForOnlyChild(reason) }
                    .iter()
                    .any(|child| std::ptr::eq(&*child, reason));
            let in_header = NSAccessibility::accessibilityChildren(&*panel.header)
                .is_some_and(|children| children.iter().any(|child| std::ptr::eq(&*child, reason)));
            let element = panel.reason.isAccessibilityElement();
            let visible = expected.is_some();
            println!(
                "quick-panel reason {case}: visible={} element={element} unignored={unignored} header_child={in_header}",
                !panel.reason.isHidden()
            );
            assert_eq!(panel.reason.isHidden(), !visible, "{case}");
            assert_eq!(
                (element, unignored, in_header),
                (visible, visible, visible),
                "{case}: native reason accessibility must follow visibility"
            );
            if let Some(expected) = expected {
                assert_eq!(
                    panel.reason.accessibilityRole().unwrap().to_string(),
                    "AXStaticText"
                );
                assert_eq!(panel.reason.stringValue().to_string(), expected);
                assert_eq!(panel.reason.toolTip().unwrap().to_string(), expected);
                assert_eq!(
                    panel.reason.accessibilityLabel().unwrap().to_string(),
                    expected
                );
            }
        };

        // AppKit can dispatch the old Start before it has painted the failure.
        assert!(start.isEnabled());
        d.activate_quick_primary(panel, &start, project);
        d.with_controller(|c| {
            assert_eq!(
                c.state.generation(),
                generation,
                "known unavailable local route accepted a stale Start callback"
            );
            for (appearance, frame) in [
                (
                    unsafe { NSAppearanceNameAqua },
                    "app-local-unavailable-light",
                ),
                (
                    unsafe { NSAppearanceNameDarkAqua },
                    "app-local-unavailable-dark",
                ),
            ] {
                let appearance = NSAppearance::appearanceNamed(appearance).unwrap();
                window.setAppearance(Some(&appearance));
                check_local(c, frame, "应用规则来源不可用", Action::AppRule);
                assert_eq!(panel.reason.effectiveAppearance().name(), appearance.name());
                assert!(panel.reason.bounds().size.height > STATUS_HEIGHT);
                check_reason(frame, Some(&failure.issue));
                check_viewport(panel, &panel.reason);
            }
            assert_eq!(window.firstResponder().as_deref(), Some(&****panel.open));
            assert!(!start.isEnabled());

            let snapshot = menu_surface::Snapshot::read(d, c, true);
            assert_eq!(snapshot.state, "场景本机来源不可用 · 未录音");
            let other = Readiness::project(c, &snapshot, || "authorized", || (false, Some(notes)));
            assert_eq!(other.action, Some(Action::AppRule));
            assert_eq!(other.local_preset.unwrap().name, "笔记");
            panel.refresh_contents(d, c, &snapshot, &other);
            check_reason(
                "notes-target",
                Some("所选转写来源不可用，请在设置中重新选择或刷新模型。"),
            );
            let selected = Readiness::project(c, &snapshot, || "authorized", frontmost);
            panel.refresh_contents(d, c, &snapshot, &selected);
            check_reason("editor-target", Some(&failure.issue));
            let unmatched = Readiness::project(c, &snapshot, || "authorized", || (false, None));
            assert_eq!(unmatched.action, Some(Action::Source));

            let rules = c.workflows.app_rules.clone();
            assert!(c.workflows.app_rules.remove(&target.bundle));
            assert!(c.failed_app_rule().is_none());
            assert_eq!(project(c, &snapshot), Some(Action::Source));
            c.workflows.app_rules = rules;
        });
        d.activate_quick_primary(panel, &start, project);
        d.with_controller(|c| {
            assert_eq!(c.state.generation(), generation);
            assert_eq!(c.gui_dictation_receipt().as_ref(), Some(&receipt));
            assert_eq!(backend.counts(), (0, 0, 0, 0));
            asr.assert_no_job();
            std::fs::rename(&removed_engine, &engine).unwrap();
            assert!(c.failed_app_rule().is_none());
            check_local(c, "app-local-recovered", "就绪", Action::Start);
            check_reason("app-local-recovered", None);
        });
        d.activate_quick_primary(panel, &start, project);
        let mut c = d.ivars().controller.take().unwrap();
        assert_eq!(c.state.generation(), generation);
        start_from_shortcut(&mut c);
        println!(
            "quick-panel local rule: stale catalog, scoped diagnosis, old sender and focus, runtime restoration and synthetic shortcut passed"
        );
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
    let asr = c.install_audio_fixture(crate::audio::devices::fixture::Backend::new(storage));
    let generation = c.state.generation();
    render(panel, d, &c);
    let (action, start) = primary(panel);
    assert_eq!(action, Action::Start);
    let reply = c.fixture_catalog_refresh();
    assert!(d.ivars().controller.replace(Some(c)).is_none());
    d.ivars().audio_fixture_stroke.set(Some(None));

    let project =
        |c: &Controller, snapshot: &menu_surface::Snapshot| Readiness::read(c, snapshot).action;
    // The visible button has not been repainted since discovery started.
    d.activate_quick_primary(panel, &start, project);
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
    d.activate_quick_primary(panel, &start, project);
    d.with_controller(|c| assert_eq!(c.state.generation(), generation));
    d.activate_quick_primary(panel, &current, project);
    let started = d
        .ivars()
        .controller
        .borrow()
        .as_ref()
        .unwrap()
        .state
        .generation();
    assert_ne!(started, generation);
    let until = |predicate: &mut dyn FnMut(&Controller) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut ready = false;
            d.with_controller(|c| {
                c.poll_with_start_gate(|_| true);
                ready = predicate(c);
            });
            if ready {
                break;
            }
            assert!(Instant::now() < deadline, "menu audio fixture timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    until(&mut |c| c.state.phase == Phase::Recording && c.capture_level().is_some());
    d.with_controller(|c| render(panel, d, c));
    let (action, stop) = primary(panel);
    assert_eq!(action, Action::Stop);
    d.activate_quick_primary(panel, &stop, project);
    until(&mut |_| asr.complete(started));
    until(&mut |c| c.state.phase == Phase::Ready && !c.audio_input_busy());
    let c = d.ivars().controller.take().unwrap();
    assert_eq!(c.state.generation(), started);
    assert_eq!(c.transcript, "Synthetic capture result");
    assert_eq!(
        c.gui_dictation_receipt()
            .unwrap()
            .delivery
            .submitted_operations,
        0
    );
    asr.assert_no_job();
    println!("quick-panel: offscreen start and stop reach synthetic audio and ASR once");
}

fn automatic_input(
    panel: &QuickPanel,
    d: &Delegate,
    window: &NSWindow,
    evidence: Option<&std::ffi::OsStr>,
) {
    use crate::{
        controller::recent_dictations::fixture::SyntheticDictations,
        delivery::model::{ApplicationTarget, Failure},
    };
    use voiceport_control::DeliveryState;

    const TEXT: &str = "合成编辑器里的听写结果";
    let editor = ApplicationTarget {
        pid: 42,
        bundle: "com.example.Editor".into(),
    };
    let show = |c: &Controller, trusted, microphone, own_app| {
        let snapshot = menu_surface::Snapshot::read(d, c, trusted);
        let readiness = Readiness::project(
            c,
            &snapshot,
            || microphone,
            || (own_app, if own_app { None } else { Some(editor.clone()) }),
        );
        panel.refresh_contents(d, c, &snapshot, &readiness);
        assert_eq!(panel.status.stringValue().to_string(), readiness.state);
        assert_eq!(
            panel.primary.borrow().as_ref().map(|(action, _)| *action),
            readiness.action
        );
        (readiness.state, readiness.action)
    };

    let mut rig = SyntheticDictations::new();
    rig.controller.automatic = true;
    for (trusted, microphone, status) in [
        (true, "denied", "权限待检查 · 麦克风"),
        (true, "notDetermined", "权限待检查 · 麦克风"),
        (false, "authorized", "权限待检查 · 辅助功能"),
    ] {
        assert_eq!(
            show(&rig.controller, trusted, microphone, true),
            (status, Some(Action::Checks))
        );
        assert!(primary(panel).1.isEnabled());
    }
    let checks = primary(panel).1;
    let reason_with_button = panel.reason.frame().origin.y;
    assert!(window.makeFirstResponder(Some(&checks)));
    assert_eq!(
        show(&rig.controller, true, "authorized", true),
        ("自动输入已开启", None)
    );
    assert_eq!(
        panel.reason.stringValue().to_string(),
        "在要输入的应用里点击输入框，再按听写快捷键。"
    );
    assert!(!checks.isEnabled() && unsafe { checks.superview() }.is_none());
    assert_eq!(
        reason_with_button - panel.reason.frame().origin.y,
        ACTION_ROW_HEIGHT
    );
    assert_eq!(window.firstResponder().as_deref(), Some(&****panel.open));

    for (confirm, state, result_status) in [
        (true, DeliveryState::Confirmed, "已确认输入"),
        (false, DeliveryState::Uncertain, "输入结果不明"),
    ] {
        let (generation, receiver) = rig.begin_in_application(&editor.bundle, true);
        receiver.borrow_mut().confirm = confirm;
        rig.finish(generation, TEXT);
        if !confirm {
            receiver.borrow_mut().failure = Some(Failure::FocusElementChanged);
            receiver.borrow_mut().confirm = true;
            rig.poll();
        }
        let receipt = rig.controller.gui_dictation_receipt().unwrap();
        assert_eq!(receipt.delivery.state, state);
        for own_app in [false, true, false] {
            let expected = if own_app {
                ("自动输入已开启", None)
            } else {
                ("就绪", Some(Action::Start))
            };
            assert_eq!(show(&rig.controller, true, "authorized", own_app), expected);
            let card = panel.recovery_slot.subviews().firstObject().unwrap();
            let delivery = card
                .subviews()
                .iter()
                .find(|view| {
                    NSAccessibility::accessibilityIdentifier(&**view).as_deref()
                        == Some(ns_string!("voiceport.quick.delivery"))
                })
                .unwrap()
                .downcast::<NSTextField>()
                .unwrap();
            assert_eq!(delivery.stringValue().to_string(), result_status);
            assert_eq!(
                rig.controller.gui_dictation_receipt().as_ref(),
                Some(&receipt)
            );
            assert_eq!(receiver.borrow().writes, 1);
            if own_app && confirm {
                if let Some(path) = evidence {
                    panel.scroll_to_top();
                    capture(panel, window, Path::new(path), "light-auto-enabled.png");
                    capture_collapsed_comparison(panel, d, window, Path::new(path));
                }
                settings_values(panel, window, &mut rig.controller, evidence, |c| {
                    show(c, true, "authorized", true);
                });
            }
        }
    }

    rig.controller.automatic = false;
    assert_eq!(
        show(&rig.controller, false, "authorized", true),
        ("就绪", Some(Action::Start))
    );
    rig.controller.automatic = true;
    let generation = rig.controller.state.begin().unwrap();
    assert!(rig.controller.state.permissions(generation, true));
    assert_eq!(
        show(&rig.controller, true, "authorized", true),
        ("正在听写", Some(Action::Stop))
    );
    assert!(!panel.cancel.isHidden() && panel.cancel.isEnabled());
    println!(
        "quick-panel automatic input: permissions keep checks, own app removes the action row, editor → VoicePort → editor preserves confirmed and uncertain receipts and one write each, panel-only starts and recording stops"
    );
}

fn settings_values(
    panel: &QuickPanel,
    window: &NSWindow,
    c: &mut Controller,
    evidence: Option<&std::ffi::OsStr>,
    render: impl Fn(&Controller),
) {
    const DEVICE: &str = "合成麦克风 Device with a long display name";
    let original_device = panel.device.stringValue().to_string();
    let original_language = std::mem::replace(&mut c.language, "id".into());
    let normal_size = panel.document.frame().size;
    let history_height = panel.history.view.frame().size.height;
    assert_eq!(normal_size, NSSize::new(320., 245. + history_height));
    assert!(window.makeFirstResponder(Some(&panel.manage)));
    panel.set_device(DEVICE);
    render(c);

    let fields = [
        (&panel.language, "语言：Bahasa Indonesia"),
        (&panel.shortcut, "快捷键："),
        (
            &panel.device,
            "麦克风：合成麦克风 Device with a long display name",
        ),
    ];
    let children = NSAccessibility::accessibilityChildren(&*panel.header).unwrap();
    let mut present = 0;
    for (field, prefix) in fields {
        let view: &objc2::runtime::AnyObject = field;
        let matches = children
            .iter()
            .filter(|child| std::ptr::eq(&**child, view))
            .count();
        let unignored =
            unsafe { objc2_app_kit::NSAccessibilityUnignoredChildrenForOnlyChild(view) };
        let role = field.accessibilityRole().unwrap();
        let label = field.accessibilityLabel().unwrap().to_string();
        println!(
            "quick-panel setting: {label} role={role} children={matches} element={}",
            field.isAccessibilityElement()
        );
        assert!(label.starts_with(prefix));
        if matches == 1
            && unignored.iter().any(|child| std::ptr::eq(&*child, view))
            && field.isAccessibilityElement()
            && &*role == ns_string!("AXStaticText")
        {
            present += 1;
            let value = NSAccessibility::accessibilityValue(&**field).unwrap();
            assert_eq!(value.downcast::<NSString>().unwrap(), field.stringValue());
            assert_eq!(field.toolTip().unwrap().to_string(), label);
        }
    }
    let fits = |field: &NSTextField| {
        let needed = field.cell().unwrap().cellSize().width;
        let width = field.frame().size.width;
        println!(
            "quick-panel setting width: {} needs {needed}, has {width}",
            field.stringValue()
        );
        needed <= width
    };
    let device_fits = fits(&panel.device);
    let language_fits = fits(&panel.language);
    assert_eq!((present, device_fits, language_fits), (3, true, true));
    let disclosure: &objc2::runtime::AnyObject = &*panel.disclosure;
    assert!(
        children
            .iter()
            .any(|child| std::ptr::eq(&*child, disclosure))
    );
    assert_eq!(
        panel.disclosure.accessibilityRole().as_deref(),
        Some(ns_string!("AXButton"))
    );
    assert_eq!(
        NSAccessibility::accessibilityLabel(&*panel.disclosure)
            .unwrap()
            .to_string(),
        "切换转写来源，当前来源：ChatGPT"
    );
    assert_eq!(panel.document.frame().size, normal_size);
    assert_eq!(window.firstResponder().as_deref(), Some(&****panel.manage));
    let bare_captions = ["快捷键", "麦克风"];
    assert!(!children.iter().any(|child| {
        child
            .downcast::<NSTextField>()
            .is_ok_and(|field| bare_captions.contains(&field.stringValue().to_string().as_str()))
    }));

    let capture_settings = |case| {
        if let Some(path) = evidence {
            let previous = window.appearance();
            panel.scroll_to_top();
            for (theme, appearance) in [
                ("light", unsafe { NSAppearanceNameAqua }),
                ("dark", unsafe { NSAppearanceNameDarkAqua }),
            ] {
                window.setAppearance(NSAppearance::appearanceNamed(appearance).as_deref());
                check_viewport(panel, &panel.device);
                capture(
                    panel,
                    window,
                    Path::new(path),
                    &format!("settings-{case}-{theme}.png"),
                );
            }
            window.setAppearance(previous.as_deref());
        }
    };
    capture_settings("long");
    let longer = format!("{DEVICE} and a second line with a distinctive ending");
    panel.set_device(&longer);
    render(c);
    let device_frame = panel.device.frame();
    let growth = device_frame.size.height - SETTING_HEIGHT;
    assert!(growth > 0.);
    assert_eq!(
        panel.document.frame().size.height,
        normal_size.height + growth
    );
    assert!(panel.shortcut.frame().min().y > device_frame.max().y);
    assert_eq!(
        panel.device.lineBreakMode(),
        NSLineBreakMode::ByWordWrapping
    );
    assert_eq!(panel.device.stringValue().to_string(), longer);
    assert_eq!(window.firstResponder().as_deref(), Some(&****panel.manage));
    assert_eq!(
        unsafe { panel.files.nextKeyView() }.as_deref(),
        Some(&***panel.manage)
    );
    capture_settings("wrapped");
    panel.set_device("");
    render(c);
    let device: &objc2::runtime::AnyObject = &panel.device;
    assert!(panel.device.isHidden() && panel.device_caption.isHidden());
    assert!(!panel.device.isAccessibilityElement());
    assert!(panel.device.accessibilityLabel().is_none());
    assert!(
        !NSAccessibility::accessibilityChildren(&*panel.header)
            .unwrap()
            .iter()
            .any(|child| std::ptr::eq(&*child, device))
    );
    assert!(
        !unsafe { objc2_app_kit::NSAccessibilityUnignoredChildrenForOnlyChild(device) }
            .iter()
            .any(|child| std::ptr::eq(&*child, device))
    );
    c.language = original_language;
    panel.set_device(&original_device);
    render(c);
    assert_eq!(panel.document.frame().size, normal_size);
}

fn capture_collapsed_comparison(panel: &QuickPanel, d: &Delegate, window: &NSWindow, path: &Path) {
    let previous = window.appearance();
    let appearances = [
        ("light", unsafe { NSAppearanceNameAqua }),
        ("dark", unsafe { NSAppearanceNameDarkAqua }),
    ];
    for state in ["confirmed", "submitted"] {
        if state == "submitted" {
            let (height, _, _) = panel.fixture_recovery(d, false);
            panel.position(panel.layout_for(0, panel.history.view.frame().size.height, height));
            panel.relink_key_views();
        }
        panel.scroll_to_top();
        let viewport = panel.scroll.bounds().size;
        assert_eq!(viewport.width, WIDTH);
        assert_eq!(viewport.height, panel.document.frame().size.height);
        println!(
            "quick-panel comparison: {state} width_pt={} height_pt={} header_pt={} footer_pt={} result_pt={}",
            viewport.width,
            viewport.height,
            panel.header.frame().size.height,
            panel.toolbar.frame().size.height,
            panel.recovery_slot.frame().size.height,
        );
        for (theme, appearance) in appearances {
            window.setAppearance(NSAppearance::appearanceNamed(appearance).as_deref());
            capture(
                panel,
                window,
                path,
                &format!("comparison-{theme}-{state}.png"),
            );
        }
    }
    window.setAppearance(previous.as_deref());
}
