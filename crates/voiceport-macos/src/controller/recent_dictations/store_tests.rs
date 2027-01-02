use super::*;

fn profile() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::for_sources(&dir.path().join("sources.json")).unwrap();
    (dir, store)
}

fn entry(epoch: &str, body: &str) -> Entry {
    Entry {
        generation: None,
        awaiting_delivery: false,
        clear_id: Some(epoch.to_owned()),
        pending_save: Some(SaveEntry::Insert),
        metadata: super::super::RecentDictationMetadata {
            attempt: Default::default(),
            id: new_id(),
            created_at_unix_ms: 1000,
            text_available: true,
            delivery: Default::default(),
            method: None,
            failure_stage: None,
            application_bundle_id: None,
            source: None,
        },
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
fn exclusive_initialization_keeps_an_intervening_clear_marker() {
    let (profile, store) = profile();
    let directory = store.open_directory().unwrap();
    assert!(store.load().unwrap().entries.is_empty());
    let peer = Store::for_sources(&profile.path().join("sources.json")).unwrap();
    peer.clear().unwrap();
    let id = peer.begin_dictation().unwrap();
    store.publish(&directory, false).unwrap();
    assert_eq!(store.begin_dictation().unwrap(), id);
    assert_eq!(fs::read_dir(profile.path()).unwrap().count(), 1);
}

#[test]
fn metadata_index_omits_bodies_and_identical_times_are_stable() {
    let (_profile, store) = profile();
    let epoch = store.begin_dictation().unwrap();
    let text = "汉字🙂\0换行\n".repeat(1800);
    let entries: Vec<_> = (0..300).map(|_| entry(&epoch, &text)).collect();
    store.flush(entries.iter(), &[]).unwrap();
    let loaded = store.load().unwrap().entries;
    assert_eq!(loaded.len(), entries.len());
    for (saved, original) in loaded.iter().zip(entries.iter().rev()) {
        assert_eq!(saved.metadata, original.metadata);
        assert!(saved.text.is_none());
    }
    let id = &entries[0].metadata.id;
    assert_eq!(store.text(id).unwrap(), text);
    let mut restored = String::new();
    while restored.len() < text.len() {
        let (part, total) = store.text_chunk(id, restored.len(), 4097).unwrap().unwrap();
        assert_eq!(total, text.len());
        assert!(!part.is_empty());
        restored.push_str(&part);
    }
    assert_eq!(restored, text);
    assert!(store.text_chunk(id, 1, 64).is_err());
    assert_eq!(store.clear().unwrap(), 300);
    assert!(store.text(id).is_err());
    assert!(store.load().unwrap().entries.is_empty());
}

#[test]
fn update_checks_the_committed_epoch_raw_metadata_and_entire_body() {
    let (_profile, store) = profile();
    let clear_id = store.begin_dictation().unwrap();
    let prefix = "听写🙂\0\n".repeat(30_000);
    let text = format!("{prefix}尾 ");
    let mut row = entry(&clear_id, &text);
    row.metadata.delivery = voiceport_control::DeliveryReceipt {
        state: voiceport_control::DeliveryState::Confirmed,
        submitted_operations: 1,
        confirmed_operations: 1,
        stopped: false,
    };
    let check = || store.matches_for_update(&row, &text).unwrap();
    store
        .write(|db| {
            save(db, &row, SaveEntry::Insert)?;
            assert!(!check(), "another connection cannot see the pending insert");
            Ok(())
        })
        .unwrap();
    assert!(check());
    assert!(
        !store
            .matches_for_update(&row, &format!("{prefix}尾"))
            .unwrap()
    );
    let id = &row.metadata.id;
    let set_info = |info: &str| {
        store
            .write(|db| {
                assert_eq!(
                    db.run(c"UPDATE entries SET info=? WHERE id=?", &[info, id])?,
                    1
                );
                Ok(())
            })
            .unwrap();
    };
    let original = serde_json::to_value(&row).unwrap();
    let mut changed = original.clone();
    changed["metadata"]["textAvailable"] = false.into();
    set_info(&changed.to_string());
    assert!(store.load().unwrap().entries[0].metadata.text_available);
    assert!(!check());
    changed["metadata"]
        .as_object_mut()
        .unwrap()
        .remove("textAvailable");
    set_info(&changed.to_string());
    assert!(store.matches_for_update(&row, &text).is_err());
    let mut changed = row.clone();
    changed.metadata.id = new_id();
    set_info(&serde_json::to_string(&changed).unwrap());
    assert!(!check());
    changed.metadata.id.clone_from(id);
    changed.metadata.delivery.confirmed_operations = 0;
    set_info(&serde_json::to_string(&changed).unwrap());
    assert!(!check());
    set_info(&original.to_string());
    assert!(check());
    store
        .write(|db| {
            db.run(c"UPDATE state SET clear_id=?", &[&new_id()])?;
            Ok(())
        })
        .unwrap();
    assert!(!check());
    store
        .write(|db| {
            db.run(c"UPDATE state SET clear_id=?", &[&clear_id])?;
            db.run(c"DELETE FROM bodies WHERE id=?", &[id])?;
            Ok(())
        })
        .unwrap();
    assert!(!check());
    fs::remove_file(store.parent.join(DATABASE)).unwrap();
    assert!(store.matches_for_update(&row, &text).is_err());
    assert!(!store.parent.join(DATABASE).exists());
}

#[test]
fn rollback_late_receipt_and_peer_reservation() {
    let (_profile, store) = profile();
    let epoch = store.begin_dictation().unwrap();
    let mut row = entry(&epoch, "完整文字");
    let id = row.metadata.id.clone();
    let failed: io::Result<()> = store.write(|db| {
        save(db, &row, SaveEntry::Insert)?;
        Err(io::ErrorKind::Interrupted.into())
    });
    assert!(failed.is_err());
    assert!(store.load().unwrap().entries.is_empty());
    assert!(store.text(&id).is_err());
    store.flush([&row].into_iter(), &[]).unwrap();
    let peer = store.clone();
    assert!(peer.repaste(&id, true).unwrap());
    row.pending_save = Some(SaveEntry::Update);
    row.metadata.method = Some("synthetic".into());
    store.flush([&row].into_iter(), &[]).unwrap();
    assert!(!store.repaste(&id, true).unwrap());
    assert!(store.load().unwrap().entries[0].repasted);
    assert_eq!(peer.clear().unwrap(), 1);
    store.flush([&row].into_iter(), &[]).unwrap();
    row.pending_save = Some(SaveEntry::Insert);
    store.flush([&row].into_iter(), &[]).unwrap();
    assert!(peer.load().unwrap().entries.is_empty());
    assert!(peer.text(&id).is_err());
}

#[test]
fn refuse_unprotected_linked_or_replaced_storage() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let (profile, store) = profile();
    store.begin_dictation().unwrap();
    let path = profile.path().join(DATABASE);
    let other = profile.path().join("other");
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(store.load().is_err());
    assert!(store.clear().is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::hard_link(&path, &other).unwrap();
    assert!(store.begin_dictation().is_err());
    fs::remove_file(&path).unwrap();
    symlink(&other, &path).unwrap();
    assert!(store.load().is_err());
    assert!(store.clear().is_err());
    fs::remove_file(&path).unwrap();
    fs::rename(&other, &path).unwrap();
    symlink(&path, profile.path().join(format!("{DATABASE}-journal"))).unwrap();
    assert!(store.begin_dictation().is_err());
}

fn snapshot_file(store: &Store, marker: &str, entries: &[&Entry]) -> Vec<u8> {
    use std::io::Write;
    let rows: Vec<_> = entries
        .iter()
        .map(|entry| {
            let mut row = serde_json::to_value(entry).unwrap();
            row["text"] = serde_json::json!(entry.text);
            row
        })
        .collect();
    let bytes = serde_json::to_vec(&serde_json::json!({"clearId":marker, "entries":rows})).unwrap();
    let mut temp = tempfile::NamedTempFile::new_in(&store.parent).unwrap();
    temp.write_all(&bytes).unwrap();
    temp.persist(store.parent.join(LEGACY)).unwrap();
    bytes
}

#[test]
fn clear_releases_directory_lock_even_if_a_child_inherited_the_descriptor() {
    let (_profile, store) = profile();
    let epoch = store.begin_dictation().unwrap();
    let row = entry(&epoch, "retained");
    store.flush([&row].into_iter(), &[]).unwrap();
    let dir = store.open_directory().unwrap();
    let lock = DirectoryLock::acquire(&dir).unwrap();
    // fork shares the open file description until the child execs or exits.
    let inherited = dir.try_clone().unwrap();
    assert_eq!(store.clear().unwrap_err().kind(), io::ErrorKind::WouldBlock);
    drop(lock);
    drop(dir);
    assert_eq!(store.clear().unwrap(), 1);
    drop(inherited);
    assert!(store.load().unwrap().entries.is_empty());
}

#[test]
fn downgrade_merge_is_idempotent_and_clear_fences_replayed_snapshots() {
    let (_profile, store) = profile();
    let epoch = store.begin_dictation().unwrap();
    let a = entry(&epoch, "新版 A");
    store.flush([&a].into_iter(), &[]).unwrap();
    // bd1792f creates a fresh marker when v1 is absent, even with v2 present.
    let marker = new_id();
    let mut b = entry(&marker, "回退后 B");
    b.metadata.method = Some("fixture".into());
    b.repasted = true;
    for _ in 0..2 {
        snapshot_file(&store, &marker, &[&b]);
        let index = store.load().unwrap();
        assert!(!index.legacy_pending && !store.has_legacy());
        assert_eq!(index.entries.len(), 2);
        assert_eq!(index.entries[0].metadata, b.metadata);
        assert_eq!(store.text(&a.metadata.id).unwrap(), "新版 A");
        assert_eq!(store.text(&b.metadata.id).unwrap(), "回退后 B");
        assert!(!store.repaste(&b.metadata.id, true).unwrap());
        assert_eq!(store.begin_dictation().unwrap(), epoch);
    }
    let c = entry(&marker, "同代新增 C");
    b.repasted = false;
    snapshot_file(&store, &marker, &[&c, &b]);
    assert_eq!(store.load().unwrap().entries.len(), 3);
    assert!(!store.repaste(&b.metadata.id, true).unwrap());
    let unknown = new_id();
    let d = entry(&unknown, "无法判定 D");
    let path = store.parent.join(LEGACY);
    let bytes = snapshot_file(&store, &unknown, &[&d]);
    for _ in 0..2 {
        let index = store.load().unwrap();
        assert!(index.legacy_pending);
        assert_eq!(index.entries.len(), 3);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(store.text(&d.metadata.id).is_err());
    }
    assert_eq!(store.clear().unwrap(), 3);
    assert!(!path.exists());
    for (id, row) in [(&marker, &b), (&unknown, &d)] {
        let bytes = snapshot_file(&store, id, &[row]);
        let index = store.load().unwrap();
        assert!(index.legacy_pending && index.entries.is_empty());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    let fresh = entry(&store.begin_dictation().unwrap(), "清空后");
    store.flush([&fresh].into_iter(), &[]).unwrap();
    let index = store.load().unwrap();
    assert!(index.legacy_pending);
    assert_eq!(index.entries.len(), 1);
    assert_eq!(index.entries[0].metadata, fresh.metadata);
}

#[test]
fn conflicting_legacy_body_rolls_back_entire_merge_and_preserves_source() {
    let (_profile, store) = profile();
    let epoch = store.begin_dictation().unwrap();
    let mut a = entry(&epoch, "original");
    store.flush([&a].into_iter(), &[]).unwrap();
    a.text = Some("conflict".into());
    let b = entry(&epoch, "rolled back");
    let bytes = snapshot_file(&store, &epoch, &[&a, &b]);
    let index = store.load().unwrap();
    assert!(index.legacy_pending);
    assert_eq!(index.entries.len(), 1);
    assert_eq!(fs::read(store.parent.join(LEGACY)).unwrap(), bytes);
    assert_eq!(store.text(&a.metadata.id).unwrap(), "original");
    assert!(store.text(&b.metadata.id).is_err());
}

#[test]
fn empty_database_requires_explicit_clear_and_then_reopens() {
    let (profile, store) = profile();
    let path = profile.path().join(DATABASE);
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    assert!(matches!(store.load(), Err(e) if e.kind()==io::ErrorKind::InvalidData));
    assert!(store.begin_dictation().is_err());
    assert_eq!(fs::metadata(&path).unwrap().len(), 0);
    let lock = store.open_directory().unwrap();
    lock.try_lock().unwrap();
    assert!(store.clear().is_err());
    assert_eq!(fs::metadata(&path).unwrap().len(), 0);
    drop(lock);
    store.clear().unwrap();
    let row = entry(&store.begin_dictation().unwrap(), "after repair");
    store.flush([&row].into_iter(), &[]).unwrap();
    let fresh = Store::for_sources(&profile.path().join("sources.json")).unwrap();
    assert_eq!(fresh.load().unwrap().entries.len(), 1);
    assert_eq!(fresh.text(&row.metadata.id).unwrap(), "after repair");
}

#[test]
fn hot_journal_recovers_before_load_begin_or_clear() {
    const CHILD: &str = "VOICEPORT_TEST_HISTORY_INTERRUPTED_PROFILE";
    const ORIGINAL: &str = "committed fixture body";
    const DIRTY: &str = "uncommitted change";
    if let Some(root) = std::env::var_os(CHILD) {
        let dir = PathBuf::from(root).join("interrupted");
        DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let store = Store::for_sources(&dir.join("sources.json")).unwrap();
        let a = entry(&store.begin_dictation().unwrap(), ORIGINAL);
        store.flush([&a].into_iter(), &[]).unwrap();
        let lock = store.open_directory().unwrap();
        lock.try_lock().unwrap();
        let db = store.database(true).unwrap();
        db.run(c"PRAGMA journal_mode=DELETE", &[]).unwrap();
        db.run(c"PRAGMA synchronous=FULL", &[]).unwrap();
        db.run(c"BEGIN IMMEDIATE", &[]).unwrap();
        assert_eq!(db.run(c"DELETE FROM entries", &[]).unwrap(), 1);
        assert_eq!(db.run(c"UPDATE bodies SET body=?", &[DIRTY]).unwrap(), 1);
        // Cache pressure alone does not guarantee a spill. Force it before
        // simulating abrupt process death without any SQLite cleanup.
        db.flush_dirty_pages().unwrap();
        unsafe { libc::_exit(86) }
    }
    for first in ["load", "begin", "clear"] {
        let dir = tempfile::tempdir().unwrap();
        let test = format!(
            "{}::hot_journal_recovers_before_load_begin_or_clear",
            module_path!().split_once("::").unwrap().1
        );
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test])
            .env(CHILD, dir.path())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(86));
        let path = dir.path().join("interrupted/sources.json");
        let store = Store::for_sources(&path).unwrap();
        // Inspect the files only after the writer exits, before any writable open.
        let journal = store.parent.join(format!("{DATABASE}-journal"));
        let log = fs::read(&journal).unwrap();
        assert!(log.starts_with(b"\xd9\xd5\x05\xf9\x20\xa1\x63\xd7"));
        assert!(
            log.windows(ORIGINAL.len())
                .any(|w| w == ORIGINAL.as_bytes())
        );
        let disk = fs::read(store.parent.join(DATABASE)).unwrap();
        assert!(disk.windows(DIRTY.len()).any(|w| w == DIRTY.as_bytes()));
        let failure = store.database(false).and_then(|db| epoch(&db)).unwrap_err();
        assert_eq!(failure.kind(), io::ErrorKind::ReadOnlyFilesystem);
        assert!(journal.exists());
        match first {
            "load" => {
                assert_eq!(store.load().unwrap().entries.len(), 1);
            }
            "begin" => {
                store.begin_dictation().unwrap();
            }
            _ => {
                assert_eq!(store.clear().unwrap(), 1);
            }
        }
        // The first operation must finish recovery by itself. Check read-only
        // before another load or append gets a chance to repair anything.
        let recovered = store.database(false).and_then(|db| epoch(&db)).unwrap();
        let rows = store.load().unwrap().entries;
        if first == "clear" {
            assert!(rows.is_empty());
        } else {
            assert_eq!(rows.len(), 1);
            assert_eq!(store.text(&rows[0].metadata.id).unwrap(), ORIGINAL);
        }
        assert_eq!(store.begin_dictation().unwrap(), recovered);
        let b = entry(&recovered, "恢复后追加");
        store.flush([&b].into_iter(), &[]).unwrap();
        let fresh = Store::for_sources(&path).unwrap();
        assert_eq!(fresh.load().unwrap().entries.len(), rows.len() + 1);
        assert_eq!(fresh.text(&b.metadata.id).unwrap(), "恢复后追加");
    }
}

