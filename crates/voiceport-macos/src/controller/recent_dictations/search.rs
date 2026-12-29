//! Body search runs off the AppKit thread. Only matching IDs cross back to
//! the UI, so a page change can reuse the same search without reading text.
use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
};

pub(crate) type Matches = HashSet<String>;

pub(crate) struct HistorySearch {
    query: String,
    revision: u64,
    cancel: Arc<AtomicBool>,
    receiver: Receiver<io::Result<Matches>>,
    result: Option<io::Result<Matches>>,
}

impl Drop for HistorySearch {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn contains(text: &str, query: &NSString) -> bool {
    // Search original ranges so a query cannot match half of ß → ss.
    NSString::from_str(text)
        .rangeOfString_options(query, NSStringCompareOptions::CaseInsensitiveSearch)
        .length
        > 0
}

impl HistorySearch {
    pub(crate) fn new(c: &Controller, query: &str) -> Self {
        Self::for_entries(c, query, &c.recent_dictations.entries)
    }

    fn for_entries(c: &Controller, query: &str, entries: &VecDeque<Entry>) -> Self {
        let (sender, receiver) = mpsc::channel();
        let mut search = Self {
            query: query.trim().to_owned(),
            revision: c.history_revision(),
            cancel: Arc::new(AtomicBool::new(false)),
            receiver,
            result: None,
        };
        let query = NSString::from_str(&search.query);
        let history = &c.recent_dictations;
        let mut matches = Matches::new();
        let mut persisted = false;
        for entry in entries {
            if let Some(text) = &entry.text {
                if contains(text, &query) {
                    matches.insert(entry.metadata.id.clone());
                }
            } else if entry.metadata.text_available {
                persisted = true;
            }
        }
        if let Some(store) = history.store.clone().filter(|_| persisted) {
            let cancel = search.cancel.clone();
            let needle = search.query.clone();
            let spawned = std::thread::Builder::new()
                .name("history search".into())
                .spawn(move || {
                    let query = NSString::from_str(&needle);
                    let result = store.scan(|id, body| {
                        if cancel.load(Ordering::Relaxed) {
                            return Err(io::ErrorKind::Interrupted.into());
                        }
                        if contains(body, &query) {
                            matches.insert(id.to_owned());
                        }
                        Ok(())
                    });
                    let _ = sender.send(result.map(|()| matches));
                });
            if let Err(error) = spawned {
                search.result = Some(Err(error));
            }
        } else {
            search.result = Some(Ok(matches));
        }
        search
    }

    pub(crate) fn failed(&self) -> bool {
        matches!(self.result, Some(Err(_)))
    }

    pub(crate) fn current(&self, c: &Controller, query: &str) -> bool {
        self.query == query.trim() && self.revision == c.history_revision()
    }

    pub(crate) fn poll(&mut self) -> Option<io::Result<&Matches>> {
        if self.result.is_none() {
            self.result = Some(match self.receiver.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => Err(io::ErrorKind::BrokenPipe.into()),
            });
        }
        self.result
            .as_ref()
            .map(|result| result.as_ref().map_err(|e| e.kind().into()))
    }
}

impl Controller {
    pub(crate) fn picker_index(&self) -> io::Result<PickerIndex> {
        let history = &self.recent_dictations;
        let Some(store) = &history.store else {
            return Ok(PickerIndex {
                entries: history.entries.clone(),
            });
        };
        let mut index = store.picker_index()?;
        if index.clear_id.is_none() && history.entries.iter().any(|entry| entry.clear_id.is_some())
        {
            return Err(io::ErrorKind::NotFound.into());
        }
        // Keep the live controller's visible result and repaste evidence intact.
        let mut entries = history
            .entries
            .iter()
            .filter(|entry| {
                entry.clear_id.is_none()
                    || entry.awaiting_delivery
                    || entry.pending_save.is_some()
                    || entry.generation.is_some()
            })
            .cloned()
            .collect();
        merge_entries(&mut entries, &history.removed, &mut index);
        Ok(PickerIndex { entries })
    }
}

pub(crate) struct PickerIndex {
    entries: VecDeque<Entry>,
}

impl PickerIndex {
    pub(crate) fn search(&self, c: &Controller, query: &str) -> HistorySearch {
        HistorySearch::for_entries(c, query, &self.entries)
    }

