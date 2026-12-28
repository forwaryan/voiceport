use super::*;
use crate::{
    audio::devices::fixture::Backend,
    local_models::SessionSource,
    storage::{NAMESPACE, Storage},
};

fn rig() -> (
    tempfile::TempDir,
    Controller,
    Backend,
    crate::controller::AudioFixtureAsr,
) {
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let backend = Backend::new(Storage::at(
        root.path().canonicalize().unwrap().join(NAMESPACE),
    ));
    let mut controller = Controller::new();
    let asr = controller.install_audio_fixture(backend.clone());
    (root, controller, backend, asr)
}

fn until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "synthetic audio did not reach expected state"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn read(catalog: &mut Catalog, c: &Controller) {
    catalog.request();
    until(|| {
        catalog.poll(!c.audio_input_busy(), || c.input_device_snapshot());
        !catalog.requested() && !c.audio_input_busy()
    });
}

fn activity(c: &Controller) -> Activity {
    Activity::read(c, false, c.microphone_route().is_some())
}

#[test]
fn lists_saved_choice_and_system_snapshot_independently_then_expires_cached_rows() {
    let (_root, c, backend, asr) = rig();
    let mut catalog = Catalog::default();
    read(&mut catalog, &c);
    let now = Instant::now();
    let (rows, selected) = catalog.choices(Some("fixture-2"), now);
    assert!(matches!(&rows[selected], Choice::Device(device) if device.uid == "fixture-2"));
    assert_eq!(catalog.choices(None, now).1, 0);
    assert!(catalog.system(now).contains("Synthetic input 1"));
    assert!(catalog.permission(now).contains("已允许"));
    assert_eq!(activity(&c), Activity::Idle);
    assert_eq!(backend.counts(), (0, 0, 0, 0));

    let stale = now + SNAPSHOT_AGE;
    let (rows, selected) = catalog.choices(Some("fixture-2"), stale);
    assert_eq!(rows.len(), 2);
    assert!(matches!(&rows[selected], Choice::Retained(Some(device)) if device.uid == "fixture-2"));
    assert!(!catalog.can_choose("fixture-2", stale));
    assert!(catalog.system(stale).contains("旧快照"));
    assert!(catalog.permission(stale).contains("旧快照"));

    backend.disconnect(2);
    backend.set_authorized(false);
    read(&mut catalog, &c);
    let now = Instant::now();
    let (rows, selected) = catalog.choices(Some("fixture-2"), now);
    assert_eq!(rows[selected], Choice::Retained(None));
    assert!(catalog.permission(now).contains("已拒绝"));
    assert!(!catalog.can_choose("fixture-2", now));
    assert_eq!(backend.counts(), (0, 0, 0, 0));
    asr.assert_no_job();
}

#[test]
fn changing_default_and_hidden_query_keep_preview_separate_from_admission() {
    let (_root, c, backend, _) = rig();
    let mut catalog = Catalog::default();
    let (resume, entered) = backend.block_next_default_query();
    catalog.request();
    catalog.poll(true, || c.input_device_snapshot());
    entered.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(
        Activity::read(&c, catalog.reading(), false),
        Activity::Reading
    );
    assert!(c.read_microphones().is_err());
    backend.set_default(2);
    resume.send(()).unwrap();
    until(|| {
        catalog.poll(!c.audio_input_busy(), || {
            unreachable!("query already started")
        });
        !catalog.requested() && !c.audio_input_busy()
    });
    let now = Instant::now();
    assert!(catalog.system(now).contains("默认输入已变化"));
    assert!(catalog.can_choose("fixture-2", now));
    assert!(catalog.permission(now).contains("已允许"));
    assert_eq!(backend.counts(), (0, 0, 0, 0));

    let (resume, entered) = backend.block_next_default_query();
    catalog.request();
    catalog.poll(true, || c.input_device_snapshot());
    entered.recv_timeout(Duration::from_secs(3)).unwrap();
    catalog.suspend();
    assert_eq!(activity(&c), Activity::Releasing);
    catalog.poll(false, || panic!("busy lane must not issue another query"));
    assert!(!catalog.can_choose("fixture-2", Instant::now()));
    resume.send(()).unwrap();
    read(&mut catalog, &c);
    assert!(catalog.system(Instant::now()).contains("Synthetic input 2"));
    assert_eq!(backend.counts(), (0, 0, 0, 0));
}

