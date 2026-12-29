use super::*;
use crate::{
    controller::failed_retry::{INITIAL_RETENTION, RETRY_RETENTION},
    fallback::{Edit, Policy, Status},
    local_models,
    model_library::ALL_MODELS,
};
use std::time::{Duration, Instant};
use voiceport_core::language;

const GGUF_INTERVAL: Duration = Duration::from_secs(2);

fn key() -> &'static NSString {
    ns_string!("dictationFallbackModelsV1")
}

fn save(defaults: &NSUserDefaults, policy: &Policy) {
    let value = NSString::from_str(&policy.encode());
    unsafe { defaults.setObject_forKey(Some(&value), key()) };
}

pub(super) fn load(c: &mut Controller, defaults: &NSUserDefaults) {
    if defaults.objectForKey(key()).is_none() {
        return;
    }
    match defaults
        .stringForKey(key())
        .and_then(|s| Policy::load(&s.to_string()))
    {
        Some(policy) => c.fallback = policy,
        None => c.message = "备用模型顺序无效，已停用。请重新添加本机模型。".into(),
    }
}

#[derive(PartialEq, Eq)]
struct Snapshot {
    order: Policy,
    revision: u64,
    primary: String,
    language: String,
    checking: bool,
    failed: bool,
    gguf: Vec<(&'static str, Status)>,
    next_check: Instant,
}

impl Snapshot {
    fn matches(&self, c: &Controller) -> bool {
        self.revision == c.catalog_revision
            && self.primary == c.source_id
            && self.language == c.language
            && self.order == c.fallback
            && self.checking == c.discovering()
            && self.failed == c.catalog_refresh_failed()
    }

    fn gguf_status(c: &Controller) -> Vec<(&'static str, Status)> {
        ALL_MODELS
            .iter()
            .filter(|model| model.kind.gguf())
            .map(|model| {
                (
                    model.id,
                    Policy::status(&c.catalog, model.id, &c.source_id, &c.language),
                )
            })
            .collect()
    }

    fn needs_refresh(&mut self, c: &Controller, now: Instant) -> bool {
        if !self.matches(c) {
            return true;
        }
        if self.checking || self.failed || now < self.next_check {
            return false;
        }
        self.next_check = now + GGUF_INTERVAL;
        self.gguf != Self::gguf_status(c)
    }

    fn new(c: &Controller, now: Instant) -> Self {
        Self {
            order: c.fallback.clone(),
            revision: c.catalog_revision,
            primary: c.source_id.clone(),
            language: c.language.clone(),
            checking: c.discovering(),
            failed: c.catalog_refresh_failed(),
            gguf: if c.discovering() || c.catalog_refresh_failed() {
                Vec::new()
            } else {
                Self::gguf_status(c)
            },
            next_check: now + GGUF_INTERVAL,
        }
    }
}

pub(super) struct Panel {
    pub(super) popup: Retained<NSPopUpButton>,
    pub(super) toggle: Retained<NSButton>,
    pub(super) up: Retained<NSButton>,
    pub(super) down: Retained<NSButton>,
    pub(super) summary: Retained<NSTextField>,
    snapshot: RefCell<Option<Snapshot>>,
    ids: RefCell<Vec<String>>,
    addable: RefCell<Vec<bool>>,
}

impl Panel {
    fn selected(&self) -> Option<String> {
        self.ids
            .borrow()
            .get(self.popup.indexOfSelectedItem() as usize)
            .cloned()
    }