    pub(crate) fn text_for_copy(&self, c: &Controller, id: &str) -> Option<(Option<u64>, String)> {
        let entry = self.entries.iter().find(|entry| entry.metadata.id == id)?;
        let text = match &entry.text {
            Some(text) => text.clone(),
            None => c.recent_dictations.store.as_ref()?.text(id).ok()?,
        };
        if let Some(store) = &c.recent_dictations.store {
            let epoch = entry.clear_id.as_ref()?;
            if !store.has_saved_body(id, epoch).ok()? {
                return None;
            }
        }
        Some((entry.generation, text))
    }

    pub(crate) fn readable_history_rows(
        &self,
        c: &Controller,
        matches: Option<&Matches>,
    ) -> io::Result<Vec<(String, String)>> {
        let history = &c.recent_dictations;
        let mut rows = Vec::new();
        let mut reader = None;
        for entry in &self.entries {
            let id = &entry.metadata.id;
            if !entry.metadata.text_available || matches.is_some_and(|ids| !ids.contains(id)) {
                continue;
            }
            let preview = if let Some(text) = &entry.text {
                preview_from_text(text, 256, true)
            } else {
                if reader.is_none() {
                    let store = history.store.as_ref().ok_or(io::ErrorKind::NotFound)?;
                    reader = Some(store.preview_reader()?);
                }
                reader.as_ref().unwrap()(entry, 256)?
            };
            if let Some(preview) = preview.filter(|text| !text.is_empty()) {
                rows.push((id.clone(), preview));
                if rows.len() == PREVIEW_ROWS {
                    break;
                }
            }
        }
        Ok(rows)
    }
}

impl Controller {
    pub(crate) fn has_readable_history(&self) -> bool {
        self.recent_dictations
            .entries
            .iter()
            .any(|e| e.metadata.text_available)
    }

    pub(crate) fn history_applications(&self) -> (usize, Vec<(Option<&str>, usize)>) {
        let mut counts = std::collections::HashMap::new();
        let mut order = Vec::new();
        for entry in &self.recent_dictations.entries {
            let id = entry.metadata.application_bundle_id.as_deref();
            let count = counts.entry(id).or_insert_with(|| {
                order.push(id);
                0usize
            });
            *count += 1;
        }
        let applications = order.into_iter().map(|id| (id, counts[&id])).collect();
        (self.recent_dictations.entries.len(), applications)
    }

    pub(crate) fn history_page(
        &self,
        offset: usize,
        limit: usize,
        matches: Option<&Matches>,
        delivery: Option<HistoryDelivery>,
        application: ApplicationFilter<'_>,
    ) -> (usize, Vec<RecentDictationMetadata>) {
        let entries = &self.recent_dictations.entries;
        if matches.is_none() && delivery.is_none() && matches!(application, ApplicationFilter::Any)
        {
            return (
                entries.len(),
                entries
                    .iter()
                    .skip(offset)
                    .take(limit)
                    .map(|e| e.metadata.clone())
                    .collect(),
            );
        }
        let mut total = 0;
        let mut page = Vec::new();
        for entry in entries {
            let meta = &entry.metadata;
            let app_matches = match application {
                ApplicationFilter::Any => true,
                ApplicationFilter::Unknown => meta.application_bundle_id.is_none(),
                ApplicationFilter::Bundle(id) => meta.application_bundle_id.as_deref() == Some(id),
            };
            if app_matches
                && delivery.is_none_or(|state| meta.delivery_filter() == state)
                && matches.is_none_or(|ids| ids.contains(&meta.id))
            {
                if total >= offset && page.len() < limit {
                    page.push(meta.clone());
                }
                total += 1;
            }
        }
        (total, page)
    }

    #[cfg(debug_assertions)]
    pub(crate) fn search_recent_dictations(
        &self,
        limit: usize,
        query: &str,
        delivery: Option<HistoryDelivery>,
        application: ApplicationFilter<'_>,
    ) -> Vec<RecentDictationMetadata> {
        let mut search = HistorySearch::new(self, query);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(result) = search.poll() {
                return self
                    .history_page(0, limit, Some(result.unwrap()), delivery, application)
                    .1;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}