#[test]
fn reports_open_recovery_and_release_only_from_controller_receipts() {
    let (root, mut c, backend, asr) = rig();
    let mut catalog = Catalog::default();
    read(&mut catalog, &c);
    assert!(catalog.system(Instant::now()).contains("Synthetic input 1"));
    c.microphone_uid = Some("fixture-1".into());
    let resume = backend.block_next_open();
    assert!(
        c.start_pinned(SessionSource::ChatGpt, String::new(), false)
            .is_some()
    );
    until(|| {
        c.poll();
        backend.counts().0 == 1
    });
    assert_eq!(activity(&c), Activity::Opening);
    assert!(c.microphone_route().is_none());
    resume.send(true).unwrap();
    until(|| {
        c.poll();
        activity(&c) == Activity::Recording
    });
    assert!(c.microphone_route().unwrap().contains("Synthetic input 1"));

    let resume = backend.block_next_open();
    backend.set_default(2);
    backend.disconnect(1);
    until(|| {
        c.poll();
        backend.counts().0 == 2 && activity(&c) == Activity::Recovering
    });
    assert!(c.microphone_route().is_none());
    assert!(Activity::Recovering.actual(None).contains("等待替代设备"));
    resume.send(true).unwrap();
    until(|| {
        c.poll();
        activity(&c) == Activity::Recording
    });
    let route = c.microphone_route().unwrap();
    assert!(route.contains("Synthetic input 2") && route.contains("已恢复录音"));
    assert_eq!(c.microphone_uid.as_deref(), Some("fixture-1"));
    assert!(catalog.system(Instant::now()).contains("Synthetic input 1"));

    let (resume, entered) = backend.block_next_release();
    c.stop();
    assert_eq!(activity(&c), Activity::Stopping);
    entered.recv_timeout(Duration::from_secs(3)).unwrap();
    c.cancel();
    assert_eq!(activity(&c), Activity::Releasing);
    assert!(c.microphone_route().is_none());
    resume.send(true).unwrap();
    until(|| {
        c.poll();
        activity(&c) == Activity::Idle
    });
    asr.assert_no_job();
    let entries: Vec<_> = std::fs::read_dir(root.path().join(NAMESPACE))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries, ["owner.json"]);
}

#[test]
fn level_test_retains_revalidation_when_stopped_before_reading() {
    for explicit_stop in [false, true] {
        let (_root, mut c, backend, asr) = rig();
        c.microphone_uid = None;
        let (resume_first, entered_first) = backend.block_next_samples();
        c.start_microphone_test();
        let operation = c.last_microphone_test_id().unwrap().to_owned();
        entered_first.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(!c.microphone_test_revalidated(Some(&operation)));

        // Reaching the second pulse proves the worker resumed the same tap and
        // completed a status pass while the controller was not polling.
        let (resume_second, entered_second) = backend.block_next_samples();
        backend.notify_engine_configuration();
        resume_first.send(()).unwrap();
        entered_second.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(!c.microphone_test_measuring());

        if explicit_stop {
            c.stop_microphone_test();
            assert_eq!(c.microphone_test_status(), "电平测试已停止。");
            resume_second.send(()).unwrap();
            until(|| !c.audio_input_busy());
        } else {
            backend.set_authorized(false);
            resume_second.send(()).unwrap();
            // The worker has queued its terminal result when it releases the
            // lane. Only then let the controller receive a status update.
            until(|| !c.audio_input_busy());
            c.poll();
            assert!(c.microphone_test_status().contains("权限已撤回"));
        }
        assert!(!c.microphone_test_running());
        assert!(
            c.microphone_test_revalidated(Some(&operation)),
            "explicit_stop={explicit_stop}"
        );
        assert_eq!(backend.counts(), (1, 1, 1, 1));
        asr.assert_no_job();
    }
}

