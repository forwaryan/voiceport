use super::*;

fn metadata(id: &str) -> RecentDictationMetadata {
    RecentDictationMetadata {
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
