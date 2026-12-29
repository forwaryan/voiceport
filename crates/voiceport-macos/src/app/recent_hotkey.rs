//! A short-lived selection over saved GUI dictations. Only IDs survive a refresh.
mod panel;
use crate::controller::{
    Controller,
    recent_dictations::{PREVIEW_ROWS as LIMIT, search::HistorySearch},
};
pub(super) use panel::Panel;

#[derive(Default)]
struct Picker {
    query: String,
    revision: Option<u64>,
    search: Option<HistorySearch>,
    ids: Vec<String>,
    selected: usize,
    message: &'static str,
}

impl Picker {
    fn refresh(&mut self, c: &Controller, query: &str) -> bool {
        let query = query.trim();
        let revision = Some(c.history_revision());
        if self.revision != revision || self.query != query {
            self.query = query.to_owned();
            self.revision = revision;
            self.ids.clear();
            self.selected = 0;
            self.search = (!query.is_empty()).then(|| HistorySearch::new(c, query));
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
        self.ids = c.readable_history_ids(LIMIT, matches);
        self.search = None;
        self.message = match (self.ids.is_empty(), query.is_empty()) {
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
            .min(self.ids.len().saturating_sub(1));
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
        let Some(id) = self.ids.get(self.selected) else {
            return false;
        };
        let Some((generation, text, _)) = c.recent_dictation_for_copy(id).filter(|(_, text, _)| {
            !text.trim().is_empty() && matches!(c.history_metadata_retained(id), Ok(true))
        }) else {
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
        assert_eq!(picker.ids.len(), LIMIT);
        picker.move_selection(-1);
        assert_eq!(picker.selected, 0);
        for _ in 0..6 {
            picker.move_selection(1);
        }
        assert_eq!(picker.selected, 4);
        assert!(!picker.copy(c, "needle", false, |_| panic!("stale query")));
        picker.refresh(c, "  NEEDLE  ");
        assert_eq!(picker.ids.len(), 2);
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
        assert_eq!(picker.ids.len(), 1);
        assert!(!picker.copy(&mut reader, "second", false, |_| panic!("stale selection")));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        picker.refresh(&reader, "second");
        while picker.search.is_some() {
            assert!(!picker.copy(&mut reader, "second", false, |_| panic!("pending query")));
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
            picker.refresh(&reader, "second");
        }
        assert_eq!(picker.ids.len(), 1);
        assert!(picker.copy(&mut reader, "second", false, |text| text == "first\nsecond"));
        rig.controller.clear_recent_dictations().unwrap();
        assert!(!picker.copy(&mut reader, "second", false, |_| panic!(
            "cleared in another process"
        )));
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
        assert!(picker.ids.is_empty());
        picker.refresh(c, "");
        assert_eq!(picker.ids.len(), 1);
        assert!(!picker.copy(c, "", true, |_| panic!("secure input")));
        c.clear_recent_dictations().unwrap();
        assert!(!picker.copy(c, "", false, |_| panic!("cleared")));
        picker.refresh(c, "");
        assert!(picker.ids.is_empty());
    }
}