#[test]
fn level_test_ignores_cached_permission_and_opens_the_current_system_route() {
    let (root, mut c, backend, asr) = rig();
    let mut catalog = Catalog::default();
    read(&mut catalog, &c);
    assert!(catalog.permission(Instant::now()).contains("已允许"));
    assert!(catalog.system(Instant::now()).contains("Synthetic input 1"));

    backend.set_authorized(false);
    c.start_microphone_test();
    until(|| {
        c.poll();
        !c.microphone_test_running() && !c.audio_input_busy()
    });
    assert!(c.microphone_test_status().contains("权限"));
    let denied = test_result(&c, c.last_microphone_test_id(), None, Instant::now());
    assert!(denied.contains("测试麦克风：尚未确认") && denied.contains("修复麦克风权限"));
    assert_eq!(backend.counts(), (0, 0, 0, 0));

    backend.set_authorized(true);
    backend.set_default(2);
    c.start_microphone_test();
    until(|| {
        c.poll();
        activity(&c) == Activity::Testing
    });
    assert!(c.microphone_test_status().contains("Synthetic input 2"));
    assert!(c.microphone_route().is_none());
    let stale_at = Instant::now() + Duration::from_secs(1);
    let operation = c.last_microphone_test_id().unwrap().to_owned();
    let running = test_result(&c, Some(&operation), None, Instant::now());
    assert!(running.contains("测试麦克风：Synthetic input 2") && running.contains("峰值："));
    assert!(test_result(&c, Some(&operation), None, stale_at).contains("读数已过期"));
    c.stop_microphone_test();
    until(|| !c.audio_input_busy());
    let stopped = test_result(&c, Some(&operation), None, Instant::now());
    assert!(stopped.contains("Synthetic input 2") && stopped.contains("最后一次读数"));
    assert!(stopped.contains("电平测试已停止") && stopped.contains("重新测试"));
    assert!(
        !test_result(&c, Some("older-operation"), None, Instant::now()).contains("Synthetic input")
    );
    asr.assert_no_job();
    assert!(!root.path().join(NAMESPACE).exists());
}

#[test]
fn keeps_the_tested_route_separate_from_zero_silent_and_stale_samples() {
    let (_root, mut c, backend, asr) = rig();
    for (frames, value, expected) in [
        (0, 0.0, "未收到有效采样"),
        (32, 0.0, "最后一次读数 · 峰值：静音（已收到采样）"),
        (32, 0.5, "最后一次读数 · 峰值：-6 dBFS"),
    ] {
        backend.set_samples(frames, value);
        c.start_microphone_test();
        until(|| {
            c.poll();
            c.microphone_test_measuring()
        });
        let operation = c.last_microphone_test_id().unwrap().to_owned();
        let live = test_result(&c, Some(&operation), None, Instant::now());
        assert!(live.contains("测试麦克风：Synthetic input 1"), "{live}");
        if frames == 0 {
            assert!(
                live.contains("等待有效采样") && !live.contains("最后一次读数"),
                "{live}"
            );
        }
        c.stop_microphone_test();
        let stopped = test_result(
            &c,
            Some(&operation),
            None,
            Instant::now() + Duration::from_secs(2),
        );
        assert!(
            stopped.contains("测试麦克风：Synthetic input 1"),
            "{stopped}"
        );
        assert!(stopped.contains(expected), "{stopped}");
        assert!(
            stopped.contains("最后一次读数") == (frames > 0),
            "{stopped}"
        );
        assert!(
            stopped.contains("电平测试已停止") && stopped.contains("重新测试"),
            "{stopped}"
        );
        until(|| !c.audio_input_busy());
    }

    backend.set_samples(0, 0.0);
    c.start_microphone_test();
    until(|| {
        c.poll();
        c.microphone_test_measuring()
    });
    let operation = c.last_microphone_test_id().unwrap().to_owned();
    backend.deliver_pcm(48_000.0, 32, 0.5);
    until(|| {
        c.poll();
        c.microphone_test_status().contains("-6 dBFS")
    });
    until(|| {
        c.poll();
        c.microphone_test_status().contains("等待有效采样")
            && test_result(&c, Some(&operation), None, Instant::now()).contains("读数已过期")
    });
    // The worker kept reporting the route after PCM ceased. The display must
    // age the sample, not the latest worker status update.
    assert!(c.microphone_test_status().contains("等待有效采样"));
    c.stop_microphone_test();
    let stopped = test_result(&c, Some(&operation), None, Instant::now());
    assert!(
        stopped.contains("Synthetic input 1") && stopped.contains("读数已过期 · 峰值：-6 dBFS"),
        "{stopped}"
    );
    assert!(!stopped.contains("未收到有效采样"));
    until(|| !c.audio_input_busy());
    asr.assert_no_job();
}

