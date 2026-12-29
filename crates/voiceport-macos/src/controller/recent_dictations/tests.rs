use super::*;

#[cfg(debug_assertions)]
#[test]
fn whole_phrase_result_and_persisted_history_report_the_actual_text_destination() {
    use crate::controller::TEXT_PROCESSING_LABEL;
    use fixture::{SyntheticDictations, open_private_history};
    use std::os::unix::fs::PermissionsExt;
    let profile = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let sources = profile.path().join("sources.json");
    let mut rig = SyntheticDictations::new();
    open_private_history(&mut rig.controller, &sources);
    rig.set_focus_safe(true);
    rig.controller.workflows.dictionary_enabled = true;
    rig.controller.workflows.rules =
        crate::dictation_dictionary::parse_rules("[整句]\n评审清单 → 检查边界").unwrap();
    let mut expected = Vec::new();
    for (raw, expanded) in [("评审清单", true), ("请发评审清单", false)] {
        let (generation, _) = rig.begin(true, false);
        let c = &mut rig.controller;
        c.recorded_text_processing = Some(crate::text_processing::synthetic_policy().1);
        let source = c.gui_result_context.source.as_mut().unwrap();
        *source = format!("本机识别{TEXT_PROCESSING_LABEL}");
        rig.finish_with_cloud_text(generation, raw, "评审清单");
        let c = &rig.controller;
        let label = c.gui_result_context.source.as_ref().unwrap();
        assert!(label.starts_with("本机识别"));
        assert_eq!(label.contains("整句在本机展开"), expanded);
        assert_eq!(label.contains("OpenAI"), !expanded);
        assert_eq!(
            c.transcript,
            if expanded {
                "检查边界"
            } else {
                "评审清单"
            }
        );
        expected.push(label.clone());
    }
    assert!(rig.controller.finish_recent_dictation_saves());
    drop(rig);
    let mut reopened = Controller::new();
    open_private_history(&mut reopened, &sources);
    let rows = reopened.list_recent_dictations(10);
    assert_eq!(rows.len(), 2);
    for (row, label) in rows.iter().zip(expected.iter().rev()) {
        assert_eq!(row.source.as_ref(), Some(label));
    }
}

