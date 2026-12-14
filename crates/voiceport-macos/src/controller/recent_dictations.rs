//! History of eligible final GUI dictations.

use super::{BlockReason, Controller, TranscriptionState, VisibleTranscript};
use objc2_foundation::{NSString, NSStringCompareOptions};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashSet, VecDeque},
    io,
    time::{Duration, Instant, SystemTime},
};
use voiceport_control::{DeliveryReceipt, DeliveryState, HistoryDelivery};

#[path = "recent_dictations/store.rs"]
mod store;
use store::{ClearId, Store};

#[cfg(debug_assertions)]
#[path = "recent_dictations/fixture.rs"]
pub(crate) mod fixture;

pub(crate) const MAX_ENTRIES: usize = 5;
pub(crate) const MAX_ENTRY_BYTES: usize = 16 * 1024;
const MAX_TOTAL_BYTES: usize = 48 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecentDictationMetadata {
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
    text: Option<String>,
    possible_duplicate: bool,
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
    shutdown_deadline: Option<Instant>,
    #[cfg(debug_assertions)]
    fixture_completion_time: Option<Duration>,
    #[cfg(any(test, debug_assertions))]
    fixture_focus_safe: Option<bool>,
}

impl RecentDictations {
    fn open(store: Store) -> Self {
        let mut history = Self::default();
        match store.load() {
            Ok(snapshot) => history.entries = snapshot.entries,
            Err(_) => {
                eprintln!("VoicePort could not load recent dictations.");
                history.load_failed = true;
            }
        }
        history.store = Some(store);
        history
    }

    fn save_entry(&mut self, index: usize, update: SaveEntry) {
        let entry = &mut self.entries[index];
        if entry.clear_id.is_some() && entry.pending_save != Some(SaveEntry::Insert) {
            entry.pending_save = Some(update);
        }
        self.flush();
    }

    /// The bounded in-memory list is also the retry queue. Never queue a
    /// tentative result or replay an entire view of the disk snapshot.
    fn flush(&mut self) -> bool {
        let Some(store) = &self.store else {
            return true;
        };
        if !self
            .entries
            .iter()
            .any(|entry| entry.pending_save.is_some())
        {
            return true;
        }
        match store.edit(|snapshot| {
            let mut changed = false;
            for entry in &self.entries {
                let Some(update) = entry.pending_save else {
                    continue;
                };
                if entry.clear_id.as_ref() != Some(&snapshot.clear_id) {
                    continue;
                }
                if let Some(saved) = snapshot
                    .entries
                    .iter_mut()
                    .find(|saved| saved.metadata.id == entry.metadata.id)
                {
                    let repasted = saved.repasted || entry.repasted;
                    *saved = entry.clone();
                    saved.repasted = repasted;
                    changed = true;
                } else if update == SaveEntry::Insert {
                    snapshot.entries.push_back(entry.clone());
                    changed = true;
                }
            }
            (changed, ())
        }) {
            Ok(()) => self.load_failed = false,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return false,
            Err(_) => eprintln!("VoicePort could not save recent dictations."),
        }
        for entry in &mut self.entries {
            entry.pending_save = None;
        }
        true
    }

    fn clear(&mut self) -> io::Result<usize> {
        if let Some(store) = &self.store {
            store.clear()?;
        } else if self.load_failed {
            // An unresolved profile can still have history on disk. Do not
            // report it cleared when we couldn't even locate its snapshot.
            return Err(std::io::ErrorKind::NotFound.into());
        }
        self.candidate = None;
        self.load_failed = false;
        let removed = self.entries.len();
        self.entries.clear();
        Ok(removed)
    }

    fn record(
        &mut self,
        generation: u64,
        text: &str,
        receipt: &super::GuiDictationReceipt,
        possible_duplicate: bool,
        awaiting_delivery: bool,
        source: Option<&str>,
    ) {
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
        let text = (text.len() <= MAX_ENTRY_BYTES).then(|| text.to_owned());
        let elapsed = SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default();
        #[cfg(debug_assertions)]
        let elapsed = self.fixture_completion_time.unwrap_or(elapsed);
        let created_at_unix_ms = elapsed.as_millis().try_into().unwrap_or_default();
        let completion_order = CompletionOrder {
            nanos_within_ms: elapsed.subsec_nanos() % 1_000_000,
            host_tick: host_clock_nanos(),
        };
        self.entries.push_front(Entry {
            generation: Some(generation),
            awaiting_delivery,
            clear_id: candidate.clear_id,
            pending_save: None,
            metadata: RecentDictationMetadata {
                id: uuid::Uuid::new_v4().to_string(),
                created_at_unix_ms,
                text_available: text.is_some(),
                delivery: receipt.delivery,
                method: receipt.method.clone(),
                failure_stage: receipt.failure_stage.clone(),
                application_bundle_id: candidate.application_bundle_id,
                source: source.map(str::to_owned),
            },
            completion_order: Some(completion_order),
            text,
            possible_duplicate,
            repasted: false,
        });
        enforce_limits(&mut self.entries);
        if !awaiting_delivery {
            self.save_entry(0, SaveEntry::Insert);
        }
    }