#[test]
fn watchdog_reports_the_blocked_stage_before_the_worker_releases_input() {
    let mut misreported = Vec::new();
    for (stage, expected, next, counts, released) in [
        ("opening", "打开麦克风超时", "刷新设备", (0, 0, 0, 0), 0),
        (
            "admitting",
            "接入麦克风采样超时",
            "其他应用",
            (1, 1, 0, 0),
            1,
        ),
        (
            "checking_input",
            "检查输入超时",
            "系统输入电平",
            (1, 1, 1, 0),
            1,
        ),
    ] {
        let (_root, mut c, backend, asr) = rig();
        let baseline = backend.references();
        c.microphone_uid = (stage != "opening").then(|| "fixture-1".into());
        let (resume, entered) = match stage {
            "opening" => backend.block_next_default_query(),
            "admitting" => backend.block_next_explicit_attach(),
            _ => backend.block_next_samples(),
        };
        c.start_microphone_test();
        let operation = c.last_microphone_test_id().unwrap().to_owned();
        entered.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(backend.counts(), counts);
        assert!(!c.microphone_test_measuring());

        let deadline = Instant::now() + Duration::from_secs(7);
        while c.microphone_test_running() && Instant::now() < deadline {
            c.poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!c.microphone_test_running());
        if stage == "opening" {
            // Opening timeout yields the slot at once so a new operation can
            // start while the old native call is still blocked.
            assert!(!c.audio_input_busy());
            assert_eq!(activity(&c), Activity::Idle);
        } else {
            assert!(c.audio_input_busy());
            assert_eq!(activity(&c), Activity::Releasing);
        }
        assert_eq!(
            c.microphone_test_detail(Some(&operation)),
            Some("等待麦克风测试超时。")
        );
        let fault = serde_json::to_value(c.microphone_test_fault(Some(&operation))).unwrap();
        let report = test_result(&c, Some(&operation), None, Instant::now());

        resume.send(()).unwrap();
        until(|| !c.audio_input_busy() && backend.references() <= baseline);
        c.poll();
        assert_eq!(backend.counts(), (counts.0, counts.1, counts.2, released));
        assert_eq!(activity(&c), Activity::Idle);
        assert_eq!(
            report,
            test_result(&c, Some(&operation), None, Instant::now())
        );
        assert_eq!(
            fault,
            serde_json::to_value(c.microphone_test_fault(Some(&operation))).unwrap()
        );
        assert!(!c.microphone_test_revalidated(Some(&operation)));
        asr.assert_no_job();
        if fault != serde_json::json!({"stage":stage,"reason":"timeout"})
            || !report.contains(expected)
            || !report.contains(next)
        {
            misreported.push((stage, fault, report));
        }
    }
    assert!(
        misreported.is_empty(),
        "wrong watchdog stage(s): {misreported:?}"
    );
}

#[test]
fn stopping_preserves_pcm_before_the_next_status_and_excludes_late_frames() {
    let (_root, mut c, backend, asr) = rig();
    backend.set_samples(0, 0.0);
    c.start_microphone_test();
    let operation = c.last_microphone_test_id().unwrap().to_owned();
    until(|| {
        c.poll();
        c.microphone_test_measuring() && c.microphone_test_status().contains("等待有效采样")
    });
    let (resume, entered) = backend.block_next_samples();
    entered.recv_timeout(Duration::from_secs(3)).unwrap();
    backend.deliver_pcm(48_000.0, 32, 0.5);
    c.poll();
    assert!(c.microphone_test_status().contains("等待有效采样"));
    c.stop_microphone_test();
    assert!(!c.microphone_test_running());
    assert!(c.audio_input_busy());
    let report = test_result(&c, Some(&operation), None, Instant::now());
    backend.deliver_pcm(48_000.0, 32, 1.0);
    resume.send(()).unwrap();
    until(|| !c.audio_input_busy());
    c.poll();
    assert_eq!(backend.counts(), (1, 1, 1, 1));
    assert_eq!(
        report,
        test_result(
            &c,
            Some(&operation),
            None,
            Instant::now() + Duration::from_secs(2)
        )
    );
    assert!(report.contains("测试麦克风：Synthetic input 1"), "{report}");
    assert!(report.contains("电平测试已停止"), "{report}");
    assert!(report.contains("最后一次读数 · 峰值：-6 dBFS"), "{report}");

    c.start_microphone_test();
    let next = c.last_microphone_test_id().unwrap().to_owned();
    assert_ne!(next, operation);
    until(|| {
        c.poll();
        c.microphone_test_measuring()
    });
    c.stop_microphone_test();
    let report = test_result(&c, Some(&next), None, Instant::now());
    assert!(report.contains("未收到有效采样"), "{report}");
    assert!(!report.contains("最后一次读数"), "{report}");
    assert!(
        c.microphone_test_reading(Some(&operation), Instant::now())
            .is_none()
    );
    until(|| !c.audio_input_busy());
    assert_eq!(backend.counts(), (2, 2, 2, 2));
    asr.assert_no_job();
}

