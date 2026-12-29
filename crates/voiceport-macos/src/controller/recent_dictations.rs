//! History of eligible final GUI dictations.

use super::{BlockReason, Controller, TranscriptionState, VisibleTranscript};
use objc2_foundation::{NSString, NSStringCompareOptions};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    collections::{HashSet, VecDeque},
    io,
    time::{Duration, Instant, SystemTime},
};
use unicode_segmentation::UnicodeSegmentation;
use voiceport_control::{
    DeliveryReceipt, DeliveryState, HistoryDelivery,
    trace::{ResultKind, Trace, TraceId, update::Version},
};

#[path = "recent_dictations/search.rs"]
pub(crate) mod search;
#[path = "recent_dictations/sqlite.rs"]
mod sqlite;
#[path = "recent_dictations/store.rs"]
mod store;
use store::{ClearId, Store};
#[path = "recent_dictations/overview.rs"]
pub(crate) mod overview;

#[cfg(debug_assertions)]
#[path = "recent_dictations/fixture.rs"]
pub(crate) mod fixture;

#[cfg(test)]
#[path = "recent_dictations/tests.rs"]
mod tests;

pub(crate) const PREVIEW_ROWS: usize = 5;

/// Collapses whitespace and truncates to `limit` bytes on extended grapheme
/// cluster boundaries. `complete` is false for a bounded prefix of a longer
/// body; a prefix with no non-whitespace text is then unreadable, not blank.
fn preview_from_text(text: &str, limit: usize, complete: bool) -> Option<String> {
    let mut preview = String::new();
    let mut has_content = false;
    for word in text.split_whitespace() {
        has_content = true;
        if !preview.is_empty() {
            if preview.len() >= limit {
                break;
            }
            preview.push(' ');
        }
        for grapheme in word.graphemes(true) {
            if preview.len() + grapheme.len() > limit {
                if preview.ends_with(' ') {
                    preview.pop();
                }
                return (!preview.is_empty()).then_some(preview);
            }
            preview.push_str(grapheme);
        }
    }
    if !has_content {
        return complete.then(String::new);
    }
    if preview.ends_with(' ') {
        preview.pop();
    }
    Some(preview)
}

/// Persistent provenance only. The in-memory generation on Entry is process-local.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HistoryAttempt {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<TraceId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_version: Option<Version>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_build: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<ResultKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_delivery: Option<DeliveryReceipt>,
}