    fn remove_sensitive_entry(&mut self, index: usize) {
        let entry = self.entries.remove(index).expect("retained entry");
        if !entry.awaiting_delivery
            && let Some(store) = &self.store
            && store
                .edit(|snapshot| {
                    let before = snapshot.entries.len();
                    snapshot
                        .entries
                        .retain(|saved| saved.metadata.id != entry.metadata.id);
                    (snapshot.entries.len() != before, ())
                })
                .is_err()
        {
            eprintln!("VoicePort could not remove a recent dictation.");
        }
    }
}

fn sanitize(entries: &mut VecDeque<Entry>) {
    let mut ids = HashSet::new();
    entries.retain_mut(|entry| {
        if sensitive(entry.metadata.failure_stage.as_deref())
            || uuid::Uuid::parse_str(&entry.metadata.id).is_err()
            || !ids.insert(entry.metadata.id.clone())
        {
            return false;
        }
        entry.text = entry
            .text
            .take()
            .filter(|text| !text.trim().is_empty() && text.len() <= MAX_ENTRY_BYTES);
        entry.metadata.text_available = entry.text.is_some();
        true
    });
    order_and_limit(entries);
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

fn order_and_limit(entries: &mut VecDeque<Entry>) {
    // Stable sort retains the original order for legacy records sharing a
    // millisecond, or records with identical completion readings.
    entries.make_contiguous().sort_by_key(|entry| {
        std::cmp::Reverse((entry.metadata.created_at_unix_ms, entry.completion_order))
    });
    enforce_limits(entries);
}

fn enforce_limits(entries: &mut VecDeque<Entry>) {
    let mut bytes = 0;
    let keep = entries
        .iter()
        .take(MAX_ENTRIES)
        .take_while(|entry| {
            bytes += entry.text.as_ref().map_or(0, String::len);
            bytes <= MAX_TOTAL_BYTES
        })
        .count();
    entries.truncate(keep);
}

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
        self.search_recent_dictations(limit, "", None, ApplicationFilter::Any)
    }

    pub(crate) fn has_recent_dictations(&self) -> bool {
        !self.recent_dictations.entries.is_empty()
    }

    pub(crate) fn search_recent_dictations(
        &self,
        limit: usize,
        query: &str,
        delivery: Option<HistoryDelivery>,
        application: ApplicationFilter<'_>,
    ) -> Vec<RecentDictationMetadata> {
        let query = query.trim();
        let query = (!query.is_empty()).then(|| NSString::from_str(query));
        self.recent_dictations
            .entries
            .iter()
            .filter(|entry| {
                delivery.is_none_or(|filter| entry.metadata.delivery_filter() == filter)
            })
            .filter(|entry| match application {
                ApplicationFilter::Any => true,
                ApplicationFilter::Unknown => entry.metadata.application_bundle_id.is_none(),
                ApplicationFilter::Bundle(id) => {
                    entry.metadata.application_bundle_id.as_deref() == Some(id)
                }
            })
            .filter(|entry| {
                query.as_ref().is_none_or(|query| {
                    entry.text.as_deref().is_some_and(|text| {
                        // Search original ranges, so a query cannot match half of ß → ss.
                        NSString::from_str(text)
                            .rangeOfString_options(
                                query,
                                NSStringCompareOptions::CaseInsensitiveSearch,
                            )
                            .length
                            > 0
                    })
                })
            })
            .take(limit)
            .map(|entry| entry.metadata.clone())
            .collect()
    }

    pub(crate) fn recent_dictation_metadata(&self, id: &str) -> Option<&RecentDictationMetadata> {
        self.recent_dictation_entry(id).map(|entry| &entry.metadata)
    }

    /// A missing, cleared, evicted, or oversized entry has no text.
    pub(crate) fn read_recent_dictation(&self, id: &str) -> Option<&str> {
        self.recent_dictation_entry(id)?.text.as_deref()
    }

    pub(crate) fn recent_dictation_for_copy(&self, id: &str) -> Option<(Option<u64>, &str)> {
        let entry = self.recent_dictation_entry(id)?;
        Some((entry.generation, entry.text.as_deref()?))
    }

    fn recent_dictation_entry(&self, id: &str) -> Option<&Entry> {
        self.recent_dictations
            .entries
            .iter()
            .find(|entry| entry.metadata.id == id)
    }

    pub(super) fn confirmed_dictation_saved(&self, generation: u64) -> bool {
        let history = &self.recent_dictations;
        let Some(entry) = history.entries.iter().find(|entry| {
            entry.generation == Some(generation)
                && !entry.awaiting_delivery
                && entry.pending_save.is_none()
                && entry.metadata.delivery_filter() == HistoryDelivery::Confirmed
                && entry.text.as_deref() == Some(self.transcript.as_str())
        }) else {
            return false;
        };
        // A completed flush may have skipped an entry after a clear or evicted
        // it under the history limits. Check what a new process can restore.
        let Some(store) = &history.store else {
            return false;
        };
        let Ok(snapshot) = store.load_for_update(&entry.metadata.id) else {
            return false;
        };
        entry.clear_id.as_ref() == Some(&snapshot.clear_id)
            && snapshot
                .entries
                .iter()
                .any(|saved| saved.metadata == entry.metadata && saved.text == entry.text)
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
        history.candidate.is_some() || history.load_failed || !history.entries.is_empty()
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
                clear_id: history
                    .store
                    .as_ref()
                    .and_then(|store| store.begin_dictation().ok()),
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
        let existing = self
            .recent_dictations
            .entries
            .iter()
            .position(|entry| entry.generation == Some(generation));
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
        let possible_duplicate = original_may_be_partial(&receipt);
        // A late delivery check can still reject a sensitive target. Keep tentative
        // entries in memory until the original delivery settles.
        let awaiting_delivery = self.delivery.has_pending();
        if receipt.block_reason == Some(BlockReason::RetryPanelOnly) {
            // The recovery card carries the original attempt's delivery evidence.
            // History associates the receipt with the generation that produced its text.
            receipt.delivery = DeliveryReceipt::default();
            receipt.method = None;
            receipt.failure_stage = None;
        }
        if let Some(index) = existing {
            let entry = &mut self.recent_dictations.entries[index];
            let settled_now = entry.awaiting_delivery && !awaiting_delivery;
            let metadata = &mut entry.metadata;
            let changed = entry.awaiting_delivery != awaiting_delivery
                || entry.possible_duplicate != possible_duplicate
                || metadata.delivery != receipt.delivery
                || metadata.method != receipt.method
                || metadata.failure_stage != receipt.failure_stage;
            entry.awaiting_delivery = awaiting_delivery;
            entry.possible_duplicate = possible_duplicate;
            metadata.delivery = receipt.delivery;
            metadata.method = receipt.method;
            metadata.failure_stage = receipt.failure_stage;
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
                generation,
                &self.transcript,
                &receipt,
                possible_duplicate,
                awaiting_delivery,
                self.gui_result_context.source.as_deref(),
            );
        } else {
            self.discard_recent_dictation_candidate();
        }
    }
}