#[test]
fn rejected_restart_preserves_the_stopped_tests_observed_detail() {
    let (_root, mut c, backend, asr) = rig();
    c.microphone_uid = Some("fixture-1".into());
    let (resume, entered) = backend.block_next_samples();
    c.start_microphone_test();
    entered.recv_timeout(Duration::from_secs(3)).unwrap();
    let operation = c.last_microphone_test_id().unwrap().to_owned();
    let trace = c.microphone_test_trace_id(Some(&operation)).unwrap();
    c.stop_microphone_test();
    let busy = c.audio_input_busy();
    c.start_microphone_test();
    resume.send(()).unwrap();
    until(|| !c.audio_input_busy());

    assert!(busy);
    assert_eq!(c.last_microphone_test_id(), Some(operation.as_str()));
    assert_eq!(c.microphone_test_trace_id(Some(&operation)), Some(trace));
    assert_eq!(
        c.microphone_test_detail(Some(&operation)),
        Some("电平测试已停止。")
    );
    assert_eq!(c.microphone_test_detail(None), None);
    assert_eq!(c.microphone_test_status(), crate::audio::worker::AUDIO_BUSY);

    c.start_microphone_test();
    assert_ne!(c.last_microphone_test_id(), Some(operation.as_str()));
    assert_eq!(c.microphone_test_detail(Some(&operation)), None);
    assert_ne!(c.microphone_test_status(), crate::audio::worker::AUDIO_BUSY);
    c.stop_microphone_test();
    until(|| !c.audio_input_busy());
    asr.assert_no_job();
}

#[test]
fn stop_after_attachment_preserves_the_first_sample_and_its_route() {
    let (_root, mut c, backend, asr) = rig();
    backend.set_samples(0, 0.0);
    let mut previous = None;
    for (frames, value, age, expected) in [
        (32, 0.5, 0, "最后一次读数 · 峰值：-6 dBFS"),
        (0, 0.5, 0, "采样：未收到有效采样"),
        (32, 0.0, 0, "最后一次读数 · 峰值：静音（已收到采样）"),
        (32, 0.5, 550, "采样：读数已过期 · 峰值：-6 dBFS"),
    ] {
        let (resume, entered) = backend.block_first_frame_write();
        let (opened, started, attached, released) = backend.counts();
        c.start_microphone_test();
        let operation = c.last_microphone_test_id().unwrap().to_owned();
        entered.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(
            backend.counts(),
            (opened + 1, started + 1, attached + 1, released)
        );
        assert!(c.microphone_test_running() && c.audio_input_busy());
        assert!(!c.microphone_test_measuring());
        assert!(
            c.microphone_test_reading(Some(&operation), Instant::now())
                .is_none()
        );
        if let Some(old) = previous.as_deref() {
            assert_ne!(old, operation);
            assert!(
                c.microphone_test_reading(Some(old), Instant::now())
                    .is_none()
            );
        }

        backend.deliver_pcm(48_000.0, frames, value);
        std::thread::sleep(Duration::from_millis(age));
        c.stop_microphone_test();
        let stopped = test_result(&c, Some(&operation), None, Instant::now());
        assert!(!c.microphone_test_running() && c.audio_input_busy());
        backend.deliver_pcm(48_000.0, 32, 1.0);
        resume.send(()).unwrap();
        until(|| !c.audio_input_busy());
        c.poll();
        assert_eq!(
            backend.counts(),
            (opened + 1, started + 1, attached + 1, released + 1)
        );
        assert_eq!(
            stopped,
            test_result(
                &c,
                Some(&operation),
                None,
                Instant::now() + Duration::from_secs(2)
            )
        );
        assert!(stopped.contains(expected), "{stopped}");
        assert!(
            stopped.contains("测试麦克风：Synthetic input 1"),
            "{stopped}"
        );
        assert!(stopped.contains("电平测试已停止"), "{stopped}");
        assert!(c.microphone_test_fault(Some(&operation)).is_none());
        previous = Some(operation);
    }
    asr.assert_no_job();
}

