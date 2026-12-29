//! In-memory status for both menu-bar surfaces. Device discovery has its own
//! read-only worker so an idle menu query does not reserve the recording lane.
use super::*;
use crate::{
    controller::{FailedAppRule, VisibleTranscript},
    writeback::WritebackOutcome,
};
use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

fn writeback_issue(c: &Controller) -> Option<WritebackOutcome> {
    let generation = c.state.generation();
    if c.state.phase != Phase::Ready
        || c.busy()
        || !matches!(c.visible_transcript, Some(VisibleTranscript::Final(id)) if id == generation)
        || c.transcript.trim().is_empty()
    {
        return None;
    }
    let receipt = c
        .gui_dictation_receipt()
        .filter(|r| r.generation == generation)?;
    WritebackOutcome::for_gui(&receipt).filter(|outcome| *outcome != WritebackOutcome::Written)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RecoveryKind {
    SceneRule(FailedAppRule),
    Fragment,
    Delivery,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Recovery {
    generation: u64,
    kind: RecoveryKind,
}

impl Recovery {
    fn read(d: &Delegate, c: &Controller) -> Option<Self> {
        let iv = d.ivars();
        if c.busy()
            || d.settings_locked()
            || iv.quitting.get()
            || iv.permission_rx.borrow().is_some()
            || iv.pending_hotkey.borrow().is_some()
            || iv
                .control
                .try_borrow()
                .map_or(true, |control| control.preparing())
        {
            return None;
        }
        let generation = c.state.generation();
        let kind = match c.state.phase {
            Phase::Failed => c
                .failed_app_rule()
                .map(RecoveryKind::SceneRule)
                .or_else(|| {
                    interrupted_dictation::FragmentPlan::read_gui(c).map(|_| RecoveryKind::Fragment)
                })?,
            Phase::Ready if writeback_issue(c).is_some() => RecoveryKind::Delivery,
            _ => return None,
        };
        Some(Self { generation, kind })
    }

    fn title(&self) -> &'static str {
        match self.kind {
            RecoveryKind::SceneRule(_) => "检查此规则…",
            RecoveryKind::Fragment => "查看保留片段…",
            RecoveryKind::Delivery => "查看投递回执…",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Snapshot {
    pub appearance: StatusAppearance,
    pub state: &'static str,
    pub shortcut: String,
    shortcut_instruction: &'static str,
    hotkey_failed: bool,
    source: String,
    pub toggle_title: &'static str,
    pub can_toggle: bool,
    pub can_cancel: bool,
    pub trusted: bool,
    can_copy: bool,
    output_notice: Option<&'static str>,
    pub idle: bool,
}

impl Snapshot {
    pub(super) fn read(d: &Delegate, c: &Controller, trusted: bool) -> Self {
        let iv = d.ivars();
        let preparing = iv.permission_rx.borrow().is_some();
        let returning = iv.pending_hotkey.borrow().is_some()
            || iv
                .quick_panel
                .get()
                .is_some_and(quick_panel::QuickPanel::dictation_handoff_pending);
        let locked = d.settings_locked() || iv.quitting.get();
        let hotkey_failed = iv.hotkey_error.borrow().is_some();
        let opening = c.opening_microphone();
        let recording = c.state.phase == Phase::Recording;
        let busy = c.busy();
        let release_notice = c.audio_release_notice();
        let capture_stage = c.capture_stage();
        let writeback = writeback_issue(c);
        use StatusAppearance::{Attention, Ready, Recording, Working};
        let (appearance, state) = if let Some(notice) = release_notice {
            (
                if c.audio_capture_fault().is_some() {
                    Attention
                } else {
                    Working
                },
                notice,
            )
        } else if c.state.phase == Phase::Failed
            && let Some(fault) = c.audio_capture_fault()
        {
            (
                Attention,
                crate::audio::capture_trace::failure_title(fault.stage),
            )
        } else if let Some(stage) = capture_stage {
            let appearance = if recording { Recording } else { Working };
            (appearance, stage.title())
        } else if c.state.phase == Phase::Failed
            && let Some((title, _)) = c.app_source_issue()
        {
            (Attention, title)
        } else {
            match c.state.phase {
                Phase::Recording => (Recording, "正在听写"),
                Phase::Permissions if opening => (Working, "正在打开麦克风"),
                Phase::Permissions => (Working, "正在准备权限"),
                Phase::Transcribing if c.finalizing_capture() => (Working, "正在停止麦克风"),
                Phase::Transcribing => (Working, "正在转写"),
                Phase::Delivering => (Working, "正在输入文字"),
                Phase::Stopping => (Working, "正在停止"),
                _ if c.file_jobs.busy() => (Working, "正在处理音频文件"),
                _ if c.source_tests.busy() => (Working, "正在测试来源"),
                _ if preparing => (Working, "正在准备权限"),
                _ if returning => (Working, "正在返回输入位置"),
                Phase::Ready if writeback.is_some() => (Attention, writeback.unwrap().title()),
                _ if hotkey_failed => (Attention, "快捷键需要设置"),
                _ if c.automatic && !trusted => (Attention, "需要辅助功能授权"),
                Phase::Failed => (Attention, "需要处理 · 打开查看"),
                Phase::Ready => (Ready, "转写完成"),
                Phase::Idle => (Ready, "就绪"),
            }
        };
        let controls_locked = preparing || returning || locked;
        Self {
            appearance,
            state,
            shortcut: iv.shortcut_binding.get().label(),
            shortcut_instruction: iv.shortcut_mode.get().instruction(),
            hotkey_failed,
            source: c
                .active_app_source()
                .map_or_else(|| quick_panel::selected_title(c), |(title, _)| title)
                .into(),
            toggle_title: if opening {
                "取消麦克风准备"
            } else if recording {
                "停止并转写"
            } else {
                "开始听写"
            },
            can_toggle: !controls_locked
                && (opening || recording || (!busy && release_notice.is_none())),
            can_cancel: !iv.quitting.get() && ((busy && !c.file_jobs.busy()) || returning),
            trusted,
            can_copy: !controls_locked && !busy && c.has_latest_result(),
            output_notice: c.latest_output_notice(),
            idle: !controls_locked && !busy,
        }
    }
}

impl Delegate {
    pub(super) fn refresh_menu_snapshot(&self, c: &Controller, trusted: bool) -> Snapshot {
        let iv = self.ivars();
        if iv.context_menu_visible.get() {
            self.update_context_recovery(Recovery::read(self, c));
        }
        let next = Snapshot::read(self, c, trusted);
        let mut cached = iv.menu_snapshot.borrow_mut();
        if cached.as_ref() != Some(&next) {
            self.publish_menu_snapshot(cached.as_ref(), &next);
            *cached = Some(next.clone());
        }
        next
    }

    pub(super) fn prepare_context_menu(&self) {
        if let Some(snapshot) = self.ivars().menu_snapshot.borrow().as_ref() {
            self.apply_context_menu(snapshot);
        }
        self.update_context_recovery(self.current_recovery());
        self.apply_overlay_menu();
        let iv = self.ivars();
        iv.overlay_preview_generation.set(None);
        self.with_controller(|c| self.apply_preview_menu(c, true));
        self.prepare_update_menu();
    }

    fn update_context_recovery(&self, next: Option<Recovery>) {
        let iv = self.ivars();
        let Some(menu) = iv.context_menu.get() else {
            return;
        };
        if iv
            .menu_recovery
            .borrow()
            .as_ref()
            .map(|(recovery, _)| recovery)
            == next.as_ref()
        {
            return;
        }
        // Use a fresh sender whenever the projection changes, including while tracking.
        if let Some((_, previous)) = iv.menu_recovery.take() {
            menu.removeItem(&previous);
        }
        if let Some(recovery) = next {
            let item = self.menu_item(recovery.title(), sel!(showContextRecovery:), "");
            menu.insertItem_atIndex(&item, 1);
            iv.menu_recovery.replace(Some((recovery, item)));
        }
    }

    fn current_recovery(&self) -> Option<Recovery> {
        Recovery::read(self, self.ivars().controller.try_borrow().ok()?.as_ref()?)
    }

    fn context_recovery_for(&self, sender: &NSMenuItem) -> Option<Recovery> {
        let displayed = self.ivars().menu_recovery.borrow();
        let (recovery, item) = displayed.as_ref()?;
        if !std::ptr::eq(sender, &**item) {
            return None;
        }
        self.current_recovery()
            .filter(|current| current == recovery)
    }

    pub(super) fn show_context_recovery(&self, sender: &NSMenuItem) {
        let Some(recovery) = self.context_recovery_for(sender) else {
            return;
        };
        if let RecoveryKind::SceneRule(rule) = &recovery.kind {
            self.show_failed_app_rule(recovery.generation, rule);
        } else {
            self.show_workbench_page(workbench::Page::Result);
            if recovery.kind == RecoveryKind::Delivery
                && self.current_recovery() == Some(recovery)
                && let Some(page) = self.ivars().dictation_result.get()
            {
                page.open_details();
                self.refresh();
            }
        }
    }

    pub(super) fn apply_preview_menu(&self, c: &Controller, opening: bool) {
        let iv = self.ivars();
        let offer = iv
            .overlay
            .try_borrow()
            .ok()
            .and_then(|overlay| overlay.preview_offer(c));
        self.apply_preview_offer(offer, opening);
    }

    fn apply_preview_offer(&self, offer: Option<(u64, bool)>, opening: bool) {
        let iv = self.ivars();
        let generation = offer.map(|(generation, _)| generation);
        if opening {
            iv.overlay_preview_generation.set(generation);
        } else if generation != iv.overlay_preview_generation.get() {
            // Do not bind a menu that is already tracking to a new round.
            iv.overlay_preview_generation.set(None);
        }
        if let Some(item) = iv.overlay_preview_menu.get() {
            let visible = iv.overlay_preview_generation.get().is_some();
            item.setHidden(!visible);
            item.setState(status_overlay::checked(
                visible && offer.is_some_and(|(_, expanded)| expanded),
            ));
        }
    }

    pub(super) fn apply_overlay_menu(&self) {
        if let Some(item) = self.ivars().overlay_menu.get() {
            let state = status_overlay::checked(status_overlay::enabled());
            if item.state() != state {
                item.setState(state);
            }
        }
    }

    fn publish_menu_snapshot(&self, previous: Option<&Snapshot>, next: &Snapshot) {
        let iv = self.ivars();
        let name = voiceport_core::test_build::application_name();
        if let Some(button) = iv.status.get().and_then(|status| status.button(self.mtm())) {
            self.update_status_icon(&button, next.appearance);
            if previous.is_none_or(|old| old.state != next.state || old.source != next.source) {
                button.setAccessibilityLabel(Some(&NSString::from_str(&format!(
                    "{name} · {} · {}",
                    next.source, next.state
                ))));
            }
            if previous.is_none_or(|old| {
                old.state != next.state
                    || old.source != next.source
                    || old.shortcut != next.shortcut
                    || old.shortcut_instruction != next.shortcut_instruction
            }) {
                button.setToolTip(Some(&NSString::from_str(&format!(
                    "{name} · {}\n当前转写：{}\n{} {}\n点击快速切换 · 右键更多操作",
                    next.state, next.source, next.shortcut, next.shortcut_instruction
                ))));
            }
        }
        if iv.context_menu_visible.get() {
            self.apply_context_menu(next);
        }
    }

    pub(super) fn apply_context_menu(&self, snapshot: &Snapshot) {
        let iv = self.ivars();
        if let Some(item) = iv.menu_state.get() {
            let name = voiceport_core::test_build::application_name();
            set_menu_title(item, &format!("{name} · {}", snapshot.state));
        }
        if let Some(item) = iv.menu_shortcut.get() {
            let help = if snapshot.hotkey_failed {
                "快捷键未注册，请在设置中更换"
            } else {
                snapshot.shortcut_instruction
            };
            set_menu_title(item, &format!("{} · {help}", snapshot.shortcut));
        }
        if let Some(item) = iv.menu_toggle.get() {
            set_menu_title(item, snapshot.toggle_title);
            set_menu_enabled(item, snapshot.can_toggle);
        }
        if let Some(item) = iv.menu_without_history.get() {
            set_menu_enabled(
                item,
                snapshot.idle && snapshot.can_toggle && !self.selection_write_pending(),
            );
        }
        if let Some(item) = iv.menu_copy.get() {
            set_menu_enabled(item, snapshot.can_copy);
        }
        if let Some(item) = iv.menu_output_notice.get() {
            set_menu_title(item, snapshot.output_notice.unwrap_or_default());
            item.setHidden(snapshot.output_notice.is_none());
        }
    }

    pub(super) fn poll_menu_device(&self) {
        let iv = self.ivars();
        if iv.quitting.get() {
            return;
        }
        let slot = iv.controller.borrow();
        if let Some(c) = slot.as_ref() {
            let visible = !c.audio_input_busy()
                && iv
                    .quick_panel
                    .get()
                    .is_some_and(quick_panel::QuickPanel::is_shown);
            iv.menu_device.borrow_mut().poll(
                c.microphone_uid.as_deref(),
                visible,
                Instant::now(),
                query_device,
            );
        }
    }
}

#[cfg(debug_assertions)]
pub(super) fn isolated_recovery_regression(mtm: MainThreadMarker) {
    use crate::{
        controller::recent_dictations::fixture::SyntheticDictations,
        delivery::model::Failure,
        dictation_workflows::Workflows,
        storage::{NAMESPACE, Storage},
    };

    let d = Delegate::new(mtm);
    d.build_context_menu();
    let menu = d.ivars().context_menu.get().unwrap();
    let actions: Vec<_> = menu
        .itemArray()
        .iter()
        .filter_map(|item| item.action())
        .collect();
    for removed in [
        sel!(showFileTranscription:),
        sel!(showSources:),
        sel!(showFirstRunChecks:),
        sel!(manageModels:),
        sel!(microphoneSettings:),
        sel!(cancel:),
        sel!(toggleAutoUpdate:),
    ] {
        assert!(
            !actions.contains(&removed),
            "trimmed context menu still exposes a removed action"
        );
    }
    for kept in [
        sel!(showWindow:),
        sel!(toggle:),
        sel!(copyText:),
        sel!(startSelectionReplacement:),
        sel!(toggleDictationOverlay:),
        sel!(toggleDictationOverlayPreview:),
        sel!(updateVoicePort:),
        sel!(terminate:),
    ] {
        assert!(
            actions.contains(&kept),
            "context menu is missing a core action"
        );
    }
    let preview = d.ivars().overlay_preview_menu.get().unwrap();
    assert!(preview.isHidden());
    d.apply_preview_offer(Some((1, false)), true);
    assert!(!preview.isHidden());
    assert_eq!(preview.state(), NSControlStateValueOff);
    d.apply_preview_offer(Some((1, true)), false);
    assert_eq!(preview.state(), NSControlStateValueOn);
    d.apply_preview_offer(None, false);
    assert!(preview.isHidden());
    assert_eq!(d.ivars().overlay_preview_generation.get(), None);
    d.apply_preview_offer(Some((1, false)), true);
    d.apply_preview_offer(Some((2, true)), false);
    assert!(preview.isHidden());
    assert_eq!(d.ivars().overlay_preview_generation.get(), None);
    let mut rig = SyntheticDictations::new();
    let (generation, target) = rig.begin(true, true);
    target.borrow_mut().confirm = false;
    rig.finish(generation, "Synthetic current result");
    d.ivars().controller.replace(Some(rig.controller));
    d.ivars().context_menu_visible.set(true);
    d.prepare_context_menu();
    assert!(d.ivars().menu_recovery.borrow().is_none()); // Still awaiting readback.
    let baseline_items = menu.numberOfItems();
    rig.controller = d.ivars().controller.take().unwrap();
    target.borrow_mut().failure = Some(Failure::FocusElementChanged);
    target.borrow_mut().confirm = true;
    rig.poll();
    d.ivars().controller.replace(Some(rig.controller));

    let refresh_tracking = || {
        d.with_controller(|c| {
            d.refresh_menu_snapshot(c, false);
        });
    };
    refresh_tracking();
    assert_eq!(menu.numberOfItems(), baseline_items + 1);
    assert!(d.ivars().menu_recovery.borrow().is_some());
    let check_item = |title: &str| {
        let (recovery, item) = d.ivars().menu_recovery.borrow().as_ref().unwrap().clone();
        assert_eq!(recovery.title(), title);
        assert_eq!(menu.numberOfItems(), baseline_items + 1);
        assert_eq!(menu.indexOfItem(&item), 1);
        assert_eq!(item.title().to_string(), title);
        assert_eq!(item.action(), Some(sel!(showContextRecovery:)));
        assert_eq!(d.context_recovery_for(&item), Some(recovery));
        item
    };
    let stale = |item: &NSMenuItem| {
        assert_eq!(d.context_recovery_for(item), None);
        unsafe {
            let _: () = msg_send![&*d, showContextRecovery: item];
        }
        assert!(d.ivars().window.get().is_none());
    };
    let open = |title| {
        d.prepare_context_menu();
        check_item(title)
    };
    let receipt = check_item("查看投递回执…");
    refresh_tracking();
    assert!(std::ptr::eq(&*receipt, &*check_item("查看投递回执…")));
    assert_eq!(target.borrow().writes, 1);
    d.with_controller(|c| c.transcript.clear());
    stale(&receipt); // Click before the menu refresh sees the cleared text.
    refresh_tracking();
    assert_eq!(menu.numberOfItems(), baseline_items);
    assert_eq!(menu.indexOfItem(&receipt), -1);
    assert_eq!(target.borrow().writes, 1);

    for (automatic, failure, text, writes) in [
        (true, Some(Failure::Focus), "No target", 0),
        (
            true,
            Some(Failure::FocusApplicationChanged),
            "Window changed",
            0,
        ),
        (
            true,
            Some(Failure::FocusElementChanged),
            "Control changed",
            0,
        ),
        (true, None, "Confirmed full text", 1),
        (true, None, " \n", 0),
        (false, None, "Panel only", 0),
    ] {
        rig.controller = d.ivars().controller.take().unwrap();
        let (generation, receiver) = rig.begin(true, automatic);
        receiver.borrow_mut().failure = failure;
        rig.finish(generation, text);
        assert_eq!(receiver.borrow().writes, writes);
        if writes == 0 {
            assert_eq!(receiver.borrow().snapshot.text, "A|B");
        }
        let original = rig.controller.transcript.clone();
        d.ivars().controller.replace(Some(rig.controller));
        refresh_tracking();
        d.with_controller(|c| {
            let snapshot = Snapshot::read(&d, c, true);
            assert_eq!(c.transcript, original);
            if failure.is_some() {
                assert_eq!(c.transcript, text);
                assert_eq!(snapshot.state, "未写入");
            } else {
                assert!(snapshot.appearance == StatusAppearance::Ready);
            }
        });
        if failure.is_some() {
            check_item("查看投递回执…");
        } else {
            assert!(d.ivars().menu_recovery.borrow().is_none());
        }
    }

    rig.controller = d.ivars().controller.take().unwrap();
    let (generation, receiver) = rig.begin(true, true);
    rig.delivery().preview("confirmed prefix");
    assert_eq!(receiver.borrow().snapshot.text, "Aconfirmed prefixB");
    receiver.borrow_mut().failure = Some(Failure::FocusElementChanged);
    rig.finish(generation, "confirmed prefix and the full draft");
    assert_eq!(receiver.borrow().writes, 1);
    assert_eq!(
        rig.controller.transcript,
        "confirmed prefix and the full draft"
    );
    assert_eq!(
        Snapshot::read(&d, &rig.controller, true).state,
        "已部分写入"
    );
    d.ivars().controller.replace(Some(rig.controller));
    open("查看投递回执…");

    d.with_controller(|c| {
        assert_eq!(c.state.phase, Phase::Ready);
        d.ivars()
            .pending_hotkey
            .replace(Some(crate::hotkey::KeyPress {
                stroke: crate::hotkey::Stroke::fixture_stroke(1),
                at: Instant::now(),
                application: None,
                target: None,
                binding: None,
            }));
        let returning = Snapshot::read(&d, c, true);
        d.ivars().pending_hotkey.take();

        let (_sender, receiver) = mpsc::channel();
        d.ivars().permission_rx.replace(Some(receiver));
        let preparing = Snapshot::read(&d, c, true);
        d.ivars().permission_rx.take();
        assert_eq!(
            [returning.state, preparing.state],
            ["正在返回输入位置", "正在准备权限"]
        );
        assert!(returning.appearance == StatusAppearance::Working);
        assert!(preparing.appearance == StatusAppearance::Working);
        assert_eq!(Snapshot::read(&d, c, true).state, "已部分写入");
    });

    d.with_controller(|c| SyntheticDictations::reject_missing_scene_model(c, true));
    let rule = open("检查此规则…");
    d.with_controller(|c| {
        c.workflows
            .presets
            .push(crate::dictation_workflows::Preset {
                name: "写作".into(),
                source_id: crate::local_models::PARAFORMER.into(),
                language: "zh".into(),
                dictionary_enabled: false,
                output_rules: Default::default(),
            });
    });
    stale(&rule);
    refresh_tracking();
    assert_eq!(menu.numberOfItems(), baseline_items);

    let folder = tempfile::tempdir().unwrap();
    d.with_controller(|c| SyntheticDictations::reject_missing_scene_model(c, false));
    let old_model = open("检查此规则…");
    d.with_controller(|c| SyntheticDictations::reject_missing_scene_model(c, false));
    stale(&old_model); // Same action in a new session, before refresh or reopening.
    refresh_tracking();
    let previous_issue = check_item("检查此规则…");
    stale(&old_model);
    d.with_controller(|c| {
        c.catalog = crate::local_models::Catalog::pending(crate::local_models::PARAFORMER);
    });
    stale(&previous_issue); // The same rule now has a different preflight issue.
    refresh_tracking();
    let current = check_item("检查此规则…");
    #[cfg(target_arch = "aarch64")]
    {
        // These headers pass catalog preflight but cannot initialize a recognizer.
        use crate::local_models::{Catalog, PARAFORMER};
        let runtime = folder.path().join("runtime");
        let weights = folder.path().join("paraformer-bilingual-zh-en");
        std::fs::create_dir(&runtime).unwrap();
        std::fs::create_dir(&weights).unwrap();
        std::fs::write(runtime.join("package.json"), br#"{"version":"1.12.37"}"#).unwrap();
        for name in ["libsherpa-onnx-c-api.dylib", "libonnxruntime.1.23.2.dylib"] {
            std::fs::write(runtime.join(name), [0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0, 0, 1]).unwrap();
        }
        for name in ["encoder.int8.onnx", "decoder.int8.onnx", "tokens.txt"] {
            std::fs::write(weights.join(name), [1]).unwrap();
        }
        d.with_controller(|c| {
            c.catalog = Catalog::discover(folder.path(), &runtime, PARAFORMER, "aarch64");
            assert!(c.catalog.snapshot(PARAFORMER).is_ok());
        });
        stale(&current);
        refresh_tracking();
        assert_eq!(menu.numberOfItems(), baseline_items);
    }
    d.with_controller(|c| c.workflows = Workflows::default());
    stale(&current);

    #[cfg(target_arch = "aarch64")]
    {
        use crate::{
            local_models::{PARAFORMER, RUNTIME_VERSION, SessionSource, local_entry},
            local_runtime::{fixture_catalog, install_fixture_sherpa, with_fixture_stage_input},
            model_library::{MODELS, Paths},
        };
        let root = tempfile::tempdir().unwrap();
        let (catalog, [ort, sherpa]) = fixture_catalog(root.path());
        let paths = Paths {
            root: root.path().into(),
        };
        let definition = MODELS.iter().find(|model| model.id == PARAFORMER).unwrap();
        let good = root.path().join("replacement.dylib");
        std::fs::copy(&sherpa, &good).unwrap();
        install_fixture_sherpa(root.path(), &ort, &sherpa, RUNTIME_VERSION, false);
        let mut generation = 0;
        d.with_controller(|c| {
            c.catalog = catalog.clone();
            SyntheticDictations::reject_missing_scene_model(c, false);
            assert!(
                c.app_source_issue()
                    .unwrap()
                    .1
                    .contains("Unsupported sherpa-onnx ABI")
            );
            generation = c.state.generation();
        });
        let failed_engine = open("检查此规则…");
        refresh_tracking();
        assert!(std::ptr::eq(&*failed_engine, &*check_item("检查此规则…")));
        d.with_controller(|c| {
            c.state.phase = Phase::Permissions;
            assert!(c.busy());
        });
        stale(&failed_engine);
        d.with_controller(|c| c.state.phase = Phase::Failed);
        assert!(d.context_recovery_for(&failed_engine).is_some());

        std::fs::rename(good, &sherpa).unwrap();
        d.with_controller(|c| {
            let model = paths.discover(definition).unwrap();
            assert_eq!(
                c.catalog.snapshot(PARAFORMER).unwrap(),
                SessionSource::Local(model.clone())
            );
            c.catalog.entries.retain(|entry| entry.id != PARAFORMER);
            c.catalog.entries.push(local_entry(PARAFORMER, model));
            assert_eq!(c.state.generation(), generation);
            assert_eq!(c.state.phase, Phase::Failed);
        });
        assert!(
            d.context_recovery_for(&failed_engine).is_none(),
            "same-path engine replacement left the old sender eligible"
        );
        stale(&failed_engine);
        refresh_tracking();
        assert_eq!(menu.numberOfItems(), baseline_items);
        println!("status menu recovery: same-path engine replacement revoked the original sender");

        // Preflight sees the good A; the actual staging opens the incompatible B.
        let incoming = root.path().join("incoming");
        std::fs::create_dir(&incoming).unwrap();
        let wrong_abi = incoming.join(sherpa.file_name().unwrap());
        install_fixture_sherpa(root.path(), &ort, &wrong_abi, RUNTIME_VERSION, false);
        let repair = root.path().join("repaired.dylib");
        std::fs::copy(&sherpa, &repair).unwrap();
        let runtime = sherpa.clone();
        with_fixture_stage_input(
            move || std::fs::rename(wrong_abi, runtime).unwrap(),
            || {
                d.with_controller(|c| {
                    SyntheticDictations::reject_missing_scene_model(c, false);
                    assert!(
                        c.app_source_issue()
                            .unwrap()
                            .1
                            .contains("Unsupported sherpa-onnx ABI")
                    );
                    generation = c.state.generation();
                });
            },
        );
        assert!(
            d.current_recovery().is_some(),
            "the engine actually staged and rejected must remain eligible for recovery"
        );
        let rejected = open("检查此规则…");
        stale(&failed_engine);
        assert!(d.context_recovery_for(&rejected).is_some());
        std::fs::rename(repair, sherpa).unwrap();
        d.with_controller(|c| assert_eq!(c.state.generation(), generation));
        stale(&rejected);
        refresh_tracking();
        assert_eq!(menu.numberOfItems(), baseline_items);
        println!("status menu recovery: attributed failure to the engine actually staged");
    }

    let storage = Storage::at(folder.path().canonicalize().unwrap().join(NAMESPACE));
    d.with_controller(|c| SyntheticDictations::retain_interrupted(c, &storage));
    let fragment = open("查看保留片段…");
    d.with_controller(|c| {
        assert!(c.gui_fragment_retained());
        assert_eq!(c.state.phase, Phase::Failed);
        c.cancel();
        assert!(!c.gui_fragment_retained());
    });
    stale(&fragment);
    d.prepare_context_menu();
    assert!(d.ivars().menu_recovery.borrow().is_none());
    assert_eq!(target.borrow().writes, 1);
    println!("status menu recovery: three native items and stale selector rejection passed");
}

fn set_menu_title(item: &NSMenuItem, text: &str) {
    let title = NSString::from_str(text);
    if !item.title().isEqualToString(&title) {
        item.setTitle(&title);
    }
}

fn set_menu_enabled(item: &NSMenuItem, enabled: bool) {
    if item.isEnabled() != enabled {
        item.setEnabled(enabled);
    }
}

const DEVICE_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
use crate::audio::devices::Device;

pub(super) struct DeviceResult {
    pub(super) label: Result<Option<String>, String>,
    pub(super) inputs: Result<Vec<Device>, String>,
}

#[derive(Default)]
pub(super) struct DeviceRefresh {
    preferred: Option<String>,
    generation: u64,
    in_flight: Option<(u64, Receiver<DeviceResult>)>,
    next: Option<Instant>,
    cached: Option<DeviceResult>,
}

impl DeviceRefresh {
    pub(super) fn poll(
        &mut self,
        preferred: Option<&str>,
        visible: bool,
        now: Instant,
        launch: impl FnOnce(Option<String>) -> std::io::Result<Receiver<DeviceResult>>,
    ) {
        if self.preferred.as_deref() != preferred {
            self.preferred = preferred.map(str::to_owned);
            self.generation += 1;
            self.cached = None;
            self.next = None;
        }
        if let Some((generation, receiver)) = &self.in_flight {
            let reply = match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => Some(DeviceResult::failed("读取中断")),
                Err(TryRecvError::Empty) => None,
            };
            if let Some(reply) = reply {
                if *generation == self.generation {
                    self.cached = Some(reply);
                    self.next = Some(now + DEVICE_REFRESH_INTERVAL);
                }
                self.in_flight = None;
            }
        }
        if visible && self.in_flight.is_none() && self.next.is_none_or(|next| now >= next) {
            match launch(self.preferred.clone()) {
                Ok(receiver) => self.in_flight = Some((self.generation, receiver)),
                Err(_) => {
                    self.cached = Some(DeviceResult::failed("无法启动设备读取"));
                    self.next = Some(now + DEVICE_REFRESH_INTERVAL);
                }
            }
        }
    }

    pub(super) fn choices(&self, now: Instant) -> Option<&[Device]> {
        self.next.filter(|deadline| now < *deadline)?;
        self.cached.as_ref()?.inputs.as_deref().ok()
    }

    pub(super) fn label(&self, preferred: Option<&str>) -> String {
        let choice = if preferred.is_some() {
            "指定输入"
        } else {
            "跟随系统输入"
        };
        match self
            .cached
            .as_ref()
            .filter(|_| self.preferred.as_deref() == preferred)
            .map(|result| &result.label)
        {
            Some(Ok(Some(name))) => format!("{choice} · {name}"),
            Some(Ok(None)) if preferred.is_some() => "指定输入暂不可用 · 保留设置".into(),
            Some(Ok(None) | Err(_)) => format!("{choice} · 设备待确认"),
            None => choice.into(),
        }
    }
}

impl DeviceResult {
    fn failed(message: &str) -> Self {
        Self {
            label: Err(message.into()),
            inputs: Err(message.into()),
        }
    }
}

fn query_device(preferred: Option<String>) -> std::io::Result<Receiver<DeviceResult>> {
    let (reply, receive) = mpsc::channel();
    std::thread::Builder::new()
        .name("voiceport-menu-device".into())
        .spawn(move || {
            let result = objc2::rc::autoreleasepool(|_| {
                use crate::audio::devices;
                let inputs = devices::inputs();
                let label = if let Some(uid) = preferred.as_deref() {
                    inputs.as_ref().map_err(String::clone).map(|items| {
                        items
                            .iter()
                            .find(|device| device.uid == uid)
                            .map(Device::label)
                    })
                } else {
                    devices::menu_input_name(None)
                };
                DeviceResult { label, inputs }
            });
            let _ = reply.send(result);
        })?;
    Ok(receive)
}