/// Metadata paired with a borrowed, already retained result.
pub(super) struct LatestResult<'a> {
    pub generation: Option<u64>,
    pub history_id: Option<&'a str>,
    pub text: &'a str,
    pub possible_duplicate: bool,
}

fn sensitive(failure_stage: Option<&str>) -> bool {
    matches!(failure_stage, Some("secureInput" | "sensitive"))
}

fn original_may_be_partial(gui: &super::GuiDictationReceipt) -> bool {
    let receipt = gui.delivery;
    match receipt.state {
        // A failed transcription can seal confirmed preview writes. A retry
        // carries those counts, while its own final text was panel-only.
        DeliveryState::Confirmed => {
            gui.block_reason == Some(BlockReason::RetryPanelOnly)
                && receipt.submitted_operations > 0
        }
        DeliveryState::NotSent => false,
        _ => {
            receipt.submitted_operations > 0
                || matches!(
                    receipt.state,
                    DeliveryState::AwaitingConfirmation
                        | DeliveryState::Uncertain
                        | DeliveryState::PartiallySent
                        | DeliveryState::Submitted
                )
        }
    }
}

impl Controller {
    pub(super) fn latest_result(&self) -> Option<LatestResult<'_>> {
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
            return Some(LatestResult {
                generation: Some(generation),
                history_id: entry.map(|entry| entry.metadata.id.as_str()),
                text: &self.transcript,
                possible_duplicate: history.repasted_visible == Some(generation)
                    || original_may_be_partial(&receipt),
            });
        }
        history.entries.iter().find_map(|entry| {
            Some(LatestResult {
                generation: entry.generation,
                history_id: Some(entry.metadata.id.as_str()),
                text: entry.text.as_deref()?,
                possible_duplicate: entry.possible_duplicate || entry.repasted,
            })
        })
    }

    /// Claim a persisted result before attempting a write to the input field.
    pub(super) fn reserve_repaste(&self, id: &str) -> io::Result<bool> {
        let Some(store) = &self.recent_dictations.store else {
            return Ok(true);
        };
        store
            .edit(|snapshot| {
                let Some(entry) = snapshot.entries.iter_mut().find(|e| e.metadata.id == id) else {
                    return (false, None);
                };
                if entry.repasted || entry.possible_duplicate {
                    return (false, Some(false));
                }
                entry.repasted = true;
                (true, Some(true))
            })?
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    pub(super) fn release_repaste(&self, id: &str) {
        if let Some(store) = &self.recent_dictations.store
            && store
                .edit(|snapshot| {
                    let entry = snapshot.entries.iter_mut().find(|e| e.metadata.id == id);
                    if let Some(entry) = entry {
                        entry.repasted = false;
                        (true, ())
                    } else {
                        (false, ())
                    }
                })
                .is_err()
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