#[test]
fn unadmitted_input_never_supplies_a_route_or_sample() {
    for cancel in [false, true] {
        let (_root, mut c, backend, asr) = rig();
        let open = backend.block_next_open();
        c.start_microphone_test();
        let operation = c.last_microphone_test_id().unwrap().to_owned();
        until(|| backend.counts().0 == 1);
        let (resume, entered) = backend.block_next_final_default_id();
        open.send(true).unwrap();
        entered.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(backend.counts(), (1, 1, 0, 0));
        backend.deliver_pcm(48_000.0, 32, 0.5);
        if cancel {
            c.stop_microphone_test();
            assert!(c.audio_input_busy());
            backend.deliver_pcm(48_000.0, 32, 1.0);
        } else {
            backend.set_default(2);
            assert!(backend.notify_default_changed());
        }
        resume.send(()).unwrap();
        until(|| {
            c.poll();
            !c.audio_input_busy() && !c.microphone_test_running()
        });
        assert_eq!(backend.counts(), (1, 1, 0, 1));
        assert!(
            c.microphone_test_reading(Some(&operation), Instant::now())
                .is_none()
        );
        let stopped = test_result(&c, Some(&operation), None, Instant::now());
        assert!(stopped.contains("测试麦克风：尚未确认"), "{stopped}");
        assert!(stopped.contains("采样：未收到有效采样"), "{stopped}");
        let fault = serde_json::to_value(c.microphone_test_fault(Some(&operation))).unwrap();
        if cancel {
            assert!(fault.is_null());
            assert!(stopped.contains("电平测试已停止"), "{stopped}");
        } else {
            assert_eq!(
                fault,
                serde_json::json!({"stage":"admitting","reason":"input_unavailable"})
            );
        }
        asr.assert_no_job();
    }
}

#[test]
fn structured_parts_join_to_the_same_status_text() {
    let (_root, c, _backend, _asr) = rig();
    let mut catalog = Catalog::default();
    read(&mut catalog, &c);
    let now = Instant::now();
    let (label, value) = catalog.system_parts(now);
    assert_eq!(format!("{label}：{value}"), catalog.system(now));
    let (label, value) = catalog.permission_parts(now);
    assert_eq!(format!("{label}：{value}"), catalog.permission(now));
    for activity in [
        Activity::Idle,
        Activity::Reading,
        Activity::Permission,
        Activity::Opening,
        Activity::Recording,
        Activity::Recovering,
        Activity::Stopping,
        Activity::TestOpening,
        Activity::Testing,
        Activity::Releasing,
        Activity::OtherWork,
    ] {
        let (label, value) = activity.parts();
        assert_eq!(format!("{label}：{value}"), activity.label());
        for route in [None, Some("Synthetic input 1 · 042896DC")] {
            let (label, value) = activity.actual_parts(route);
            assert_eq!(format!("{label}：{value}"), activity.actual(route));
        }
    }
}

