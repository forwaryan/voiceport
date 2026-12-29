//! A short-lived selection over saved GUI dictations. Rows hold only stable IDs and bounded previews.
mod panel;
use crate::controller::{
    Controller,
    recent_dictations::{
        PREVIEW_ROWS as LIMIT,
        search::{HistorySearch, PickerIndex},
    },
};
pub(super) use panel::Panel;

#[derive(Default)]
struct Picker {
    query: String,
    revision: Option<u64>,
    index: Option<PickerIndex>,
    index_failed: bool,
    search: Option<HistorySearch>,
    rows: Vec<(String, String)>,
    selected: usize,
    message: &'static str,
}

impl Picker {
    fn refresh(&mut self, c: &Controller, query: &str) -> bool {
        if self.index_failed {
            return false;
        }
        let query = query.trim();
        let revision = Some(c.history_revision());
        if self.revision != revision {
            self.rows.clear();
            self.search = None;
            self.index = c.picker_index().ok();
            if self.index.is_none() {
                self.index_failed = true;
                self.message = "无法读取听写历史，请重新打开。";
                return true;
            }
        }
        let Some(index) = self.index.as_ref() else {
            return false;
        };
        if self.revision != revision || self.query != query {
            self.query = query.to_owned();
            self.revision = revision;
            self.rows.clear();
            self.selected = 0;
            self.search = (!query.is_empty()).then(|| index.search(c, query));
        } else if self.search.is_none() {
            return false;
        }
        let matches = match self.search.as_mut().map(HistorySearch::poll) {
            Some(None) => {
                let changed = self.message != "正在搜索…";
                self.message = "正在搜索…";
                return changed;
            }
            Some(Some(Err(_))) => {
                self.message = "搜索失败，请修改关键词重试。";
                self.search = None;
                return true;
            }
            Some(Some(Ok(ids))) => Some(ids),
            None => None,
        };
        let rows = index.readable_history_rows(c, matches);
        self.search = None;
        let Ok(rows) = rows else {
            self.message = "无法读取听写历史，请重新打开。";
            return true;
        };
        self.rows = rows;
        self.message = match (self.rows.is_empty(), query.is_empty()) {
            (true, true) => "暂无可复制的听写。",
            (true, false) => "没有匹配的听写。",
            _ => "↑ ↓ 选择　Return 复制全文　Esc 返回",
        };
        true
    }

    fn move_selection(&mut self, step: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(step)
            .min(self.rows.len().saturating_sub(1));
    }