impl HistoryAttempt {
    fn new(receipt: &super::GuiDictationReceipt, trace: Option<&Trace>) -> Self {
        let retry = receipt.session != receipt.generation;
        Self {
            trace_id: trace.map(Trace::id),
            session: Some(receipt.session),
            generation: Some(receipt.generation),
            app_version: env!("CARGO_PKG_VERSION").to_owned().try_into().ok(),
            app_build: trace.and_then(Trace::app_build),
            result: Some(if retry {
                ResultKind::Retry
            } else {
                ResultKind::Final
            }),
            original_delivery: retry.then_some(receipt.delivery),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecentDictationMetadata {
    #[serde(flatten)]
    pub attempt: HistoryAttempt,
    pub id: String,
    pub created_at_unix_ms: u64,
    pub text_available: bool,
    pub delivery: DeliveryReceipt,
    pub method: Option<String>,
    pub failure_stage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub application_bundle_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl RecentDictationMetadata {
    /// An explicit failure requires evidence that the target write never started.
    pub(crate) fn delivery_filter(&self) -> HistoryDelivery {
        let receipt = self.delivery;
        let failed = self.failure_stage.is_some();
        match receipt.state {
            DeliveryState::Confirmed
                if !receipt.stopped
                    && !failed
                    && receipt.submitted_operations > 0
                    && receipt.confirmed_operations == receipt.submitted_operations =>
            {
                HistoryDelivery::Confirmed
            }
            DeliveryState::Waiting | DeliveryState::AwaitingConfirmation
                if !receipt.stopped && !failed =>
            {
                HistoryDelivery::Pending
            }
            DeliveryState::NotSent | DeliveryState::Waiting
                if receipt.submitted_operations == 0 && receipt.confirmed_operations == 0 =>
            {
                if failed {
                    HistoryDelivery::Failed
                } else {
                    HistoryDelivery::NotSent
                }
            }
            _ => HistoryDelivery::Uncertain,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    #[serde(skip)]
    generation: Option<u64>,
    #[serde(skip)]
    awaiting_delivery: bool,
    #[serde(skip)]
    clear_id: Option<ClearId>,
    #[serde(skip)]
    pending_save: Option<SaveEntry>,
    metadata: RecentDictationMetadata,
    #[serde(skip_serializing_if = "Option::is_none")]
    completion_order: Option<CompletionOrder>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recording_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recognition_ms: Option<u64>,
    #[serde(skip_serializing)]
    text: Option<String>,
    possible_duplicate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prior_write: Option<WriteRisk>,
    repasted: bool,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialOrd, Ord, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct CompletionOrder {
    nanos_within_ms: u32,
    // Shared by processes on this Mac, for equal wall-clock readings.
    host_tick: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SaveEntry {
    Insert,
    Update,
}

struct Candidate {
    generation: u64,
    application_bundle_id: Option<String>,
    recording_ms: Option<u64>,
    clear_id: Option<ClearId>,
}

#[derive(Default)]
pub(super) struct RecentDictations {
    candidate: Option<Candidate>,
    latest_candidate: Option<u64>,
    latest_visible: Option<u64>,
    repasted_visible: Option<u64>,
    entries: VecDeque<Entry>,
    store: Option<Store>,
    load_failed: bool,
    index_error: Option<io::ErrorKind>,
    legacy_pending: bool,
    receipt_lookup: Cell<Option<(u64, u64, Option<usize>)>>,
    dirty: bool,
    removed: Vec<String>,
    revision: u64,
    retry_at: Option<Instant>,
    shutdown_deadline: Option<Instant>,
    #[cfg(debug_assertions)]
    fixture_completion_time: Option<Duration>,
    #[cfg(any(test, debug_assertions))]
    fixture_focus_safe: Option<bool>,
}

impl RecentDictations {
    pub(super) fn capture_sealed(&mut self, generation: u64, recording_ms: Option<u64>) {
        if let Some(candidate) = self
            .candidate
            .as_mut()
            .filter(|c| c.generation == generation)
        {
            candidate.recording_ms = recording_ms;
        }
    }

    fn open(store: Store) -> Self {
        let mut history = Self {
            store: Some(store),
            ..Self::default()
        };
        history.reload();
        history
    }

    fn index_for_generation(&self, generation: u64) -> Option<usize> {
        // Polling or rendering the same receipt must not walk the entire history.
        if let Some((g, revision, index)) = self.receipt_lookup.get()
            && g == generation
            && revision == self.revision
        {
            return index;
        }
        let index = self
            .entries
            .iter()
            .position(|e| e.generation == Some(generation));
        self.receipt_lookup
            .set(Some((generation, self.revision, index)));
        index
    }

    fn reload(&mut self) {
        let Some(store) = &self.store else {
            return;
        };
        let index = match store.load() {
            Ok(index) => index,
            Err(error) => {
                self.index_error = Some(error.kind());
                return;
            }
        };
        self.merge_index(index);
    }

    fn merge_index(&mut self, mut index: store::Index) {
        merge_entries(&mut self.entries, &self.removed, &mut index);
        self.load_failed |= self.entries.iter().any(|entry| entry.clear_id.is_none());
        self.legacy_pending = index.legacy_pending;
        self.index_error = None;
        self.revision += 1;
    }

    fn begin(&mut self) -> Option<ClearId> {
        if self.index_error.is_some() || self.legacy_pending || self.store.as_ref()?.has_legacy() {
            self.reload();
        }
        match self.store.as_ref()?.begin_dictation() {
            Ok(id) => Some(id),
            Err(error) => {
                self.index_error.get_or_insert(error.kind());
                None
            }
        }
    }

    fn save_entry(&mut self, index: usize, update: SaveEntry) {
        let entry = &mut self.entries[index];
        if entry.clear_id.is_some() {
            if entry.pending_save != Some(SaveEntry::Insert) {
                entry.pending_save = Some(update);
            }
            self.dirty = true;
            self.retry_at = None;
            self.flush();
        }
    }

    // Only unsaved and provisional entries hold text. Never publish a cached
    // copy of the entire index. Keep the queue on contention and I/O errors.
    fn flush(&mut self) -> bool {
        if !self.dirty {
            return true;
        }
        if self.retry_at.is_some_and(|when| Instant::now() < when) {
            return false;
        }
        let Some(store) = &self.store else {
            return true;
        };
        let current = match store.flush(self.entries.iter().rev(), &self.removed) {
            Ok(id) => id,
            Err(error) => {
                if error.kind() != io::ErrorKind::WouldBlock {
                    if !self.load_failed {
                        eprintln!("VoicePort could not save recent dictations.");
                    }
                    self.load_failed = true;
                    self.retry_at = Some(Instant::now() + Duration::from_millis(500));
                }
                return false;
            }
        };
        self.removed.clear();
        self.dirty = false;
        self.retry_at = None;
        self.entries.retain_mut(|entry| {
            if entry.clear_id.as_ref().is_some_and(|id| id != &current) {
                return false;
            }
            if entry.pending_save.take().is_some() {
                entry.text = None;
            }
            true
        });
        self.revision += 1;
        self.load_failed = self.entries.iter().any(|entry| entry.clear_id.is_none());
        true
    }

    fn clear(&mut self) -> io::Result<usize> {
        let visible = self
            .entries
            .iter()
            .find(|entry| entry.generation.is_some() && entry.generation == self.latest_visible);
        let removed = if let Some(store) = &self.store {
            let saved = visible.filter(|entry| entry.text.is_none());
            let (removed, protected) =
                store.clear_with_visible(saved.map(|entry| entry.metadata.id.as_str()))?;
            if protected || visible.is_some_and(|entry| entry.text.is_some() && entry.repasted) {
                self.repasted_visible = self.latest_visible;
            } else if saved.is_some() {
                self.repasted_visible = None;
            }
            removed
                + self
                    .entries
                    .iter()
                    .filter(|entry| {
                        entry.awaiting_delivery
                            || entry.clear_id.is_none()
                            || entry.pending_save == Some(SaveEntry::Insert)
                    })
                    .count()
        } else if self.load_failed {
            return Err(io::ErrorKind::NotFound.into());
        } else {
            self.entries.len()
        };
        self.candidate = None;
        self.load_failed = false;
        self.legacy_pending = false;
        self.index_error = None;
        self.dirty = false;
        self.removed.clear();
        self.entries.clear();
        self.revision += 1;
        Ok(removed)
    }

    fn record(
        &mut self,
        text: &str,
        mut receipt: super::GuiDictationReceipt,
        awaiting_delivery: bool,
        source: Option<&str>,
        recognition_ms: Option<u64>,
        trace: Option<&Trace>,
    ) {
        let generation = receipt.generation;
        let Some(candidate) = self
            .candidate
            .take()
            .filter(|entry| entry.generation == generation)
        else {
            return;
        };
        if text.trim().is_empty() {
            return;
        }
        let attempt = HistoryAttempt::new(&receipt, trace);
        let prior_write = history_delivery(&mut receipt);
        let text = Some(text.to_owned());
        let elapsed = SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default();
        #[cfg(debug_assertions)]
        let elapsed = self.fixture_completion_time.unwrap_or(elapsed);
        let created_at_unix_ms = elapsed.as_millis().try_into().unwrap_or_default();
        let completion_order = CompletionOrder {
            nanos_within_ms: elapsed.subsec_nanos() % 1_000_000,
            host_tick: host_clock_nanos(),
        };
        let entry = Entry {
            generation: Some(generation),
            awaiting_delivery,
            clear_id: candidate.clear_id,
            pending_save: None,
            metadata: RecentDictationMetadata {
                id: uuid::Uuid::new_v4().to_string(),
                created_at_unix_ms,
                text_available: text.is_some(),
                delivery: receipt.delivery,
                method: receipt.method,
                failure_stage: receipt.failure_stage,
                application_bundle_id: candidate.application_bundle_id,
                source: source.map(str::to_owned),
                attempt,
            },
            completion_order: Some(completion_order),
            recording_ms: candidate.recording_ms,
            recognition_ms,
            text,
            possible_duplicate: prior_write.is_some(),
            prior_write,
            repasted: false,
        };
        let index = self
            .entries
            .partition_point(|other| other.order_key() > entry.order_key());
        self.entries.insert(index, entry);
        self.revision += 1;
        if !awaiting_delivery {
            self.save_entry(index, SaveEntry::Insert);
        }
    }

    fn remove_sensitive_entry(&mut self, index: usize) {
        let entry = self.entries.remove(index).expect("retained entry");
        self.revision += 1;
        if !entry.awaiting_delivery && self.store.is_some() {
            self.removed.push(entry.metadata.id);
            self.dirty = true;
            self.flush();
        }
    }
}

impl Entry {
    fn original_risk(&self) -> Option<WriteRisk> {
        self.prior_write
            .or_else(|| {
                WriteRisk::from_delivery(
                    self.metadata.delivery,
                    self.metadata.failure_stage.is_some(),
                )
            })
            .or_else(|| {
                self.possible_duplicate
                    .then_some(WriteRisk::PossibleDuplicate)
            })
    }

    fn write_risk(&self) -> Option<WriteRisk> {
        self.original_risk()
            .or_else(|| self.repasted.then_some(WriteRisk::PossibleDuplicate))
    }

    // A stored reservation can be released by another process after startup.
    // Consult the database at action time, not the cached index flag.
    fn local_write_risk(&self) -> Option<WriteRisk> {
        if self.text.is_some() {
            self.write_risk()
        } else {
            self.original_risk()
        }
    }

    fn order_key(&self) -> (u64, Option<CompletionOrder>) {
        (self.metadata.created_at_unix_ms, self.completion_order)
    }
}

fn sanitize(entries: &mut VecDeque<Entry>) -> io::Result<()> {
    let mut ids = HashSet::new();
    entries.retain(|entry| !sensitive(entry.metadata.failure_stage.as_deref()));
    for entry in entries.iter_mut() {
        if uuid::Uuid::parse_str(&entry.metadata.id).is_err()
            || !ids.insert(entry.metadata.id.clone())
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        entry.text = entry.text.take().filter(|text| !text.trim().is_empty());
        entry.metadata.text_available = entry.text.is_some();
    }
    order(entries);
    Ok(())
}

fn host_clock_nanos() -> u64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC_RAW, &mut time) } == 0 {
        time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
    } else {
        0
    }
}

fn merge_entries(entries: &mut VecDeque<Entry>, removed: &[String], index: &mut store::Index) {
    // Recover startup contention or a newly published legacy snapshot. Keep
    // live generations and unsaved work, never a row deleted by a peer.
    if !entries.is_empty() || !removed.is_empty() {
        let mut local = std::collections::HashMap::new();
        entries.retain(|entry| {
            if entry.clear_id.is_none() {
                return true;
            }
            if entry.clear_id != index.clear_id {
                return false;
            }
            if entry.awaiting_delivery || entry.pending_save == Some(SaveEntry::Insert) {
                return true;
            }
            if entry.generation.is_some() || entry.pending_save.is_some() {
                local.insert(entry.metadata.id.clone(), entry.clone());
            }
            false
        });
        let pending: HashSet<_> = entries.iter().map(|e| &e.metadata.id).collect();
        index.entries.retain_mut(|entry| {
            if removed.contains(&entry.metadata.id) || pending.contains(&entry.metadata.id) {
                return false;
            }
            if let Some(mut live) = local.remove(&entry.metadata.id) {
                if live.pending_save.is_some() {
                    live.repasted |= entry.repasted;
                    *entry = live;
                } else {
                    entry.generation = live.generation;
                }
            }
            true
        });
    }
    if entries.is_empty() {
        *entries = std::mem::take(&mut index.entries);
    } else {
        entries.append(&mut index.entries);
        order(entries);
    }
}

fn order(entries: &mut VecDeque<Entry>) {
    // Stable sort retains the original order for legacy records sharing a
    // millisecond, or records with identical completion readings.
    entries
        .make_contiguous()
        .sort_by_key(|entry| std::cmp::Reverse(entry.order_key()));
}

#[derive(Clone, Copy)]
pub(crate) enum ApplicationFilter<'a> {
    Any,
    Unknown,
    Bundle(&'a str),
}

impl Controller {
    pub(crate) fn load_recent_dictations(&mut self) {
        if let Some(store) = crate::plugins::default_path()
            .ok()
            .and_then(|path| Store::for_sources(&path).ok())
        {
            self.recent_dictations = RecentDictations::open(store);
        } else {
            self.recent_dictations.load_failed = true;
            eprintln!("VoicePort could not locate the recent dictation store.");
        }
    }

    pub(crate) fn list_recent_dictations(&self, limit: usize) -> Vec<RecentDictationMetadata> {
        self.recent_dictations
            .entries
            .iter()
            .take(limit)
            .map(|e| e.metadata.clone())
            .collect()
    }

    pub(crate) fn has_recent_dictations(&self) -> bool {
        !self.recent_dictations.entries.is_empty()
    }

    pub(crate) fn history_revision(&self) -> u64 {
        self.recent_dictations.revision
    }

    pub(crate) fn history_storage_error(&self) -> bool {
        self.history_storage_warning().is_some()
    }

    pub(crate) fn history_storage_warning(&self) -> Option<&'static str> {
        let history = &self.recent_dictations;
        if history.index_error == Some(io::ErrorKind::InvalidData) {
            Some("本机历史格式异常，未覆盖原件。清空会删除全部历史。")
        } else if history.load_failed || history.index_error.is_some() {
            Some("本机历史存储异常，部分听写可能未保存。")
        } else if history.legacy_pending {
            Some("旧版历史未能合并，原件已保留。清空会同时删除旧版历史。")
        } else {
            None
        }
    }

    pub(crate) fn recent_dictation_metadata(&self, id: &str) -> Option<&RecentDictationMetadata> {
        self.recent_dictation_entry(id).map(|entry| &entry.metadata)
    }

    pub(crate) fn read_recent_dictation(&self, id: &str) -> Option<String> {
        let entry = self.recent_dictation_entry(id)?;
        entry
            .text
            .clone()
            .or_else(|| self.recent_dictations.store.as_ref()?.text(id).ok())
    }

    pub(crate) fn history_metadata_retained(&self, id: &str) -> io::Result<bool> {
        self.recent_dictations
            .store
            .as_ref()
            .map_or(Ok(true), |store| store.contains(id))
    }

    pub(crate) fn history_text_chunk(
        &self,
        id: &str,
        offset: usize,
        limit: usize,
    ) -> io::Result<Option<(String, usize)>> {
        let entry = self
            .recent_dictation_entry(id)
            .ok_or(io::ErrorKind::NotFound)?;
        if let Some(text) = &entry.text {
            let end = text.floor_char_boundary(offset.saturating_add(limit).min(text.len()));
            let part = text.get(offset..end).ok_or(io::ErrorKind::InvalidInput)?;
            return Ok(Some((part.to_owned(), text.len())));
        }
        self.recent_dictations
            .store
            .as_ref()
            .ok_or(io::ErrorKind::NotFound)?
            .text_chunk(id, offset, limit)
    }

    pub(crate) fn history_previews(&self, ids: &[&str], limit: usize) -> Vec<Option<String>> {
        let mut previews = vec![None; ids.len()];
        let mut missing = Vec::new();
        for (index, id) in ids.iter().enumerate() {
            let Some(entry) = self.recent_dictation_entry(id) else {
                continue;
            };
            if let Some(text) = &entry.text {
                previews[index] = preview_from_text(text, limit, true);
            } else if entry.metadata.text_available {
                missing.push((index, *id));
            }
        }
        if !missing.is_empty()
            && let Some(store) = &self.recent_dictations.store
        {
            let missing_ids: Vec<&str> = missing.iter().map(|(_, id)| *id).collect();
            for ((index, _), preview) in
                missing.into_iter().zip(store.previews(&missing_ids, limit))
            {
                previews[index] = preview;
            }
        }
        previews
    }

    fn checked_history_write_risk(&self, id: &str) -> io::Result<Option<WriteRisk>> {
        let entry = self
            .recent_dictation_entry(id)
            .ok_or(io::ErrorKind::NotFound)?;
        if entry.text.is_some() {
            return Ok(entry.write_risk());
        }
        // Another process may have reserved or released this ID since load.
        self.recent_dictations
            .store
            .as_ref()
            .ok_or(io::ErrorKind::NotFound)?
            .write_risk(id)
    }

    pub(crate) fn history_write_risk(&self, id: &str) -> Option<WriteRisk> {
        self.checked_history_write_risk(id).unwrap_or_else(|_| {
            self.recent_dictation_entry(id)
                .and_then(Entry::write_risk)
                .or(Some(WriteRisk::Uncertain))
        })
    }

    pub(crate) fn recent_dictation_for_copy(
        &self,
        id: &str,
    ) -> Option<(Option<u64>, String, Option<WriteRisk>)> {
        let entry = self.recent_dictation_entry(id)?;
        Some((
            entry.generation,
            self.read_recent_dictation(id)?,
            self.history_write_risk(id),
        ))
    }

    fn recent_dictation_entry(&self, id: &str) -> Option<&Entry> {
        self.recent_dictations
            .entries
            .iter()
            .find(|entry| entry.metadata.id == id)
    }

    pub(crate) fn dictation_saved(&self, generation: u64) -> bool {
        let history = &self.recent_dictations;
        let Some(store) = &history.store else {
            return false;
        };
        let Some(index) = history.index_for_generation(generation) else {
            return false;
        };
        let entry = &history.entries[index];
        // A flush releases the in-memory body, but a peer can clear that row.
        entry.metadata.text_available
            && !entry.awaiting_delivery
            && entry.pending_save.is_none()
            && entry.text.is_none()
            && entry.clear_id.as_ref().is_some_and(|clear_id| {
                store
                    .has_saved_body(&entry.metadata.id, clear_id)
                    .unwrap_or(false)
            })
    }

    pub(super) fn confirmed_dictation_saved(&self, generation: u64) -> bool {
        let history = &self.recent_dictations;
        let Some(store) = &history.store else {
            return false;
        };
        // A successful flush releases the in-memory body. A peer may have
        // cleared the record since then, even while this result is visible.
        history
            .entries
            .iter()
            .find(|entry| entry.generation == Some(generation))
            .is_some_and(|entry| {
                !entry.awaiting_delivery
                    && entry.pending_save.is_none()
                    && entry.clear_id.is_some()
                    && entry.metadata.delivery_filter() == HistoryDelivery::Confirmed
                    && store
                        .matches_for_update(entry, &self.transcript)
                        .unwrap_or(false)
            })
    }

    pub(super) fn flush_recent_dictations(&mut self) {
        self.recent_dictations.flush();
    }

    pub(crate) fn finish_recent_dictation_saves(&mut self) -> bool {
        let history = &mut self.recent_dictations;
        if history.flush() {
            return true;
        }
        // The existing termination poll can retry a busy profile without
        // blocking the main thread or letting a stuck lock prevent quitting.
        let now = Instant::now();
        let deadline = history
            .shutdown_deadline
            .get_or_insert(now + Duration::from_secs(1));
        if now < *deadline {
            return false;
        }
        eprintln!("VoicePort quit before it could save recent dictations.");
        true
    }

    pub(crate) fn can_clear_recent_dictations(&self) -> bool {
        let history = &self.recent_dictations;
        history.candidate.is_some() || self.history_storage_error() || !history.entries.is_empty()
    }

    pub(crate) fn clear_recent_dictations(&mut self) -> std::io::Result<usize> {
        self.recent_dictations.clear()
    }

    fn history_focus_safe(&self) -> bool {
        #[cfg(any(test, debug_assertions))]
        if let Some(focus_safe) = self.recent_dictations.fixture_focus_safe {
            return focus_safe;
        }
        crate::delivery::Delivery::history_focus(None).is_some()
    }

    fn history_secure_input_active(&self) -> bool {
        #[cfg(any(test, debug_assertions))]
        if let Some(focus_safe) = self.recent_dictations.fixture_focus_safe {
            return !focus_safe;
        }
        crate::delivery::Delivery::secure_input()
    }

    pub(super) fn begin_recent_dictation(
        &mut self,
        generation: u64,
        focus: Option<crate::delivery::HistoryFocus>,
    ) {
        let history = &mut self.recent_dictations;
        history.latest_candidate = focus.as_ref().map(|_| generation);
        // The dedicated acceptance mode only exposes its current result.
        history.candidate = focus
            .filter(|_| self.acceptance.is_none())
            .map(|focus| Candidate {
                generation,
                application_bundle_id: focus.bundle_id(),
                recording_ms: None,
                clear_id: history.begin(),
            });
    }

    pub(super) fn retry_recent_dictation(&mut self, previous: u64, generation: u64) {
        if self.recent_dictations.latest_candidate != Some(previous) {
            return;
        }
        if !self.history_focus_safe() {
            self.discard_recent_dictation_candidate();
            return;
        }
        let history = &mut self.recent_dictations;
        history.latest_candidate = Some(generation);
        if let Some(candidate) = &mut history.candidate {
            debug_assert_eq!(candidate.generation, previous);
            candidate.generation = generation;
        }
    }

    pub(crate) fn discard_recent_dictation_candidate(&mut self) {
        self.recent_dictations.candidate = None;
        self.recent_dictations.latest_candidate = None;
    }

    pub(super) fn observe_recent_dictation(&mut self) {
        let Some(generation) = self.gui_receipt.as_ref().map(|receipt| receipt.generation) else {
            return;
        };
        if self.recent_dictations.latest_candidate == Some(generation)
            && self.history_secure_input_active()
        {
            self.discard_recent_dictation_candidate();
        }
        let candidate = self.recent_dictations.latest_candidate == Some(generation)
            && self.state.accepts(generation);
        // An eligible first draft already consumed the recording's sole history entry.
        // The current result can follow the second draft without adding another entry.
        if let Some(pair) = self.comparison()
            && self.recent_dictations.latest_visible == Some(pair.first_generation)
            && self.history_focus_safe()
        {
            self.recent_dictations.latest_visible = Some(generation);
        }
        let existing = self.recent_dictations.index_for_generation(generation);
        if !candidate && existing.is_none() {
            return;
        }
        let Some(mut receipt) = self
            .gui_dictation_receipt()
            .filter(|r| r.generation == generation)
        else {
            return;
        };
        if sensitive(receipt.failure_stage.as_deref()) {
            self.discard_recent_dictation_candidate();
            if let Some(index) = existing {
                self.recent_dictations.remove_sensitive_entry(index);
            }
            return;
        }
        // A late delivery check can still reject a sensitive target. Keep tentative
        // entries in memory until the original delivery settles.
        let awaiting_delivery = self.delivery.has_pending();
        if let Some(index) = existing {
            let prior_write = history_delivery(&mut receipt);
            let entry = &mut self.recent_dictations.entries[index];
            let settled_now = entry.awaiting_delivery && !awaiting_delivery;
            let metadata = &mut entry.metadata;
            let changed = entry.awaiting_delivery != awaiting_delivery
                || entry.prior_write != prior_write
                || metadata.delivery != receipt.delivery
                || metadata.method != receipt.method
                || metadata.failure_stage != receipt.failure_stage;
            entry.awaiting_delivery = awaiting_delivery;
            entry.possible_duplicate = prior_write.is_some();
            entry.prior_write = prior_write;
            metadata.delivery = receipt.delivery;
            metadata.method = receipt.method;
            metadata.failure_stage = receipt.failure_stage;
            if changed {
                self.recent_dictations.revision += 1;
            }
            if changed && !awaiting_delivery {
                self.recent_dictations.save_entry(
                    index,
                    if settled_now {
                        SaveEntry::Insert
                    } else {
                        SaveEntry::Update
                    },
                );
            }
            return;
        }
        if !matches!(self.visible_transcript, Some(VisibleTranscript::Final(g)) if g == generation)
            || receipt.transcription != TranscriptionState::Completed
            || self.delivery.preparing_input()
        {
            return;
        }
        if self.history_focus_safe() {
            let history = &mut self.recent_dictations;
            history.latest_candidate = None;
            history.latest_visible = Some(generation);
            history.record(
                &self.transcript,
                receipt,
                awaiting_delivery,
                self.gui_result_context.source.as_deref(),
                super::millis(self.gui_diagnostics.timings.transcription),
                self.gui_traces.get(generation),
            );
        } else {
            self.discard_recent_dictation_candidate();
        }
    }
}

/// Borrow the visible result, or own just the selected history body.
pub(super) struct LatestResult<'a> {
    pub generation: Option<u64>,
    pub history_id: Option<&'a str>,
    pub text: std::borrow::Cow<'a, str>,
    pub write_risk: Option<WriteRisk>,
}

impl LatestResult<'_> {
    pub(super) fn checked_risk(&self, controller: &Controller) -> io::Result<Option<WriteRisk>> {
        match (self.write_risk, self.history_id) {
            (None, Some(id)) => controller.checked_history_write_risk(id),
            (risk, _) => Ok(risk),
        }
    }

    pub(super) fn copy_risk(&self, controller: &Controller) -> Option<WriteRisk> {
        self.write_risk.or_else(|| {
            self.history_id
                .and_then(|id| controller.history_write_risk(id))
        })
    }
}

pub(super) fn sensitive(failure_stage: Option<&str>) -> bool {
    matches!(failure_stage, Some("secureInput" | "sensitive"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum WriteRisk {
    Partial,
    Uncertain,
    PossibleDuplicate,
}

impl WriteRisk {
    fn from_delivery(receipt: DeliveryReceipt, failed: bool) -> Option<Self> {
        use crate::writeback::WritebackOutcome;
        match WritebackOutcome::settled(receipt, failed) {
            WritebackOutcome::Partial => Some(Self::Partial),
            WritebackOutcome::Submitted => Some(Self::Uncertain),
            WritebackOutcome::Uncertain if receipt.state != DeliveryState::Confirmed => {
                Some(Self::Uncertain)
            }
            _ => None,
        }
    }

    pub(crate) fn caption(self, copied: bool) -> &'static str {
        match (self, copied) {
            (Self::Partial, false) => "已部分写入 · 请先检查",
            (Self::Partial, true) => "已复制 · 已部分写入",
            (Self::Uncertain, false) => "写入无法确认 · 请先检查",
            (Self::Uncertain, true) => "已复制 · 写入无法确认",
            (Self::PossibleDuplicate, false) => "粘贴可能重复 · 请先检查",
            (Self::PossibleDuplicate, true) => "已复制 · 粘贴可能重复",
        }
    }

    pub(crate) fn warning(self) -> &'static str {
        match self {
            Self::Partial => "已部分写入，请先核对原输入框，再按需补写",
            Self::Uncertain => "写入无法确认，请先核对原输入框，再按需补写",
            Self::PossibleDuplicate => "粘贴可能重复，请先检查输入框",
        }
    }
}

fn history_delivery(receipt: &mut super::GuiDictationReceipt) -> Option<WriteRisk> {
    let prior_write = original_write_risk(receipt);
    if receipt.block_reason == Some(BlockReason::RetryPanelOnly) {
        // The original delivery belongs to the failed attempt, not the retry text.
        receipt.delivery = DeliveryReceipt::default();
        receipt.method = None;
        receipt.failure_stage = None;
    }
    prior_write
}

pub(super) fn original_write_risk(gui: &super::GuiDictationReceipt) -> Option<WriteRisk> {
    let receipt = gui.delivery;
    // A confirmed preview belongs to the failed attempt. Only the retry
    // produced a final text, and that text stayed in the panel.
    if gui.block_reason == Some(BlockReason::RetryPanelOnly)
        && receipt.state == DeliveryState::Confirmed
        && receipt.submitted_operations > 0
    {
        return Some(
            if receipt.submitted_operations == receipt.confirmed_operations {
                WriteRisk::Partial
            } else {
                WriteRisk::Uncertain
            },
        );
    }
    WriteRisk::from_delivery(receipt, gui.failure_stage.is_some())
}

impl Controller {
    pub(super) fn latest_result(&self) -> Option<LatestResult<'_>> {
        self.try_latest_result().ok().flatten()
    }

    pub(super) fn try_latest_result(&self) -> io::Result<Option<LatestResult<'_>>> {
        let history = &self.recent_dictations;
        if let Some(generation) = history.latest_visible
            && matches!(self.visible_transcript, Some(VisibleTranscript::Final(g)) if g == generation)
            && !self.transcript.trim().is_empty()
            && let Some(receipt) = self
                .gui_dictation_receipt()
                .filter(|receipt| receipt.generation == generation)
                .or_else(|| {
                    self.retained_gui_result()
                        .map(|result| result.receipt.clone())
                })
            && !sensitive(receipt.failure_stage.as_deref())
        {
            let entry = history
                .entries
                .iter()
                .find(|entry| entry.generation == Some(generation));
            return Ok(Some(LatestResult {
                generation: Some(generation),
                history_id: entry.map(|entry| entry.metadata.id.as_str()),
                text: std::borrow::Cow::Borrowed(&self.transcript),
                write_risk: original_write_risk(&receipt)
                    .or_else(|| entry.and_then(Entry::local_write_risk))
                    .or_else(|| {
                        (entry.is_none() && history.repasted_visible == Some(generation))
                            .then_some(WriteRisk::PossibleDuplicate)
                    }),
            }));
        }
        let Some(entry) = history
            .entries
            .iter()
            .find(|entry| entry.metadata.text_available)
        else {
            return Ok(None);
        };
        let text = self
            .read_recent_dictation(&entry.metadata.id)
            .ok_or(io::ErrorKind::NotFound)?;
        Ok(Some(LatestResult {
            generation: entry.generation,
            history_id: Some(entry.metadata.id.as_str()),
            text: std::borrow::Cow::Owned(text),
            write_risk: entry.local_write_risk(),
        }))
    }

    /// Claim a persisted result before attempting a write to the input field.
    pub(super) fn reserve_repaste(&self, id: &str) -> io::Result<bool> {
        let Some(store) = &self.recent_dictations.store else {
            return Ok(true);
        };
        store.repaste(id, true)
    }

    pub(super) fn release_repaste(&self, id: &str) {
        if let Some(store) = &self.recent_dictations.store
            && store.repaste(id, false).is_err()
        {
            eprintln!("VoicePort could not release a recent dictation repaste reservation.");
        }
    }

    pub(super) fn mark_repasted(&mut self, generation: Option<u64>, history_id: Option<&str>) {
        let history = &mut self.recent_dictations;
        if generation.is_some() && history.latest_visible == generation {
            history.repasted_visible = generation;
        }
        if let Some(entry) = history
            .entries
            .iter_mut()
            .find(|entry| history_id == Some(entry.metadata.id.as_str()))
        {
            entry.repasted = true;
        }
    }
}