#[test]
fn chunk_distinguishes_deleted_id_from_missing_body_and_file() {
    let (dir, store) = profile();
    let row = entry(&store.begin_dictation().unwrap(), "abcdef");
    let id = &row.metadata.id;
    store.flush([&row].into_iter(), &[]).unwrap();
    assert_eq!(store.text_chunk(id, 0, 3).unwrap(), Some(("abc".into(), 6)));
    store
        .write(|db| db.run(c"DELETE FROM bodies", &[]))
        .unwrap();
    assert_eq!(
        store.text_chunk(id, 3, 3).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    store.clear().unwrap();
    assert_eq!(store.text_chunk(id, 3, 3).unwrap(), None);
    fs::remove_file(dir.path().join(DATABASE)).unwrap();
    assert!(store.text_chunk(id, 3, 3).is_err());
}

#[test]
fn previews_trim_utf8_boundaries_and_report_missing_ids() {
    let (dir, store) = profile();
    let row = entry(&store.begin_dictation().unwrap(), "汉字🙂abc");
    let id = row.metadata.id.clone();
    store.flush([&row].into_iter(), &[]).unwrap();
    assert_eq!(store.previews(&[&id], 4), vec![Some("汉".to_owned())]);
    assert_eq!(store.previews(&[&id], 5), vec![Some("汉".to_owned())]);
    assert_eq!(store.previews(&[&id], 6), vec![Some("汉字".to_owned())]);
    assert_eq!(store.previews(&[&id], 9), vec![Some("汉字".to_owned())]);
    assert_eq!(store.previews(&[&id], 10), vec![Some("汉字🙂".to_owned())]);
    assert_eq!(
        store.previews(&[&id], 256),
        vec![Some("汉字🙂abc".to_owned())]
    );
    assert_eq!(store.previews(&["missing"], 16), vec![None]);
    assert_eq!(
        store.previews(&[&id, "missing"], 5),
        vec![Some("汉".to_owned()), None]
    );
    store.clear().unwrap();
    assert_eq!(store.previews(&[&id], 16), vec![None]);
    fs::remove_file(dir.path().join(DATABASE)).unwrap();
    assert_eq!(store.previews(&[&id], 16), vec![None]);
}

#[test]
fn previews_collapse_whitespace_before_truncating() {
    let (_profile, store) = profile();
    let epoch = store.begin_dictation().unwrap();
    let spaced = entry(&epoch, &format!("{}正文🙂", " \n\t".repeat(120)));
    let spaced_id = spaced.metadata.id.clone();
    let blank = entry(&epoch, &" \u{3000}\n\t".repeat(200));
    let blank_id = blank.metadata.id.clone();
    let near_budget = entry(
        &epoch,
        &format!("{}扫描正文", " ".repeat(PREVIEW_READ_BYTES - 32)),
    );
    let near_budget_id = near_budget.metadata.id.clone();
    let over_budget = entry(
        &epoch,
        &format!("{}超限正文", " ".repeat(PREVIEW_READ_BYTES + 16)),
    );
    let over_budget_id = over_budget.metadata.id.clone();
    let blank_over_budget = entry(&epoch, &" ".repeat(PREVIEW_READ_BYTES + 16));
    let blank_over_budget_id = blank_over_budget.metadata.id.clone();
    store
        .flush(
            [
                &spaced,
                &blank,
                &near_budget,
                &over_budget,
                &blank_over_budget,
            ]
            .into_iter(),
            &[],
        )
        .unwrap();
    assert_eq!(
        store.previews(&[&spaced_id], 6),
        vec![Some("正文".to_owned())]
    );
    assert_eq!(
        store.previews(&[&spaced_id], 256),
        vec![Some("正文🙂".to_owned())]
    );
    assert_eq!(store.previews(&[&blank_id], 16), vec![Some(String::new())]);
    assert_eq!(
        store.previews(&[&near_budget_id], 16),
        vec![Some("扫描正文".to_owned())]
    );
    assert_eq!(store.previews(&[&over_budget_id], 16), vec![None]);
    assert_eq!(store.previews(&[&blank_over_budget_id], 16), vec![None]);
    let spaced_words = entry(&epoch, "第一\u{3000}\u{3000}第二");
    let spaced_words_id = spaced_words.metadata.id.clone();
    store.flush([&spaced_words].into_iter(), &[]).unwrap();
    assert_eq!(
        store.previews(&[&spaced_words_id], 256),
        vec![Some("第一 第二".to_owned())]
    );
}

#[test]
fn previews_truncate_on_grapheme_boundaries() {
    const FAMILY: &str = "👨‍👩‍👧‍👦";
    let (_profile, store) = profile();
    let epoch = store.begin_dictation().unwrap();
    let families = entry(&epoch, &FAMILY.repeat(11));
    let families_id = families.metadata.id.clone();
    let combining = entry(&epoch, &format!("{}e\u{301}", "a".repeat(255)));
    let combining_id = combining.metadata.id.clone();
    store
        .flush([&families, &combining].into_iter(), &[])
        .unwrap();
    assert_eq!(
        store.previews(&[&families_id], 256),
        vec![Some(FAMILY.repeat(10))]
    );
    assert_eq!(
        store.previews(&[&families_id], 249),
        vec![Some(FAMILY.repeat(9))]
    );
    assert_eq!(
        store.previews(&[&combining_id], 256),
        vec![Some("a".repeat(255))]
    );
}

#[test]
fn previews_reject_oversized_first_grapheme() {
    const FAMILY: &str = "👨‍👩‍👧‍👦";
    let (_profile, store) = profile();
    let epoch = store.begin_dictation().unwrap();
    let combining = entry(&epoch, &format!("a{}", "\u{301}".repeat(200)));
    let combining_id = combining.metadata.id.clone();
    let zwj_chain = entry(&epoch, &vec!["👨"; 40].join("\u{200D}"));
    let zwj_chain_id = zwj_chain.metadata.id.clone();
    let family = entry(&epoch, FAMILY);
    let family_id = family.metadata.id.clone();
    store
        .flush([&combining, &zwj_chain, &family].into_iter(), &[])
        .unwrap();
    assert_eq!(store.previews(&[&combining_id], 256), vec![None]);
    assert_eq!(store.previews(&[&zwj_chain_id], 256), vec![None]);
    assert_eq!(store.previews(&[&family_id], 10), vec![None]);
}

#[test]
fn previews_do_not_split_graphemes_at_read_budget() {
    const FAMILY: &str = "👨‍👩‍👧‍👦";
    let (_profile, store) = profile();
    let epoch = store.begin_dictation().unwrap();
    let family = entry(
        &epoch,
        &format!("{}{FAMILY}", " ".repeat(PREVIEW_READ_BYTES - 4)),
    );
    let family_id = family.metadata.id.clone();
    let combining = entry(
        &epoch,
        &format!("{}e\u{301}", " ".repeat(PREVIEW_READ_BYTES - 1)),
    );
    let combining_id = combining.metadata.id.clone();
    let prefixed = entry(
        &epoch,
        &format!("ab{}{FAMILY}", " ".repeat(PREVIEW_READ_BYTES - 6)),
    );
    let prefixed_id = prefixed.metadata.id.clone();
    store
        .flush([&family, &combining, &prefixed].into_iter(), &[])
        .unwrap();
    assert_eq!(store.previews(&[&family_id], 256), vec![None]);
    assert_eq!(store.previews(&[&combining_id], 256), vec![None]);
    assert_eq!(
        store.previews(&[&prefixed_id], 256),
        vec![Some("ab".to_owned())]
    );
}

#[test]
fn previews_stop_at_read_budget() {
    let (_profile, store) = profile();
    let epoch = store.begin_dictation().unwrap();
    let after_incomplete = entry(
        &epoch,
        &format!("前文{}🙂后文", " ".repeat(PREVIEW_READ_BYTES - 8)),
    );
    let after_incomplete_id = after_incomplete.metadata.id.clone();
    let only_incomplete = entry(
        &epoch,
        &format!("{}🙂后文", " ".repeat(PREVIEW_READ_BYTES - 2)),
    );
    let only_incomplete_id = only_incomplete.metadata.id.clone();
    store
        .flush([&after_incomplete, &only_incomplete].into_iter(), &[])
        .unwrap();
    assert_eq!(
        store.previews(&[&after_incomplete_id], 256),
        vec![Some("前文".to_owned())]
    );
    assert_eq!(store.previews(&[&only_incomplete_id], 256), vec![None]);
}

#[test]
fn previews_handle_long_single_grapheme_clusters_quickly() {
    let (_profile, store) = profile();
    let epoch = store.begin_dictation().unwrap();
    let combining = entry(&epoch, &format!("a{}", "\u{301}".repeat(32_768)));
    let combining_id = combining.metadata.id.clone();
    let zwj_chain = entry(&epoch, &vec!["👨"; 8_000].join("\u{200D}"));
    let zwj_chain_id = zwj_chain.metadata.id.clone();
    store
        .flush([&combining, &zwj_chain].into_iter(), &[])
        .unwrap();
    let started = std::time::Instant::now();
    assert_eq!(store.previews(&[&combining_id], 256), vec![None]);
    assert_eq!(store.previews(&[&zwj_chain_id], 256), vec![None]);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "long single grapheme previews took {:?}",
        started.elapsed()
    );
}