    fn refresh(&self, c: &Controller, idle: bool) {
        let enabled = idle && !c.discovering() && !c.catalog_refresh_failed();
        let now = Instant::now();
        let refresh = self
            .snapshot
            .borrow_mut()
            .as_mut()
            .is_none_or(|s| s.needs_refresh(c, now));
        if refresh {
            let snapshot = Snapshot::new(c, now);
            let selected = self.selected();
            let order = c.fallback.order();
            let active = if snapshot.checking || snapshot.failed {
                Vec::new()
            } else {
                c.fallback.candidates(&c.catalog, &c.source_id, &c.language)
            };
            let mut ids = order.to_vec();
            ids.extend(
                ALL_MODELS
                    .iter()
                    .filter(|m| !order.iter().any(|id| id == m.id))
                    .map(|m| m.id.to_owned()),
            );
            let mut addable = Vec::with_capacity(ids.len());
            self.popup.removeAllItems();
            for (i, id) in ids.iter().enumerate() {
                let prefix = if i < order.len() {
                    format!("{} · ", i + 1)
                } else {
                    String::new()
                };
                let status = if snapshot.checking || snapshot.failed {
                    Status::Unavailable
                } else {
                    Policy::status(&c.catalog, id, &c.source_id, &c.language)
                };
                addable.push(i >= order.len() && status == Status::Ready);
                let status = match status {
                    Status::Ready if i < order.len() => "可用",
                    Status::Ready => "可添加",
                    Status::Primary => "当前来源",
                    Status::Incompatible => "语言不兼容",
                    Status::Unavailable if snapshot.checking => "检查中",
                    Status::Unavailable if snapshot.failed => "待刷新",
                    Status::Unavailable => "不可用",
                };
                let title = format!("{prefix}{} · {status}", local_models::title(id));
                self.popup.addItemWithTitle(&NSString::from_str(&title));
            }
            let index = selected
                .and_then(|s| ids.iter().position(|id| *id == s))
                .unwrap_or_else(|| {
                    if order.is_empty() {
                        addable.iter().position(|&ok| ok).unwrap_or(0)
                    } else {
                        0
                    }
                });
            self.popup.selectItemAtIndex(index as isize);
            *self.ids.borrow_mut() = ids;
            *self.addable.borrow_mut() = addable;
            let language = language::LANGUAGES[language::index(&c.language)].1;
            let summary = if snapshot.checking {
                "正在检查本机模型…".into()
            } else if snapshot.failed {
                "检查失败，请在「转写来源」中刷新。".into()
            } else {
                format!(
                    "{language} · 已添加 {} 个，当前可用 {} 个",
                    order.len(),
                    active.len()
                )
            };
            self.summary.setStringValue(&NSString::from_str(&summary));
            *self.snapshot.borrow_mut() = Some(snapshot);
        }
        let index = self.popup.indexOfSelectedItem() as usize;
        let count = c.fallback.order().len();
        let saved = index < count;
        let title = if saved {
            ns_string!("移除")
        } else {
            ns_string!("添加")
        };
        if *self.toggle.title() != *title {
            self.toggle.setTitle(title);
        }
        self.popup.setEnabled(idle);
        self.up.setEnabled(idle && saved && index > 0);
        self.down.setEnabled(idle && saved && index + 1 < count);
        self.toggle.setEnabled(
            idle && (saved || enabled && self.addable.borrow().get(index) == Some(&true)),
        );
    }
}

fn retention_text() -> String {
    format!(
        "失败录音本机暂存 {} 分钟。仅完整录音且无预览、无写入时，首次保留起 {} 分钟，不续期。",
        INITIAL_RETENTION.as_secs() / 60,
        RETRY_RETENTION.as_secs() / 60
    )
}

const DESTINATION_TEXT: &str =
    "备用模型只影响排序。每次手选来源并确认音频去向，服务或插件可能转发音频。";

impl Delegate {
    pub(super) fn build_fallback_panel(&self, section: &NSView) {
        let width = section.bounds().size.width;
        let label = self.label(
            section,
            "失败重试 · 备用模型",
            rect(16., 91., 130., 22.),
            14.,
        );
        label.setAccessibilityElement(true);
        let summary = self.caption(section, "正在读取…", rect(150., 91., width - 166., 22.));
        summary.setAccessibilityElement(true);
        summary.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        summary.setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.fallback.summary")));
        let retention = retention_text();
        for (y, text, id) in [
            (
                71.,
                retention.as_str(),
                ns_string!("voiceport.settings.fallback.retention"),
            ),
            (
                51.,
                DESTINATION_TEXT,
                ns_string!("voiceport.settings.fallback.destination"),
            ),
        ] {
            let info = self.caption(section, text, rect(16., y, width - 32., 19.));
            info.setAccessibilityElement(true);
            info.setAccessibilityIdentifier(Some(id));
            info.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
            info.setToolTip(Some(&NSString::from_str(text)));
        }
        let popup = self.popup(
            section,
            &[],
            sel!(selectFallbackModel:),
            rect(16., 18., width - 244., 30.),
        );
        popup.setAccessibilityLabel(Some(ns_string!("备用模型顺序与可用性")));
        popup.setAccessibilityIdentifier(Some(ns_string!("voiceport.settings.fallback.models")));
        popup.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        let toggle = self.button(
            section,
            "添加",
            sel!(toggleFallbackModel:),
            width - 220.,
            17.,
            64.,
        );
        let up = self.button(
            section,
            "上移",
            sel!(moveFallbackUp:),
            width - 150.,
            17.,
            64.,
        );
        let down = self.button(
            section,
            "下移",
            sel!(moveFallbackDown:),
            width - 80.,
            17.,
            64.,
        );
        for button in [&toggle, &up, &down] {
            button.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
        }
        let panel = Panel {
            popup,
            toggle,
            up,
            down,
            summary,
            snapshot: Default::default(),
            ids: Default::default(),
            addable: Default::default(),
        };
        if let Some(c) = self.ivars().controller.borrow().as_ref() {
            panel.refresh(c, false);
        }
        let _ = self.ivars().fallback_panel.set(panel);
    }