    fn copy(
        &mut self,
        c: &mut Controller,
        query: &str,
        secure: bool,
        write: impl FnOnce(&str) -> bool,
    ) -> bool {
        if secure
            || c.busy()
            || self.revision != Some(c.history_revision())
            || self.query != query.trim()
        {
            return false;
        }
        let Some((id, _)) = self.rows.get(self.selected) else {
            return false;
        };
        let Some((generation, text)) = self
            .index
            .as_ref()
            .and_then(|index| index.text_for_copy(c, id))
            .filter(|(_, text)| !text.trim().is_empty())
        else {
            self.message = "这条听写已不可用，请重新打开。";
            return false;
        };
        if !write(&text) {
            self.message = "复制失败，请重试。";
            return false;
        }
        if let Some(generation) = generation {
            c.record_final_copy(generation, &text);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::recent_dictations::fixture::SyntheticDictations;

    #[test]
    fn recent_hotkey_searches_beyond_five_and_copies_the_selected_full_text_only() {
        let mut rig = SyntheticDictations::new();
        let long = format!("  第一行\n{}\nNeedle  ", "字".repeat(5000));
        for text in [long.as_str(), "needle", "三", "四", "五", "六", "七"] {
            let (generation, target) = rig.begin(true, false);
            rig.finish(generation, text);
            assert_eq!(target.borrow().writes, 0);
        }
        let c = &mut rig.controller;
        let mut picker = Picker::default();
        picker.refresh(c, "");
        assert_eq!(picker.rows.len(), LIMIT);
        picker.move_selection(-1);
        assert_eq!(picker.selected, 0);
        for _ in 0..6 {
            picker.move_selection(1);
        }
        assert_eq!(picker.selected, 4);
        assert!(!picker.copy(c, "needle", false, |_| panic!("stale query")));
        picker.refresh(c, "  NEEDLE  ");
        assert_eq!(picker.rows.len(), 2);
        assert_eq!(picker.selected, 0);
        picker.move_selection(1);
        assert!(!picker.copy(c, "NEEDLE", false, |_| false));
        assert!(picker.copy(c, "NEEDLE", false, |text| {
            assert_eq!(text, long);
            true
        }));
        picker.refresh(c, "missing");
        assert!(!picker.copy(c, "missing", false, |_| panic!("no match")));
    }

    #[test]
    fn recent_hotkey_rechecks_persisted_text_after_another_process_clears_history() {
        use crate::controller::recent_dictations::fixture::open_private_history;
        let profile = tempfile::tempdir_in("/private/tmp").unwrap();
        let sources = profile.path().join("sources.json");
        let mut rig = SyntheticDictations::new();
        open_private_history(&mut rig.controller, &sources);
        rig.set_focus_safe(true);
        let (generation, _) = rig.begin(true, false);
        rig.finish(generation, "first\nsecond");
        assert!(rig.controller.finish_recent_dictation_saves());
        let mut reader = Controller::new();
        open_private_history(&mut reader, &sources);
        let mut picker = Picker::default();
        picker.refresh(&reader, "");
        assert_eq!(picker.rows.len(), 1);
        assert!(!picker.copy(&mut reader, "second", false, |_| panic!("stale selection")));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        picker.refresh(&reader, "second");
        while picker.search.is_some() {
            assert!(!picker.copy(&mut reader, "second", false, |_| panic!("pending query")));
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
            picker.refresh(&reader, "second");
        }
        assert_eq!(picker.rows.len(), 1);
        assert!(picker.copy(&mut reader, "second", false, |text| text == "first\nsecond"));
        rig.controller.clear_recent_dictations().unwrap();
        assert!(!picker.copy(&mut reader, "second", false, |_| panic!(
            "cleared in another process"
        )));
        let mut reopened = Picker::default();
        reopened.refresh(&reader, "");
        assert!(reopened.rows.is_empty());
        assert_eq!(reopened.message, "暂无可复制的听写。");
    }

    #[test]
    fn recent_hotkey_reopens_with_peer_inserts_into_empty_and_populated_history() {
        use crate::controller::recent_dictations::fixture::open_private_history;
        for initial in [0, 10] {
            let profile = tempfile::tempdir_in("/private/tmp").unwrap();
            let sources = profile.path().join("sources.json");
            let mut rig = SyntheticDictations::new();
            open_private_history(&mut rig.controller, &sources);
            rig.set_focus_safe(true);
            for n in 0..initial {
                let (generation, _) = rig.begin(true, false);
                rig.finish(generation, &format!("saved {n}"));
            }
            assert!(rig.controller.finish_recent_dictation_saves());
            let mut reader = Controller::new();
            open_private_history(&mut reader, &sources);
            let mut first = Picker::default();
            first.refresh(&reader, "");
            assert_eq!(first.rows.len(), initial.min(LIMIT));
            for n in 0..6 {
                let (generation, _) = rig.begin(true, false);
                rig.finish(generation, &format!("peer-only-new {n}"));
            }
            assert!(rig.controller.finish_recent_dictation_saves());
            let revision = reader.history_revision();
            let mut reopened = Picker::default();
            reopened.refresh(&reader, "");
            assert_eq!(reader.history_revision(), revision);
            assert_eq!(reader.list_recent_dictations(20).len(), initial);
            assert_eq!(reopened.rows.len(), LIMIT, "initial={initial}");
            for (index, (_, preview)) in reopened.rows.iter().enumerate() {
                assert_eq!(preview, &format!("peer-only-new {}", 5 - index));
            }
            let mut search = Picker::default();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            search.refresh(&reader, "PEER-ONLY-NEW 0");
            while search.search.is_some() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
                search.refresh(&reader, "PEER-ONLY-NEW 0");
            }
            assert_eq!(search.rows.len(), 1);
            assert!(
                search.copy(&mut reader, "PEER-ONLY-NEW 0", false, |text| text
                    == "peer-only-new 0")
            );
        }
    }

    #[test]
    fn recent_hotkey_keeps_local_pending_insert_and_drops_it_after_peer_clear() {
        use crate::controller::recent_dictations::fixture::open_private_history;
        let profile = tempfile::tempdir_in("/private/tmp").unwrap();
        let sources = profile.path().join("sources.json");
        let mut rig = SyntheticDictations::new();
        open_private_history(&mut rig.controller, &sources);
        rig.set_focus_safe(true);
        let (generation, _) = rig.begin(true, false);
        let lock = std::fs::File::open(profile.path()).unwrap();
        lock.try_lock().unwrap();
        rig.finish(generation, "pending local");
        drop(lock);
        assert!(!rig.controller.dictation_saved(generation));
        let mut picker = Picker::default();
        picker.refresh(&rig.controller, "pending");
        assert_eq!(picker.rows.len(), 1);
        assert_eq!(picker.rows[0].1, "pending local");
        assert!(!rig.controller.dictation_saved(generation));
        let mut peer = Controller::new();
        open_private_history(&mut peer, &sources);
        peer.clear_recent_dictations().unwrap();
        let mut reopened = Picker::default();
        reopened.refresh(&rig.controller, "");
        assert!(reopened.rows.is_empty());
        assert!(rig.controller.finish_recent_dictation_saves());
        assert!(rig.controller.list_recent_dictations(5).is_empty());
    }

    #[test]
    fn recent_hotkey_skips_withdrawn_rows_before_limiting_and_reports_read_errors() {
        use crate::controller::recent_dictations::fixture::{open_private_history, withdraw_saved};
        let profile = tempfile::tempdir_in("/private/tmp").unwrap();
        let sources = profile.path().join("sources.json");
        let mut rig = SyntheticDictations::new();
        open_private_history(&mut rig.controller, &sources);
        rig.set_focus_safe(true);
        for n in 0..10 {
            let (generation, _) = rig.begin(true, false);
            rig.finish(generation, &format!("saved {n}"));
        }
        assert!(rig.controller.finish_recent_dictation_saves());
        let mut reader = Controller::new();
        open_private_history(&mut reader, &sources);
        for entry in reader.list_recent_dictations(5) {
            withdraw_saved(&sources, &entry.id);
        }
        let mut picker = Picker::default();
        picker.refresh(&reader, "");
        assert_eq!(picker.rows.len(), LIMIT);
        for (index, (_, preview)) in picker.rows.iter().enumerate() {
            assert_eq!(preview, &format!("saved {}", 4 - index));
        }
        let db = profile.path().join("recent-dictations-v2.sqlite3");
        std::fs::rename(db, profile.path().join("unavailable")).unwrap();
        let mut reopened = Picker::default();
        reopened.refresh(&reader, "");
        assert!(reopened.rows.is_empty());
        assert_eq!(reopened.message, "无法读取听写历史，请重新打开。");
        assert!(!reopened.refresh(&reader, "saved"));
        assert!(reopened.rows.is_empty());
    }

    #[test]
    fn recent_hotkey_excludes_private_results_and_refuses_secure_or_cleared_content() {
        let mut rig = SyntheticDictations::new();
        let (generation, _) = rig.begin(true, false);
        rig.finish(generation, "saved");
        let (generation, _) = rig.begin_without_history(false);
        rig.finish(generation, "private");
        let c = &mut rig.controller;
        let mut picker = Picker::default();
        picker.refresh(c, "private");
        assert!(picker.rows.is_empty());
        picker.refresh(c, "");
        assert_eq!(picker.rows.len(), 1);
        assert!(!picker.copy(c, "", true, |_| panic!("secure input")));
        c.clear_recent_dictations().unwrap();
        assert!(!picker.copy(c, "", false, |_| panic!("cleared")));
        picker.refresh(c, "");
        assert!(picker.rows.is_empty());
    }
}
