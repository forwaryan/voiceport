//! Manual backup order. Only built-in local model IDs can enter the saved list.
use crate::{
    local_models::{Catalog, SessionSource},
    model_library::ALL_MODELS,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Policy {
    order: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Ready,
    Primary,
    Incompatible,
    Unavailable,
}

#[derive(Clone, Copy)]
pub(crate) enum Edit {
    Add,
    Remove,
    Up,
    Down,
}

impl Policy {
    pub(crate) fn load(saved: &str) -> Option<Self> {
        let order: Vec<String> = serde_json::from_str(saved).ok()?;
        for (index, id) in order.iter().enumerate() {
            if !ALL_MODELS.iter().any(|model| model.id == id) || order[..index].contains(id) {
                return None;
            }
        }
        Some(Self { order })
    }

    pub(crate) fn encode(&self) -> String {
        serde_json::to_string(&self.order).expect("a list of strings is serializable")
    }

    pub(crate) fn order(&self) -> &[String] {
        &self.order
    }

    pub(crate) fn status(catalog: &Catalog, id: &str, primary: &str, language: &str) -> Status {
        if id == primary {
            return Status::Primary;
        }
        let Some(definition) = ALL_MODELS.iter().find(|model| model.id == id) else {
            return Status::Unavailable;
        };
        if !definition.kind.supports_language(language) {
            return Status::Incompatible;
        }
        match catalog.snapshot(id) {
            Ok(SessionSource::Local(model)) if model.kind == definition.kind => Status::Ready,
            _ => Status::Unavailable,
        }
    }

    /// Resolve against the caller's actual source and language, including per-app overrides.
    pub(crate) fn candidates(
        &self,
        catalog: &Catalog,
        primary: &str,
        language: &str,
    ) -> Vec<String> {
        self.order
            .iter()
            .filter(|id| Self::status(catalog, id, primary, language) == Status::Ready)
            .cloned()
            .collect()
    }

    pub(crate) fn edit(&mut self, id: &str, action: Edit, status: Status) -> bool {
        let index = self.order.iter().position(|entry| entry == id);
        match (action, index) {
            (Edit::Add, None) if status == Status::Ready => self.order.push(id.into()),
            (Edit::Remove, Some(i)) => {
                self.order.remove(i);
            }
            (Edit::Up, Some(i)) if i > 0 => self.order.swap(i, i - 1),
            (Edit::Down, Some(i)) if i + 1 < self.order.len() => self.order.swap(i, i + 1),
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_models::{
        CHATGPT, Entry, Model, PARAFORMER, SENSEVOICE, WHISPER, local_entry,
    };

    fn catalog() -> Catalog {
        let mut catalog = Catalog::pending(CHATGPT);
        for definition in ALL_MODELS
            .iter()
            .filter(|m| [PARAFORMER, WHISPER, SENSEVOICE].contains(&m.id))
        {
            catalog.entries.push(local_entry(
                definition.id,
                Model {
                    managed: false,
                    kind: definition.kind,
                    directory: Default::default(),
                    runtime: Default::default(),
                    encoder: Default::default(),
                    decoder: Default::default(),
                    joiner: None,
                    tokens: Default::default(),
                },
            ));
        }
        catalog
    }

    #[test]
    fn defaults_and_malformed_preferences_never_select_a_source() {
        assert!(
            Policy::default()
                .candidates(&catalog(), CHATGPT, "zh")
                .is_empty()
        );
        for saved in [
            "null",
            "{}",
            "[1]",
            "[\"chatgpt\"]",
            "[\"plugin:cloud\"]",
            "[\"orca:unknown\"]",
        ] {
            assert!(Policy::load(saved).is_none());
        }
        assert!(Policy::load(&serde_json::to_string(&[WHISPER, WHISPER]).unwrap()).is_none());
    }

    #[test]
    fn order_round_trips_and_filters_without_losing_positions() {
        let mut policy = Policy::default();
        let mut catalog = catalog();
        for id in [PARAFORMER, WHISPER, SENSEVOICE] {
            assert!(policy.edit(id, Edit::Add, Policy::status(&catalog, id, CHATGPT, "zh")));
        }
        assert!(!policy.edit(WHISPER, Edit::Add, Status::Ready));
        assert!(!policy.edit(PARAFORMER, Edit::Up, Status::Ready));
        assert!(policy.edit(WHISPER, Edit::Up, Status::Ready));
        assert!(policy.edit(PARAFORMER, Edit::Down, Status::Ready));
        assert!(!policy.edit(PARAFORMER, Edit::Down, Status::Ready));
        let mut restored = Policy::load(&policy.encode()).unwrap();
        assert_eq!(
            restored.candidates(&catalog, CHATGPT, ""),
            [WHISPER, SENSEVOICE, PARAFORMER]
        );
        assert_eq!(
            restored.candidates(&catalog, WHISPER, "zh"),
            [SENSEVOICE, PARAFORMER]
        );
        assert_eq!(restored.candidates(&catalog, CHATGPT, "yue"), [SENSEVOICE]);
        let entry = catalog
            .entries
            .iter_mut()
            .find(|e| e.id == SENSEVOICE)
            .unwrap();
        let available = entry.source.clone();
        entry.source = Err("unavailable".into());
        assert!(restored.candidates(&catalog, CHATGPT, "yue").is_empty());
        catalog
            .entries
            .iter_mut()
            .find(|e| e.id == SENSEVOICE)
            .unwrap()
            .source = available;
        assert_eq!(
            restored.candidates(&catalog, CHATGPT, "zh"),
            [WHISPER, SENSEVOICE, PARAFORMER]
        );
        assert!(restored.edit(WHISPER, Edit::Remove, Status::Incompatible));
        assert_eq!(restored.order(), [SENSEVOICE, PARAFORMER]);
    }

    #[test]
    fn adding_requires_a_compatible_available_local_model() {
        let mut policy = Policy::default();
        let mut catalog = catalog();
        catalog.entries.retain(|entry| entry.id != WHISPER);
        catalog.entries.push(Entry {
            id: WHISPER.into(),
            title: String::new(),
            detail: String::new(),
            source: Ok(SessionSource::ChatGpt),
        });
        for (id, primary, language) in [
            (WHISPER, CHATGPT, "zh"),
            (PARAFORMER, PARAFORMER, "zh"),
            (PARAFORMER, CHATGPT, "ja"),
            (CHATGPT, PARAFORMER, "zh"),
        ] {
            assert!(!policy.edit(
                id,
                Edit::Add,
                Policy::status(&catalog, id, primary, language)
            ));
        }
        assert!(policy.order().is_empty());
    }
}