#[test]
fn level_test_records_trace_id_and_fixed_stages_without_device_text() {
    use voiceport_control::trace::operations::{Event, Journal, Operation, Outcome, Reason, Stage};
    let (_root, mut c, backend, asr) = rig();
    let scope = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let socket = scope.path().join("control.sock");
    let journal = Journal::for_socket_in(&socket, &scope.path().join("diagnostics"));
    c.bind_operation_journal(journal.clone());
    c.microphone_uid = Some("fixture-1".into());
    let (resume, entered) = backend.block_next_samples();
    let started = c.start_microphone_test().unwrap();
    let operation = c.last_microphone_test_id().unwrap().to_owned();
    let id = c.microphone_test_trace_id(Some(&operation)).unwrap();
    assert_eq!(started, id);
    assert!(c.start_microphone_test().is_none());
    entered.recv_timeout(Duration::from_secs(3)).unwrap();
    c.stop_microphone_test();
    assert!(c.audio_input_busy());
    let rejected = c.start_microphone_test().unwrap();
    resume.send(()).unwrap();
    until(|| !c.audio_input_busy());
    assert_ne!(rejected, id);
    assert_eq!(c.microphone_test_trace_id(Some(&operation)), Some(id));
    let failure = journal.query(rejected).unwrap();
    assert!(matches!(
        failure.events.last().unwrap().event,
        Event::Finished {
            outcome: Outcome::Failed,
            reason: Some(Reason::StartFailed),
            ..
        }
    ));
    c.start_microphone_test();
    let operation = c.last_microphone_test_id().unwrap().to_owned();
    let id = c.microphone_test_trace_id(Some(&operation)).unwrap();
    assert_eq!(c.microphone_test_trace_id(Some("other")), None);
    until(|| {
        c.poll();
        c.microphone_test_measuring()
    });
    c.stop_microphone_test();
    until(|| !c.audio_input_busy());
    let report = journal.query(id).unwrap();
    assert!(report.start_retained);
    assert_eq!(report.events[0].operation, Operation::MicrophoneTest);
    assert!(matches!(report.events[0].event, Event::Started { .. }));
    for stage in [Stage::Opening, Stage::Admitting, Stage::CheckingInput] {
        assert!(
            report.events.iter().any(
                |row| matches!(row.event, Event::Stage { stage: found, .. } if found == stage)
            ),
            "missing {stage:?}"
        );
    }
    assert!(matches!(
        report.events.last().unwrap().event,
        Event::Finished {
            outcome: Outcome::Cancelled,
            reason: Some(Reason::Cancelled),
            ..
        }
    ));

    backend.set_authorized(false);
    c.start_microphone_test();
    let operation = c.last_microphone_test_id().unwrap().to_owned();
    let failed = c.microphone_test_trace_id(Some(&operation)).unwrap();
    assert_ne!(failed, id);
    until(|| {
        c.poll();
        !c.microphone_test_running() && !c.audio_input_busy()
    });
    let report = journal.query(failed).unwrap();
    assert!(matches!(
        report.events.last().unwrap().event,
        Event::Finished {
            outcome: Outcome::Failed,
            stage: Some(Stage::Opening),
            reason: Some(Reason::PermissionDenied),
            ..
        }
    ));
    let saved = std::fs::read_to_string(journal.current_path()).unwrap();
    assert!(!saved.contains("fixture-1") && !saved.contains("Synthetic"));
    asr.assert_no_job();
}

#[test]
fn level_test_write_failure_tracks_only_the_observed_operation() {
    use voiceport_control::trace::operations::Journal;

    let (_root, mut c, _, asr) = rig();
    let scope = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let root = scope.path();
    let journal = Journal::for_socket_in(&root.join("control.sock"), &root.join("diagnostics"));
    c.bind_operation_journal(journal.clone());
    assert_eq!(c.microphone_test_trace_write_failed(None), None);
    c.start_microphone_test();
    let first = c.last_microphone_test_id().unwrap().to_owned();
    until(|| {
        c.poll();
        c.microphone_test_measuring()
    });
    assert_eq!(
        c.microphone_test_trace_write_failed(Some(&first)),
        Some(false)
    );
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(journal.lock_path())
        .unwrap();
    lock.try_lock().unwrap();
    c.stop_microphone_test();
    until(|| !c.audio_input_busy());
    drop(lock);
    assert_eq!(
        c.microphone_test_trace_write_failed(Some(&first)),
        Some(true)
    );
    c.start_microphone_test();
    let second = c.last_microphone_test_id().unwrap().to_owned();
    assert_ne!(first, second);
    assert_eq!(c.microphone_test_trace_write_failed(Some(&first)), None);
    assert_eq!(
        c.microphone_test_trace_write_failed(Some(&second)),
        Some(false)
    );
    c.stop_microphone_test();
    until(|| !c.audio_input_busy());
    asr.assert_no_job();
}