    pub(super) fn refresh_fallback_panel(&self, c: &Controller, idle: bool) {
        if let Some(panel) = self.ivars().fallback_panel.get()
            && !panel.popup.isHiddenOrHasHiddenAncestor()
        {
            panel.refresh(c, idle);
        }
    }

    pub(super) fn edit_fallback(&self, action: Option<Edit>) {
        let Some(panel) = self.ivars().fallback_panel.get() else {
            return;
        };
        if self.settings_locked()
            || self.ivars().quitting.get()
            || self.ivars().permission_rx.borrow().is_some()
            || self.ivars().pending_hotkey.borrow().is_some()
            || self.ivars().control.borrow().preparing()
        {
            return;
        }
        self.with_controller(|c| {
            if c.busy()
                || !panel
                    .snapshot
                    .borrow()
                    .as_ref()
                    .is_some_and(|s| s.matches(c))
            {
                return;
            }
            let Some(id) = panel.selected() else {
                return;
            };
            let action = action.unwrap_or(if c.fallback.order().contains(&id) {
                Edit::Remove
            } else {
                Edit::Add
            });
            let status = Policy::status(&c.catalog, &id, &c.source_id, &c.language);
            if matches!(action, Edit::Add)
                && (c.discovering() || c.catalog_refresh_failed() || status != Status::Ready)
            {
                panel.snapshot.borrow_mut().take();
                return;
            }
            let mut next = c.fallback.clone();
            if !next.edit(&id, action, status) {
                return;
            }
            save(&self.workflow_defaults(), &next);
            c.fallback = next;
        });
        self.refresh();
    }
}

#[test]
fn retry_settings_explain_the_two_deadlines_and_manual_confirmation() {
    assert_eq!(
        retention_text(),
        "失败录音本机暂存 1 分钟。仅完整录音且无预览、无写入时，首次保留起 5 分钟，不续期。"
    );
    assert!(DESTINATION_TEXT.contains("备用模型只影响排序"));
    assert!(DESTINATION_TEXT.contains("每次手选来源并确认音频去向"));
    assert!(DESTINATION_TEXT.contains("可能转发音频"));
}

#[cfg(all(test, debug_assertions, target_arch = "aarch64"))]
#[test]
fn backup_order_round_trips_through_controller_preferences() {
    use local_models::{CHATGPT, PARAFORMER, WHISPER};
    let fixture = control::FixtureDefaults::new();
    let defaults = &fixture.store;
    let c = Delegate::load_controller_preferences(defaults);
    assert!(c.fallback.order().is_empty());
    let policy = Policy::load(&serde_json::to_string(&[WHISPER, PARAFORMER]).unwrap()).unwrap();
    save(defaults, &policy);
    let c = Delegate::load_controller_preferences(defaults);
    assert_eq!(c.fallback, policy);
    assert_eq!(c.source_id, CHATGPT);
    assert!(c.language.is_empty());
    defaults.setBool_forKey(true, key());
    let c = Delegate::load_controller_preferences(defaults);
    assert!(c.fallback.order().is_empty());
    assert_eq!(c.source_id, CHATGPT);
}

#[cfg(all(test, debug_assertions, target_arch = "aarch64"))]
#[test]
fn gguf_disappearance_invalidates_the_preview_without_a_catalog_revision() {
    let fixture = crate::local_runtime::gguf::fixture::Fixture::new();
    let mut c = Controller::new();
    let entry = fixture.entry();
    let id = entry.id.clone();
    c.catalog.entries.push(entry);
    c.fallback = Policy::load(&serde_json::to_string(&[&id]).unwrap()).unwrap();
    let start = Instant::now();
    let mut snapshot = Snapshot::new(&c, start);
    assert_eq!(
        c.fallback.candidates(&c.catalog, &c.source_id, &c.language),
        [id.as_str()]
    );
    let moved = fixture.root.path().join("moved");
    std::fs::rename(&fixture.model.encoder, &moved).unwrap();
    assert!(!snapshot.needs_refresh(&c, start + Duration::from_millis(100)));
    assert!(snapshot.needs_refresh(&c, start + GGUF_INTERVAL));
    let mut snapshot = Snapshot::new(&c, start + GGUF_INTERVAL);
    assert!(
        c.fallback
            .candidates(&c.catalog, &c.source_id, &c.language)
            .is_empty()
    );
    assert_eq!(c.fallback.order(), [id]);
    assert!(!snapshot.needs_refresh(&c, start + GGUF_INTERVAL * 2));
}