#[test]
fn overview_counts_saved_ids_and_local_days_across_dst_and_clear() {
    use super::super::overview::Overview;
    use objc2::AnyThread;
    use objc2_foundation::{
        NSCalendar, NSCalendarIdentifierGregorian, NSDate, NSTimeZone, ns_string,
    };
    let (_dir, store) = profile();
    let calendar = NSCalendar::initWithCalendarIdentifier(NSCalendar::alloc(), unsafe {
        NSCalendarIdentifierGregorian
    })
    .unwrap();
    calendar.setTimeZone(&NSTimeZone::timeZoneWithName(ns_string!("America/Los_Angeles")).unwrap());
    // March 10, 2025, noon in Los Angeles, after the spring clock change.
    let now = NSDate::dateWithTimeIntervalSince1970(1_741_633_200.);
    let read = || {
        let mut summary = Overview::new(&calendar, &now).unwrap();
        store
            .visit_saved(|entry, body| {
                summary.include(entry, body, &std::sync::atomic::AtomicBool::new(false))
            })
            .unwrap();
        summary.finish()
    };
    assert_eq!(read().recording_ms, None);
    let epoch = store.begin_dictation().unwrap();
    let mut first = entry(&epoch, "汉字 A e\u{301} 👨‍👩‍👧‍👦\n");
    first.metadata.created_at_unix_ms = 1_741_590_000_000;
    first.recording_ms = Some(1000);
    first.recognition_ms = Some(200);
    let mut second = entry(&epoch, "同");
    second.metadata.created_at_unix_ms = first.metadata.created_at_unix_ms - 1;
    second.recording_ms = Some(2000);
    second.recognition_ms = Some(800);
    let mut old = entry(&epoch, "同");
    old.metadata.created_at_unix_ms = 1_739_088_000_000;
    let mut outside = entry(&epoch, "外");
    outside.metadata.created_at_unix_ms = old.metadata.created_at_unix_ms - 1;
    let mut missing = entry(&epoch, "");
    missing.text = None;
    missing.metadata.text_available = false;
    missing.metadata.created_at_unix_ms = first.metadata.created_at_unix_ms;
    store
        .flush([&first, &second, &old, &outside, &missing].into_iter(), &[])
        .unwrap();
    store.flush([&first].into_iter(), &[]).unwrap();
    let summary = read();
    assert_eq!(summary.entries, 5);
    assert_eq!(summary.characters, 8);
    assert_eq!(summary.missing_text, 1);
    assert_eq!(summary.recording_ms, Some(3000));
    assert_eq!(summary.speed_per_minute, Some(120.));
    assert_eq!(summary.saved_ms, Some(6000));
    assert_eq!(summary.mean_recognition_ms, Some(500.));
    assert_eq!(summary.today_characters, 5);
    assert_eq!(summary.last_30_days_characters, 7);
    assert_eq!(summary.days.last().unwrap().date, "2025-03-10");
    assert_eq!(summary.days.last().unwrap().missing_text, 1);
    assert_eq!(summary.days[138].characters, 1);
    let json = serde_json::to_string(&summary).unwrap();
    assert!(!json.contains("汉字") && !json.contains(&first.metadata.id));
    store.clear().unwrap();
    assert_eq!(read().entries, 0);
    assert_eq!(read().mean_recognition_ms, None);
}

