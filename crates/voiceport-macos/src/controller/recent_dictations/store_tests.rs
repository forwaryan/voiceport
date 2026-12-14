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
        text: Some(body.to_owned()),
        possible_duplicate: false,
        repasted: false,
    }
}

#[test]
fn exclusive_initialization_keeps_an_intervening_clear_marker() {
    let (profile, store) = profile();
    let directory = store.open_directory().unwrap();
    assert!(store.load().unwrap().is_empty());
    let peer = Store::for_sources(&profile.path().join("sources.json")).unwrap();
    peer.clear().unwrap();
    let id = peer.begin_dictation().unwrap();
    store
        .initialize(&directory, None, &VecDeque::new())
        .unwrap();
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
    let loaded = store.load().unwrap();
    assert_eq!(loaded.len(), entries.len());
    for (saved, original) in loaded.iter().zip(entries.iter().rev()) {
        assert_eq!(saved.metadata, original.metadata);
        assert!(saved.text.is_none());
    }
    let id = &entries[0].metadata.id;
    assert_eq!(store.text(id).unwrap(), text);
    let mut restored = String::new();
    while restored.len() < text.len() {
        let (part, total) = store.text_chunk(id, restored.len(), 4097).unwrap();
        assert_eq!(total, text.len());
        assert!(!part.is_empty());
        restored.push_str(&part);
    }
    assert_eq!(restored, text);
    assert!(store.text_chunk(id, 1, 64).is_err());
    assert_eq!(store.clear().unwrap(), 300);
    assert!(store.text(id).is_err());
    assert!(store.load().unwrap().is_empty());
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
    assert!(store.load().unwrap().is_empty());
    assert!(store.text(&id).is_err());
    store.flush([&row].into_iter(), &[]).unwrap();
    let peer = store.clone();
    assert!(peer.repaste(&id, true).unwrap());
    row.pending_save = Some(SaveEntry::Update);
    row.metadata.method = Some("synthetic".into());
    store.flush([&row].into_iter(), &[]).unwrap();
    assert!(!store.repaste(&id, true).unwrap());
    assert!(store.load().unwrap()[0].repasted);
    assert_eq!(peer.clear().unwrap(), 1);
    store.flush([&row].into_iter(), &[]).unwrap();
    row.pending_save = Some(SaveEntry::Insert);
    store.flush([&row].into_iter(), &[]).unwrap();
    assert!(peer.load().unwrap().is_empty());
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