#[cfg(debug_assertions)]
#[test]
fn without_history_skips_memory_storage_and_overview_but_keeps_manual_recovery() {
    use fixture::{SyntheticDictations, open_private_history};
    use std::os::unix::fs::PermissionsExt;
    use voiceport_control::trace::Journal;

    let profile = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let sources = profile.path().join("sources.json");
    let mut rig = SyntheticDictations::new();
    open_private_history(&mut rig.controller, &sources);
    rig.set_focus_safe(true);
    let trace = Journal::for_socket_in(
        &profile.path().join("control.sock"),
        &profile.path().join("diagnostics"),
    );
    rig.controller.gui_traces.bind(trace.clone());
    let (first, _) = rig.begin(true, false);
    rig.finish(first, "保留");
    let before = rig.controller.history_revision();
    rig.controller.workflows.output_rules.trim_edges = true;
    let (generation, _) = rig.begin_without_history(false);
    assert!(rig.controller.recent_dictations.candidate.is_none());
    assert!(rig.controller.recent_dictations.latest_candidate.is_none());
    rig.finish_with_timing(generation, " PRIVATE_TEXT ", Some(Duration::from_secs(1)));
    assert_eq!(rig.controller.history_revision(), before);
    let c = &mut rig.controller;
    c.gui_receipt.as_mut().unwrap().delivery.submitted(true);
    c.observe_recent_dictation();
    assert_eq!(
        c.gui_dictation_receipt().unwrap().delivery.state,
        DeliveryState::AwaitingConfirmation
    );
    assert_eq!(c.history_revision(), before);
    let delivery = &mut c.gui_receipt.as_mut().unwrap().delivery;
    delivery.confirmed();
    delivery.finish();
    c.observe_recent_dictation();
    assert_eq!(
        c.gui_dictation_receipt().unwrap().delivery.state,
        DeliveryState::Confirmed
    );
    assert_eq!(c.history_revision(), before);
    assert!(!c.dictation_saved(generation));
    assert_eq!(c.transcript, "PRIVATE_TEXT");
    assert_eq!(c.raw_transcript.as_deref(), Some(" PRIVATE_TEXT "));
    assert!(c.has_unretrieved_dictation_text());
    assert!(c.has_unretrieved_raw_transcript());
    assert!(!c.has_latest_result());
    assert_eq!(
        c.copy_latest_with(|_| panic!("unexpected copy"))
            .error
            .unwrap()
            .code,
        "not_found"
    );
    assert_eq!(
        c.repaste_latest_with(|_| panic!("unexpected paste"))
            .error
            .unwrap()
            .code,
        "not_found"
    );
    c.record_raw_copy(generation, " PRIVATE_TEXT ");
    c.record_final_copy(generation, "PRIVATE_TEXT");
    assert!(!c.has_unretrieved_raw_transcript());
    assert!(!c.has_unretrieved_dictation_text());
    assert!(c.finish_recent_dictation_saves());
    assert!(
        !std::fs::read_to_string(trace.current_path())
            .unwrap()
            .contains("PRIVATE_TEXT")
    );
    let diagnostics = serde_json::to_string(&c.gui_dictation_diagnostics()).unwrap();
    assert!(!diagnostics.contains("PRIVATE_TEXT"));

    let mut reopened = Controller::new();
    open_private_history(&mut reopened, &sources);
    let entries = reopened.list_recent_dictations(10);
    assert_eq!(entries.len(), 1);
    assert_eq!(
        reopened.read_recent_dictation(&entries[0].id).as_deref(),
        Some("保留")
    );
    let task = overview::OverviewTask::start(&reopened).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let summary = loop {
        if let Some(result) = task.poll(&reopened) {
            break result.unwrap();
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(
        (
            summary.entries,
            summary.characters,
            summary.recording_samples
        ),
        (1, 2, 0)
    );
    let (next, _) = rig.begin(true, false);
    rig.finish(next, "下一轮");
    assert!(rig.controller.dictation_saved(next));
    assert!(
        rig.controller
            .copy_latest_with(|text| text == "下一轮")
            .error
            .is_none()
    );
}

#[cfg(debug_assertions)]
#[test]
fn without_history_follows_retry_and_fragment_but_resets_after_cancel() {
    let mut rig = fixture::SyntheticDictations::new();
    let (original, _) = rig.begin_without_history(false);
    rig.fail_recording(original);
    let (jobs, queued) = std::sync::mpsc::sync_channel(1);
    rig.controller.worker.as_mut().unwrap().jobs = jobs;
    rig.controller.retry();
    let retry = queued.try_recv().unwrap();
    let generation = retry.generation;
    drop(retry);
    rig.finish(generation, "重试结果");
    let c = &mut rig.controller;
    let receipt = c.gui_dictation_receipt().unwrap();
    assert_ne!(receipt.generation, original);
    assert_eq!(receipt.session, original);
    assert!(c.gui_result_context().without_history);
    assert!(!c.has_recent_dictations());
    assert!(!c.has_latest_result());
    let (interrupted, _) = rig.begin_capture(
        Some(super::super::GuiStartOrigin::FrontmostWithoutHistory),
        false,
        None,
    );
    let folder = tempfile::tempdir().unwrap();
    let storage = crate::storage::Storage::at(
        folder
            .path()
            .canonicalize()
            .unwrap()
            .join(crate::storage::NAMESPACE),
    );
    let fragment = std::sync::Arc::new(storage.create_recording().unwrap());
    rig.install_audio_input(crate::audio::devices::fixture::Backend::new(storage));
    let c = &mut rig.controller;
    assert_eq!(c.state.phase, super::super::Phase::Recording);
    c.settle_capture_failure("synthetic interruption".into(), Some(fragment));
    let (generation, token, _, _) = c.fragment_offer().unwrap();
    assert_eq!(generation, interrupted);
    let token = token.to_owned();
    assert!(c.transcribe_fragment(&token));
    let job = queued.try_recv().unwrap();
    assert!(job.incomplete);
    let generation = job.generation;
    drop(job);
    rig.finish(generation, "片段");
    let c = &mut rig.controller;
    assert!(
        matches!(c.visible_transcript, Some(VisibleTranscript::Incomplete(g)) if g == generation)
    );
    assert!(!c.has_latest_result());
    c.reject_start("synthetic rejection");
    assert!(!c.has_latest_result());
    assert_eq!(
        c.copy_latest_with(|_| panic!("unexpected fragment copy"))
            .error
            .unwrap()
            .code,
        "not_found"
    );
    let (cancelled, _) = rig.begin_without_history(false);
    rig.controller.cancel();
    rig.finish(cancelled, "已取消");
    let (next, _) = rig.begin(true, false);
    rig.finish(next, "恢复历史");
    assert_eq!(rig.controller.list_recent_dictations(10).len(), 1);
    assert!(!rig.controller.gui_result_context().without_history);
}

fn metadata(id: &str) -> RecentDictationMetadata {
    RecentDictationMetadata {
        attempt: Default::default(),
        id: id.to_owned(),
        created_at_unix_ms: 1000,
        text_available: true,
        delivery: Default::default(),
        method: None,
        failure_stage: None,
        application_bundle_id: None,
        source: None,
    }
}

fn stored_entry(clear_id: ClearId, id: &str, body: &str) -> Entry {
    Entry {
        generation: None,
        awaiting_delivery: false,
        clear_id: Some(clear_id),
        pending_save: Some(SaveEntry::Insert),
        metadata: metadata(id),
        completion_order: None,
        recording_ms: None,
        recognition_ms: None,
        text: Some(body.to_owned()),
        possible_duplicate: false,
        prior_write: None,
        repasted: false,
    }
}

#[test]
fn saved_write_risk_survives_restart_and_tracks_peer_reservations() {
    let profile = tempfile::tempdir().unwrap();
    let sources = profile.path().join("sources.json");
    let peer = Store::for_sources(&sources).unwrap();
    let epoch = peer.begin_dictation().unwrap();
    let make = || {
        stored_entry(
            epoch.clone(),
            &uuid::Uuid::new_v4().to_string(),
            "终稿\n第二行",
        )
    };
    let mut retry = make();
    retry.possible_duplicate = true;
    retry.prior_write = Some(WriteRisk::Partial);
    let mut old = make();
    old.possible_duplicate = true;
    let mut uncertain = make();
    uncertain.metadata.delivery.state = DeliveryState::Uncertain;
    let mut partial = make();
    partial.metadata.delivery = DeliveryReceipt {
        state: DeliveryState::PartiallySent,
        submitted_operations: 1,
        confirmed_operations: 1,
        stopped: true,
    };
    let clean = make();
    peer.flush(
        [&retry, &old, &uncertain, &partial, &clean].into_iter(),
        &[],
    )
    .unwrap();
    let mut c = Controller::new();
    c.recent_dictations = RecentDictations::open(Store::for_sources(&sources).unwrap());
    for (row, risk) in [
        (&retry, WriteRisk::Partial),
        (&old, WriteRisk::PossibleDuplicate),
        (&uncertain, WriteRisk::Uncertain),
        (&partial, WriteRisk::Partial),
    ] {
        let id = &row.metadata.id;
        assert_eq!(
            c.recent_dictation_for_copy(id),
            Some((None, "终稿\n第二行".into(), Some(risk)))
        );
        assert!(!peer.repaste(id, true).unwrap());
    }
    assert_eq!(
        c.recent_dictation_metadata(&retry.metadata.id)
            .unwrap()
            .delivery_filter(),
        HistoryDelivery::NotSent
    );
    let id = &clean.metadata.id;
    assert_eq!(c.history_write_risk(id), None);
    assert!(peer.repaste(id, true).unwrap());
    assert_eq!(c.history_write_risk(id), Some(WriteRisk::PossibleDuplicate));
    assert!(!c.reserve_repaste(id).unwrap());
    assert!(peer.repaste(id, false).unwrap());
    assert_eq!(c.history_write_risk(id), None);
}

fn saved_visible_result() -> (tempfile::TempDir, Store, String, Controller) {
    let profile = tempfile::tempdir().unwrap();
    let sources = profile.path().join("sources.json");
    let peer = Store::for_sources(&sources).unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let row = stored_entry(peer.begin_dictation().unwrap(), &id, "可见终稿");
    peer.flush([&row].into_iter(), &[]).unwrap();
    let mut c = Controller::new();
    c.recent_dictations = RecentDictations::open(Store::for_sources(&sources).unwrap());
    c.recent_dictations.entries[0].generation = Some(7);
    c.recent_dictations.latest_visible = Some(7);
    c.visible_transcript = Some(VisibleTranscript::Final(7));
    c.transcript = "可见终稿".into();
    c.gui_receipt = Some(super::super::GuiDictationReceipt {
        session: 7,
        generation: 7,
        automatic: false,
        transcription: TranscriptionState::Completed,
        delivery: DeliveryReceipt::default(),
        method: None,
        failure_stage: None,
        block_reason: Some(BlockReason::PanelOnly),
    });
    (profile, peer, id, c)
}

#[test]
fn picker_keeps_normal_and_released_repaste_paths_available() {
    for released in [false, true] {
        let (_profile, peer, id, mut c) = saved_visible_result();
        if released {
            assert!(peer.repaste(&id, true).unwrap());
            let _index = c.picker_index().unwrap();
            let blocked = c.repaste_latest_with(|_| panic!("reserved result reached capture"));
            assert_eq!(blocked.error.unwrap().code, "possible_duplicate");
            assert!(peer.repaste(&id, false).unwrap());
        }
        let revision = c.history_revision();
        let index = c.picker_index().unwrap();
        assert_eq!(index.readable_history_rows(&c, None).unwrap().len(), 1);
        assert_eq!(c.history_revision(), revision);
        let copied = c.copy_latest_with(|text| text == "可见终稿");
        assert_eq!(copied.data["possible_duplicate"], false);
        let mut captured = false;
        let retry = c.repaste_latest_with(|_| {
            captured = true;
            Err("no target".into())
        });
        assert!(captured);
        assert_eq!(retry.error.unwrap().code, "paste_blocked");
    }
}

#[test]
fn picker_preserves_visible_result_protection_after_peer_clear_or_withdrawal() {
    for clear in [true, false] {
        let (_profile, peer, id, mut c) = saved_visible_result();
        assert!(peer.repaste(&id, true).unwrap());
        if clear {
            peer.clear().unwrap();
        } else {
            peer.flush(std::iter::empty(), std::slice::from_ref(&id))
                .unwrap();
        }
        let before = c.copy_latest_with(|text| text == "可见终稿");
        assert_eq!(before.data["possible_duplicate"], true);
        let revision = c.history_revision();
        let index = c.picker_index().unwrap();
        assert!(index.readable_history_rows(&c, None).unwrap().is_empty());
        let after = c.copy_latest_with(|text| text == "可见终稿");
        let mut captured = false;
        let result = c.repaste_latest_with(|_| {
            captured = true;
            Err("no target".into())
        });
        assert_eq!(
            after.data["possible_duplicate"], true,
            "captured={captured}"
        );
        assert!(!captured);
        assert_eq!(result.error.unwrap().code, "storage_error");
        assert_eq!(c.history_revision(), revision);
    }
}

#[test]
fn missing_database_blocks_repaste_before_capture_but_allows_retry_after_restore() {
    let (profile, peer, id, mut c) = saved_visible_result();
    let database = profile.path().join("recent-dictations-v2.sqlite3");
    let displaced = profile.path().join("displaced");
    let mut restored = Controller::new();
    restored.recent_dictations =
        RecentDictations::open(Store::for_sources(&profile.path().join("sources.json")).unwrap());
    std::fs::rename(&database, &displaced).unwrap();
    for controller in [&mut c, &mut restored] {
        let response = controller.repaste_latest_with(|_| panic!("storage failure reached input"));
        assert_eq!(response.error.unwrap().code, "storage_error");
        assert_eq!(response.data["delivery"]["state"], "notSent");
        assert_eq!(response.data["delivery"]["submittedOperations"], 0);
        assert_eq!(controller.repaste_receipt().as_ref(), Some(&response.data));
    }
    let copied = c.copy_latest_with(|text| text == "可见终稿");
    assert_eq!(copied.data["possible_duplicate"], true);
    assert_eq!(copied.data["write_risk"], "uncertain");
    std::fs::rename(&displaced, &database).unwrap();
    assert_eq!(c.history_write_risk(&id), None);
    let retry = c.repaste_latest_with(|_| Err("no target".into()));
    assert_eq!(retry.error.unwrap().code, "paste_blocked");
    assert!(peer.repaste(&id, true).unwrap());
    let duplicate = c.repaste_latest_with(|_| panic!("duplicate reached input"));
    assert_eq!(duplicate.error.unwrap().code, "possible_duplicate");
    peer.clear().unwrap();
    let cleared = c.repaste_latest_with(|_| panic!("removed entry reached input"));
    assert_eq!(cleared.error.unwrap().code, "storage_error");
}

#[test]
fn restored_repaste_retains_not_sent_receipt_when_directory_is_read_only() {
    use std::os::unix::fs::PermissionsExt;
    let (profile, _peer, _id, _) = saved_visible_result();
    let mut c = Controller::new();
    c.recent_dictations =
        RecentDictations::open(Store::for_sources(&profile.path().join("sources.json")).unwrap());
    assert!(c.repaste_receipt().is_none());
    let permissions = |mode| {
        std::fs::set_permissions(profile.path(), std::fs::Permissions::from_mode(mode)).unwrap()
    };
    permissions(0o500);
    let mut captured = false;
    let response = c.repaste_latest_with(|_| {
        captured = true;
        Ok(())
    });
    permissions(0o700);
    assert!(captured);
    assert_eq!(response.error.unwrap().code, "storage_error");
    assert!(response.data["generation"].is_null());
    assert_eq!(response.data["delivery"]["state"], "notSent");
    assert_eq!(response.data["delivery"]["submittedOperations"], 0);
    assert_eq!(c.repaste_receipt().as_ref(), Some(&response.data));
    let retry = c.repaste_latest_with(|_| Err("no target".into()));
    assert_eq!(retry.error.unwrap().code, "paste_blocked");
}

#[test]
fn peer_repaste_stays_protected_after_clearing_the_visible_generation() {
    let (_profile, peer, id, mut c) = saved_visible_result();
    // The peer wins after the initial check but before the atomic reservation.
    let refused = c.repaste_latest_with(|_| {
        assert!(peer.repaste(&id, true).unwrap());
        Ok(())
    });
    assert_eq!(refused.error.unwrap().code, "possible_duplicate");
    assert_eq!(c.clear_recent_dictations().unwrap(), 1);
    assert!(c.recent_dictation_metadata(&id).is_none());
    let copied = c.copy_latest_with(|text| text == "可见终稿");
    assert_eq!(copied.data["generation"], 7);
    assert_eq!(copied.data["possible_duplicate"], true);
    let refused = c.repaste_latest_with(|_| panic!("must not capture or write after clear"));
    assert_eq!(refused.error.unwrap().code, "possible_duplicate");
}

#[test]
fn released_reservation_overrides_the_restarted_index_for_copy_and_repaste() {
    let profile = tempfile::tempdir().unwrap();
    let sources = profile.path().join("sources.json");
    let peer = Store::for_sources(&sources).unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let row = stored_entry(peer.begin_dictation().unwrap(), &id, "未写入");
    peer.flush([&row].into_iter(), &[]).unwrap();
    assert!(peer.repaste(&id, true).unwrap());
    let mut c = Controller::new();
    c.recent_dictations = RecentDictations::open(Store::for_sources(&sources).unwrap());
    assert!(c.recent_dictations.entries[0].repasted);
    assert_eq!(
        c.copy_latest_with(|_| true).data["possible_duplicate"],
        true
    );
    let refused = c.repaste_latest_with(|_| panic!("restored duplicate reached input"));
    assert_eq!(refused.error.unwrap().code, "possible_duplicate");
    assert!(peer.repaste(&id, false).unwrap());
    assert_eq!(c.history_write_risk(&id), None);
    assert_eq!(
        c.copy_latest_with(|text| text == "未写入").data["possible_duplicate"],
        false
    );
    let refused = c.repaste_latest_with(|_| Err("no target".into()));
    assert_eq!(refused.error.unwrap().code, "paste_blocked");
}

#[test]
fn history_filters_before_paging_and_copies_the_entire_selected_body() {
    use search::HistorySearch;

    let mut controller = Controller::new();
    let body = format!("第一行🙂\n{}\n最后一行", "正文".repeat(4096));
    for index in 0..25 {
        let id = format!("history-{index}");
        let mut metadata = metadata(&id);
        metadata.application_bundle_id = Some(
            if index == 0 {
                "com.example.Other"
            } else {
                "com.example.Notes"
            }
            .into(),
        );
        if index == 1 {
            metadata.delivery.submitted(false);
        }
        if index == 2 {
            metadata.delivery.submitted(true);
        }
        let text = if index == 3 {
            "其他文字".to_owned()
        } else {
            format!("{body} {index}")
        };
        controller.recent_dictations.entries.push_back(Entry {
            generation: None,
            awaiting_delivery: false,
            clear_id: None,
            pending_save: None,
            metadata,
            completion_order: None,
            recording_ms: None,
            recognition_ms: None,
            text: Some(text),
            possible_duplicate: false,
            prior_write: None,
            repasted: false,
        });
    }
    let mut search = HistorySearch::new(&controller, " 最后一行 ");
    let matches = search.poll().unwrap().unwrap();
    let page = |offset, delivery| {
        controller.history_page(
            offset,
            20,
            Some(matches),
            Some(delivery),
            ApplicationFilter::Bundle("com.example.Notes"),
        )
    };
    let (total, first) = page(0, HistoryDelivery::NotSent);
    assert_eq!(total, 21);
    assert_eq!(first.len(), 20);
    assert_eq!(first[0].id, "history-4");
    let (total, second) = page(20, HistoryDelivery::NotSent);
    assert_eq!(total, 21);
    assert_eq!(second.len(), 1);
    let id = &second[0].id;
    assert_eq!(id, "history-24");
    let preview = controller.history_previews(&[id], 256);
    assert!(!preview[0].as_ref().unwrap().contains("最后一行"));
    let (_, copied, _) = controller.recent_dictation_for_copy(id).unwrap();
    assert_eq!(copied, format!("{body} 24"));
    assert_eq!(page(0, HistoryDelivery::Uncertain).1[0].id, "history-1");
    assert_eq!(page(0, HistoryDelivery::Pending).1[0].id, "history-2");
}

#[test]
fn history_previews_collapse_whitespace_and_trim_utf8_boundaries() {
    let profile = tempfile::tempdir().unwrap();
    let store = Store::for_sources(&profile.path().join("sources.json")).unwrap();
    let epoch = store.begin_dictation().unwrap();
    let stored_id = uuid::Uuid::new_v4().to_string();
    let spaced_id = uuid::Uuid::new_v4().to_string();
    let blank_id = uuid::Uuid::new_v4().to_string();
    let stored = stored_entry(epoch.clone(), &stored_id, "汉字🙂abc");
    let spaced = stored_entry(
        epoch.clone(),
        &spaced_id,
        &format!("{}正文🙂", " \n\t".repeat(120)),
    );
    let blank = stored_entry(epoch, &blank_id, &" \n\t".repeat(200));
    store
        .flush([&stored, &spaced, &blank].into_iter(), &[])
        .unwrap();

    let mut controller = Controller::new();
    controller.recent_dictations = RecentDictations::open(store);
    assert_eq!(
        controller.history_previews(&[&stored_id], 4),
        vec![Some("汉".to_owned())]
    );
    assert_eq!(
        controller.history_previews(&[&stored_id], 5),
        vec![Some("汉".to_owned())]
    );
    assert_eq!(
        controller.history_previews(&[&stored_id], 6),
        vec![Some("汉字".to_owned())]
    );
    assert_eq!(
        controller.history_previews(&[&stored_id], 9),
        vec![Some("汉字".to_owned())]
    );
    assert_eq!(
        controller.history_previews(&[&stored_id], 10),
        vec![Some("汉字🙂".to_owned())]
    );
    assert_eq!(
        controller.history_previews(&[&stored_id], 256),
        vec![Some("汉字🙂abc".to_owned())]
    );
    assert_eq!(controller.history_previews(&["missing"], 16), vec![None]);
    assert_eq!(
        controller.history_previews(&[&stored_id, "missing"], 5),
        vec![Some("汉".to_owned()), None]
    );
    assert_eq!(
        controller.history_previews(&[&spaced_id], 6),
        vec![Some("正文".to_owned())]
    );
    assert_eq!(
        controller.history_previews(&[&spaced_id], 256),
        vec![Some("正文🙂".to_owned())]
    );
    assert_eq!(
        controller.history_previews(&[&blank_id], 16),
        vec![Some(String::new())]
    );

    let memory_id = "memory".to_owned();
    controller.recent_dictations.entries.push_back(Entry {
        generation: None,
        awaiting_delivery: false,
        clear_id: None,
        pending_save: None,
        metadata: metadata(&memory_id),
        completion_order: None,
        recording_ms: None,
        recognition_ms: None,
        text: Some(format!("{}内存正文🙂", " \n".repeat(200))),
        possible_duplicate: false,
        prior_write: None,
        repasted: false,
    });
    assert_eq!(
        controller.history_previews(&[&memory_id], 6),
        vec![Some("内存".to_owned())]
    );
    assert_eq!(
        controller.history_previews(&[&memory_id], 256),
        vec![Some("内存正文🙂".to_owned())]
    );
    assert_eq!(
        controller.history_previews(&[&memory_id], 4),
        vec![Some("内".to_owned())]
    );
    let blank_memory = "blank-memory".to_owned();
    controller.recent_dictations.entries.push_back(Entry {
        generation: None,
        awaiting_delivery: false,
        clear_id: None,
        pending_save: None,
        metadata: metadata(&blank_memory),
        completion_order: None,
        recording_ms: None,
        recognition_ms: None,
        text: Some(" \n\t".repeat(200)),
        possible_duplicate: false,
        prior_write: None,
        repasted: false,
    });
    assert_eq!(
        controller.history_previews(&[&blank_memory], 16),
        vec![Some(String::new())]
    );
}

#[test]
fn history_previews_truncate_on_grapheme_boundaries() {
    const FAMILY: &str = "👨‍👩‍👧‍👦";
    let families = FAMILY.repeat(11);
    assert_eq!(families.len(), 275);
    let combining = format!("{}e\u{301}", "a".repeat(255));
    assert_eq!(combining.len(), 258);

    let profile = tempfile::tempdir().unwrap();
    let store = Store::for_sources(&profile.path().join("sources.json")).unwrap();
    let epoch = store.begin_dictation().unwrap();
    let stored_families_id = uuid::Uuid::new_v4().to_string();
    let stored_combining_id = uuid::Uuid::new_v4().to_string();
    let stored_families = stored_entry(epoch.clone(), &stored_families_id, &families);
    let stored_combining = stored_entry(epoch, &stored_combining_id, &combining);
    store
        .flush([&stored_families, &stored_combining].into_iter(), &[])
        .unwrap();

    let mut controller = Controller::new();
    controller.recent_dictations = RecentDictations::open(store);
    assert_eq!(
        controller.history_previews(&[&stored_families_id], 256),
        vec![Some(FAMILY.repeat(10))]
    );
    assert_eq!(
        controller.history_previews(&[&stored_families_id], 249),
        vec![Some(FAMILY.repeat(9))]
    );
    assert_eq!(
        controller.history_previews(&[&stored_combining_id], 256),
        vec![Some("a".repeat(255))]
    );

    let memory_families_id = "memory-families".to_owned();
    controller.recent_dictations.entries.push_back(Entry {
        generation: None,
        awaiting_delivery: false,
        clear_id: None,
        pending_save: None,
        metadata: metadata(&memory_families_id),
        completion_order: None,
        recording_ms: None,
        recognition_ms: None,
        text: Some(families),
        possible_duplicate: false,
        prior_write: None,
        repasted: false,
    });
    let memory_combining_id = "memory-combining".to_owned();
    controller.recent_dictations.entries.push_back(Entry {
        generation: None,
        awaiting_delivery: false,
        clear_id: None,
        pending_save: None,
        metadata: metadata(&memory_combining_id),
        completion_order: None,
        recording_ms: None,
        recognition_ms: None,
        text: Some(combining),
        possible_duplicate: false,
        prior_write: None,
        repasted: false,
    });
    assert_eq!(
        controller.history_previews(&[&memory_families_id], 256),
        vec![Some(FAMILY.repeat(10))]
    );
    assert_eq!(
        controller.history_previews(&[&memory_families_id], 249),
        vec![Some(FAMILY.repeat(9))]
    );
    assert_eq!(
        controller.history_previews(&[&memory_combining_id], 256),
        vec![Some("a".repeat(255))]
    );
}

#[test]
fn history_previews_reject_oversized_first_grapheme() {
    let combining = format!("a{}", "\u{301}".repeat(200));
    let zwj_chain = vec!["👨"; 40].join("\u{200D}");
    let profile = tempfile::tempdir().unwrap();
    let store = Store::for_sources(&profile.path().join("sources.json")).unwrap();
    let epoch = store.begin_dictation().unwrap();
    let stored_combining_id = uuid::Uuid::new_v4().to_string();
    let stored_zwj_id = uuid::Uuid::new_v4().to_string();
    let stored_combining = stored_entry(epoch.clone(), &stored_combining_id, &combining);
    let stored_zwj = stored_entry(epoch, &stored_zwj_id, &zwj_chain);
    store
        .flush([&stored_combining, &stored_zwj].into_iter(), &[])
        .unwrap();

    let mut controller = Controller::new();
    controller.recent_dictations = RecentDictations::open(store);
    assert_eq!(
        controller.history_previews(&[&stored_combining_id], 256),
        vec![None]
    );
    assert_eq!(
        controller.history_previews(&[&stored_zwj_id], 256),
        vec![None]
    );

    let memory_combining_id = "memory-combining".to_owned();
    controller.recent_dictations.entries.push_back(Entry {
        generation: None,
        awaiting_delivery: false,
        clear_id: None,
        pending_save: None,
        metadata: metadata(&memory_combining_id),
        completion_order: None,
        recording_ms: None,
        recognition_ms: None,
        text: Some(combining),
        possible_duplicate: false,
        prior_write: None,
        repasted: false,
    });
    let memory_zwj_id = "memory-zwj".to_owned();
    controller.recent_dictations.entries.push_back(Entry {
        generation: None,
        awaiting_delivery: false,
        clear_id: None,
        pending_save: None,
        metadata: metadata(&memory_zwj_id),
        completion_order: None,
        recording_ms: None,
        recognition_ms: None,
        text: Some(zwj_chain),
        possible_duplicate: false,
        prior_write: None,
        repasted: false,
    });
    assert_eq!(
        controller.history_previews(&[&memory_combining_id], 256),
        vec![None]
    );
    assert_eq!(
        controller.history_previews(&[&memory_zwj_id], 256),
        vec![None]
    );
}

#[test]
fn history_previews_handle_long_single_grapheme_clusters_quickly() {
    let combining = format!("a{}", "\u{301}".repeat(32_768));
    let zwj_chain = vec!["👨"; 8_000].join("\u{200D}");
    let mut controller = Controller::new();
    for (id, text) in [("memory-combining", combining), ("memory-zwj", zwj_chain)] {
        controller.recent_dictations.entries.push_back(Entry {
            generation: None,
            awaiting_delivery: false,
            clear_id: None,
            pending_save: None,
            metadata: metadata(id),
            completion_order: None,
            recording_ms: None,
            recognition_ms: None,
            text: Some(text),
            possible_duplicate: false,
            prior_write: None,
            repasted: false,
        });
    }
    let started = std::time::Instant::now();
    assert_eq!(
        controller.history_previews(&["memory-combining", "memory-zwj"], 256),
        vec![None, None]
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "long single grapheme previews took {:?}",
        started.elapsed()
    );
}

#[test]
fn overview_discards_results_after_clear_and_cancels_on_drop() {
    let profile = tempfile::tempdir().unwrap();
    let store = Store::for_sources(&profile.path().join("sources.json")).unwrap();
    let epoch = store.begin_dictation().unwrap();
    let row = stored_entry(
        epoch,
        &uuid::Uuid::new_v4().to_string(),
        "x".repeat(1024 * 1024).as_str(),
    );
    store.flush(std::iter::once(&row), &[]).unwrap();
    let mut c = Controller::new();
    c.recent_dictations = RecentDictations::open(store);
    let task = overview::OverviewTask::start(&c).unwrap();
    c.clear_recent_dictations().unwrap();
    assert_eq!(
        task.poll(&c).unwrap().err().unwrap().kind(),
        io::ErrorKind::Interrupted
    );
    drop(task);
    let task = overview::OverviewTask::start(&c).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(result) = task.poll(&c) {
            assert_eq!(result.unwrap().entries, 0);
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[cfg(debug_assertions)]
#[test]
fn history_links_the_exact_retry_after_restart_without_reviving_live_generations() {
    use fixture::{SyntheticDictations, open_private_history};
    use voiceport_control::trace::{Event, Evidence, Journal};

    use std::os::unix::fs::PermissionsExt;
    let profile = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let sources = profile.path().join("sources.json");
    let socket = profile.path().join("control.sock");
    let root = profile.path().join("diagnostics");
    let mut rig = SyntheticDictations::new();
    open_private_history(&mut rig.controller, &sources);
    rig.set_focus_safe(true);
    rig.controller
        .gui_traces
        .bind(Journal::for_socket_in(&socket, &root).with_app_build(Some(73)));
    let (first, _) = rig.begin(true, false);
    rig.finish(first, "synthetic-private-body");
    let first_id = rig.controller.trace_id(first).unwrap();
    let (original, _) = rig.begin(true, false);
    rig.fail_recording(original);
    let (jobs, queued) = std::sync::mpsc::sync_channel(1);
    rig.controller.worker.as_mut().unwrap().jobs = jobs;
    rig.controller.retry();
    let retry = queued.try_recv().unwrap();
    let generation = retry.generation;
    drop(retry);
    rig.finish(generation, "synthetic-private-body");
    let receipt = rig.controller.gui_dictation_receipt().unwrap();
    let trace_id = rig.controller.trace_id(receipt.session).unwrap();
    assert_ne!(first_id, trace_id);
    assert_eq!(rig.controller.trace_id(receipt.generation), Some(trace_id));
    assert!(rig.controller.finish_recent_dictation_saves());
    drop(rig);

    let mut reopened = Controller::new();
    open_private_history(&mut reopened, &sources);
    let entries = reopened.list_recent_dictations(10);
    assert_eq!(entries.len(), 2);
    let row = &entries[0];
    let list = serde_json::json!(row);
    assert_eq!(list["traceId"], trace_id.to_string());
    assert_eq!(list["session"], receipt.session);
    assert_eq!(list["generation"], receipt.generation);
    assert_eq!(list["appVersion"], env!("CARGO_PKG_VERSION"));
    assert_eq!(list["appBuild"], 73);
    assert_eq!(list["result"], "retry");
    assert_eq!(row.delivery.state, DeliveryState::NotSent);
    assert_eq!(row.attempt.original_delivery, Some(receipt.delivery));
    assert_eq!(entries[1].attempt.trace_id, Some(first_id));
    assert_eq!(entries[1].attempt.result, Some(ResultKind::Final));
    assert!(
        reopened
            .recent_dictations
            .entries
            .iter()
            .all(|e| e.generation.is_none())
    );
    let report = Journal::for_socket_in(&socket, &root)
        .query(row.attempt.trace_id.unwrap())
        .unwrap();
    assert!(
        report
            .events
            .iter()
            .any(|e| e.generation == receipt.generation
                && matches!(
                    e.evidence,
                    Evidence::Operation(Event::ResultReady {
                        kind: ResultKind::Retry
                    })
                ))
    );
    assert!(
        !serde_json::to_string(&report)
            .unwrap()
            .contains("synthetic-private-body")
    );
}

#[test]
fn submitted_terminal_history_blocks_repaste_and_keeps_uncertainty_after_copy() {
    let profile = tempfile::tempdir().unwrap();
    let sources = profile.path().join("sources.json");
    let store = Store::for_sources(&sources).unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let mut row = stored_entry(store.begin_dictation().unwrap(), &id, "合成终稿");
    row.metadata.method = Some("terminal".into());
    row.metadata.delivery.submitted(false);
    store.flush([&row].into_iter(), &[]).unwrap();
    let mut c = Controller::new();
    c.recent_dictations = RecentDictations::open(Store::for_sources(&sources).unwrap());
    let summary = c.recent_dictation_metadata(&id).unwrap();
    assert_eq!(summary.delivery_filter(), HistoryDelivery::Uncertain);
    assert_eq!(
        crate::writeback::WritebackOutcome::settled(
            summary.delivery,
            summary.failure_stage.is_some()
        )
        .title(),
        "已发送，写入未确认"
    );
    let copied = c.copy_latest_with(|text| text == "合成终稿");
    assert_eq!(copied.data["write_risk"], "uncertain");
    assert_eq!(c.latest_output_notice(), Some("已复制 · 写入无法确认"));
    assert!(c.message.contains("再按需补写"));
    assert!(!c.message.contains("重复"));
    assert_eq!(
        c.recent_dictation_metadata(&id).unwrap().delivery,
        row.metadata.delivery
    );
    let blocked = c.repaste_latest_with(|_| panic!("unconfirmed delivery reached target"));
    assert_eq!(blocked.error.unwrap().code, "possible_duplicate");
}