#[test]
fn overview_rejects_a_peer_clear_between_reads_without_holding_the_write_lock() {
    let (profile, store) = profile();
    let peer = Store::for_sources(&profile.path().join("sources.json")).unwrap();
    let epoch = store.begin_dictation().unwrap();
    let row = entry(&epoch, "private");
    store.flush(std::iter::once(&row), &[]).unwrap();
    let result = store.visit_saved(|_, body| {
        assert_eq!(body, Some("private"));
        assert_eq!(peer.clear().unwrap(), 1);
        Ok(())
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    store
        .visit_saved(|_, _| panic!("cleared history returned a row"))
        .unwrap();
}

#[test]
fn overview_clear_rolls_back_if_a_reader_outlasts_the_commit_window() {
    let (_profile, store) = profile();
    let epoch = store.begin_dictation().unwrap();
    let row = entry(&epoch, "retained");
    store.flush(std::iter::once(&row), &[]).unwrap();
    let dir = store.open_directory().unwrap();
    let (reader, _) = store.snapshot(&dir).unwrap();
    assert!(store.clear().is_err());
    drop(reader);
    assert_eq!(store.begin_dictation().unwrap(), epoch);
    assert_eq!(store.text(&row.metadata.id).unwrap(), "retained");
    assert_eq!(store.clear().unwrap(), 1);
    assert!(store.load().unwrap().entries.is_empty());
}

#[test]
fn legacy_history_does_not_infer_trace_identity_or_version() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, store) = profile();
    let old = entry(&new_id(), "legacy synthetic body");
    let mut value = serde_json::json!(old);
    value["text"] = serde_json::json!(old.text);
    let metadata = &value["metadata"];
    assert!(metadata.get("traceId").is_none());
    assert!(metadata.get("generation").is_none());
    assert!(metadata.get("appVersion").is_none());
    let path = dir.path().join(LEGACY);
    fs::write(&path, serde_json::to_vec(&vec![value]).unwrap()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let restored = store.load().unwrap();
    assert_eq!(restored.entries[0].metadata.attempt, Default::default());
    assert_eq!(
        store.text(&old.metadata.id).unwrap(),
        "legacy synthetic body"
    );
}
