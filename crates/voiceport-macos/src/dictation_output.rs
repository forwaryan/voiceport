//! Local, deterministic processing of final dictation text.
use crate::dictation_dictionary::{Dictionary, Rule};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub(crate) struct OutputRules {
    pub(crate) trim_edges: bool,
    pub(crate) normalize_newlines: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) stop_phrase: Option<StopPhrase>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StopPhrase {
    Chinese,
    English,
}

impl StopPhrase {
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::Chinese => "听写结束",
            Self::English => "end dictation",
        }
    }
}

#[derive(Default)]
pub(crate) struct OutputPipeline {
    dictionary: Dictionary,
    rules: OutputRules,
}

pub(crate) struct OutputStages<'a> {
    pub(crate) original: &'a str,
    pub(crate) after_dictionary: Cow<'a, str>,
    pub(crate) expanded: bool,
    formatted: Option<String>,
}

impl OutputStages<'_> {
    pub(crate) fn final_text(&self) -> &str {
        self.formatted.as_deref().unwrap_or(&self.after_dictionary)
    }
}

impl<'a> OutputStages<'a> {
    pub(crate) fn into_final(self) -> Cow<'a, str> {
        self.formatted.map_or(self.after_dictionary, Cow::Owned)
    }
}

impl OutputPipeline {
    pub(crate) fn compile(dictionary: &[Rule], rules: OutputRules) -> Result<Self, String> {
        Self::compile_for_target(dictionary, rules, None)
    }

    pub(crate) fn compile_for_target(
        dictionary: &[Rule],
        rules: OutputRules,
        target: Option<&str>,
    ) -> Result<Self, String> {
        Ok(Self {
            dictionary: Dictionary::compile_for_target(dictionary, target)?,
            rules,
        })
    }

    pub(crate) fn is_identity(&self) -> bool {
        self.dictionary.is_empty() && self.rules == OutputRules::default()
    }

    /// Strip at most one standalone command from the recognition result, before any rewriting.
    pub(crate) fn without_stop_phrase<'a>(&self, raw: &'a str) -> &'a str {
        let Some(phrase) = self.rules.stop_phrase.map(StopPhrase::text) else {
            return raw;
        };
        let end = raw.trim_end().trim_end_matches(['.', '。', '!', '！']);
        let Some((prefix, suffix)) = end.split_at_checked(end.len().saturating_sub(phrase.len()))
        else {
            return raw;
        };
        if !suffix.eq_ignore_ascii_case(phrase) {
            return raw;
        }
        let body = prefix.trim_end();
        if body.is_empty()
            || body.ends_with(['.', '。', '!', '！', '?', '？'])
            || prefix[body.len()..].contains(['\r', '\n'])
        {
            body
        } else {
            raw
        }
    }

    // Keep the raw ASR in Completion. Only allocate a local body when the tail changed.
    pub(crate) fn prepare_text<E>(
        &self,
        raw: &str,
        process: impl FnOnce(&str) -> Option<Result<String, E>>,
    ) -> Option<Result<String, E>> {
        let body = self.without_stop_phrase(raw);
        // A literal snippet needs no cloud processing. Keep the raw ASR in Completion.
        if self.dictionary.expand(body).is_some() {
            return None;
        }
        if !body.trim().is_empty()
            && let Some(result) = process(body)
        {
            return Some(result);
        }
        (body != raw).then(|| Ok(body.to_owned()))
    }

    pub(crate) fn process_final<'a>(&self, original: &'a str) -> OutputStages<'a> {
        self.process_completion(original, None)
    }

    pub(crate) fn process_completion<'a>(
        &self,
        original: &'a str,
        processed: Option<&'a str>,
    ) -> OutputStages<'a> {
        self.process_matches(original, processed, |_| {})
    }

    pub(crate) fn process_matches<'a>(
        &self,
        original: &'a str,
        processed: Option<&'a str>,
        mut matched: impl FnMut(usize),
    ) -> OutputStages<'a> {
        let body = self.without_stop_phrase(original);
        if let Some((index, snippet)) = self.dictionary.expand_match(body) {
            matched(index);
            return OutputStages {
                original,
                after_dictionary: Cow::Owned(snippet.to_owned()),
                expanded: true,
                formatted: None,
            };
        }
        // Cloud output may be shortened or rephrased. Only the ASR body can trigger a snippet.
        let mut stages = self.process_words(processed.unwrap_or(body), matched);
        stages.original = original;
        stages
    }

    #[cfg(test)]
    pub(crate) fn process<'a>(&self, original: &'a str) -> OutputStages<'a> {
        self.process_words(original, |_| {})
    }

    fn process_words<'a>(&self, original: &'a str, matched: impl FnMut(usize)) -> OutputStages<'a> {
        let after_dictionary = self.dictionary.apply_matches(original, matched);
        let trimmed = if self.rules.trim_edges {
            after_dictionary.trim()
        } else {
            &after_dictionary
        };
        let formatted = if self.rules.normalize_newlines && trimmed.contains('\r') {
            Some(trimmed.replace("\r\n", "\n").replace('\r', "\n"))
        } else if trimmed.len() != after_dictionary.len() {
            Some(trimmed.to_owned())
        } else {
            None
        };
        OutputStages {
            original,
            after_dictionary,
            expanded: false,
            formatted,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn stop_phrase_requires_an_explicit_choice_and_a_sentence_boundary() {
        use super::{OutputPipeline, OutputRules, StopPhrase};
        let raw = "  明天见。听写结束！  ";
        let old: OutputRules = serde_json::from_str(r#"{"trim_edges":true}"#).unwrap();
        assert_eq!(old.stop_phrase, None);
        assert_eq!(OutputPipeline::default().without_stop_phrase(raw), raw);
        let rules = OutputRules {
            stop_phrase: Some(StopPhrase::Chinese),
            ..Default::default()
        };
        let saved = serde_json::to_string(&rules).unwrap();
        let pipeline = OutputPipeline::compile(&[], serde_json::from_str(&saved).unwrap()).unwrap();
        assert!(!pipeline.is_identity());
        assert_eq!(pipeline.without_stop_phrase(raw), "  明天见。");
        assert_eq!(pipeline.without_stop_phrase("正文🙂\r\n听写结束"), "正文🙂");
        assert_eq!(pipeline.without_stop_phrase("  听写结束。 "), "");
        assert_eq!(
            pipeline.without_stop_phrase("听写结束。听写结束。"),
            "听写结束。"
        );
        for text in [
            "等待听写结束。",
            "即将 听写结束",
            "他说，听写结束",
            "「听写结束」",
            "听写结束后再说",
            "正文。听写结束🙂",
        ] {
            assert_eq!(pipeline.without_stop_phrase(text), text);
        }
    }

    #[test]
    fn whole_phrase_preserves_literal_output_and_requires_the_full_recognition() {
        use super::{OutputPipeline, OutputRules, StopPhrase};
        let mut rules = crate::dictation_dictionary::parse_rules(
            "[整句]\n评审清单 → vp → 复核\nvp → VoicePort",
        )
        .unwrap();
        rules[0].output = "  vp → 复核  ".into();
        let pipeline = OutputPipeline::compile(
            &rules,
            OutputRules {
                trim_edges: true,
                normalize_newlines: true,
                stop_phrase: Some(StopPhrase::Chinese),
            },
        )
        .unwrap();
        for raw in ["评审清单", "评审清单\n听写结束。"] {
            let stages = pipeline.process_final(raw);
            assert_eq!(stages.original, raw);
            assert_eq!(stages.after_dictionary, "  vp → 复核  ");
            assert_eq!(stages.final_text(), "  vp → 复核  ");
            assert!(
                pipeline
                    .prepare_text::<()>(raw, |_| panic!("unexpected cloud request"))
                    .is_none()
            );
        }
        for raw in [
            "清单",
            "评审清单。",
            "请发评审清单",
            "评审清单发我",
            "评审清单，评审清单",
            "评审清单\n再说一遍",
        ] {
            assert_eq!(pipeline.process_final(raw).final_text(), raw);
        }
        assert_eq!(
            pipeline.process_final(" 评审清单 ").final_text(),
            "评审清单"
        );
        assert_eq!(
            pipeline
                .process_completion("请发评审清单", Some("评审清单"))
                .final_text(),
            "评审清单"
        );
        assert_eq!(pipeline.process_final("vp").final_text(), "VoicePort");
    }

    #[test]
    fn stop_phrase_matches_english_without_reprocessing_dictionary_output() {
        use super::{OutputPipeline, OutputRules, StopPhrase};
        let rules = OutputRules {
            stop_phrase: Some(StopPhrase::English),
            ..Default::default()
        };
        let dictionary = crate::dictation_dictionary::parse_rules("vp → end dictation").unwrap();
        let pipeline = OutputPipeline::compile(&dictionary, rules).unwrap();
        assert_eq!(pipeline.without_stop_phrase(" END DICTATION! "), "");
        assert_eq!(pipeline.without_stop_phrase("end dictation"), "");
        assert_eq!(
            pipeline.without_stop_phrase("end dictation. END DICTATION!"),
            "end dictation."
        );
        let stages = pipeline.process_final("vp. END DICTATION!");
        assert_eq!(stages.original, "vp. END DICTATION!");
        assert_eq!(stages.final_text(), "end dictation.");
        for text in [
            "We will end dictation.",
            "weekend dictation",
            "end dictation?",
            "你。听写结束",
        ] {
            assert_eq!(pipeline.without_stop_phrase(text), text);
        }
    }

    #[test]
    fn dictation_output_preserves_default_bytes_and_applies_rules_independently() {
        use super::{OutputPipeline, OutputRules};
        use std::borrow::Cow;

        let input = "\u{3000}e\u{301}\r\n👩🏽‍💻\r🙂  \n";
        let identity = OutputPipeline::default();
        assert!(identity.is_identity());
        assert!(
            matches!(identity.process(input).into_final(), Cow::Borrowed(text) if text == input)
        );
        for (rules, expected) in [
            (
                OutputRules {
                    trim_edges: true,
                    ..Default::default()
                },
                "e\u{301}\r\n👩🏽‍💻\r🙂",
            ),
            (
                OutputRules {
                    normalize_newlines: true,
                    ..Default::default()
                },
                "\u{3000}e\u{301}\n👩🏽‍💻\n🙂  \n",
            ),
        ] {
            let pipeline = OutputPipeline::compile(&[], rules).unwrap();
            assert!(!pipeline.is_identity());
            let stages = pipeline.process(input);
            assert_eq!(stages.original, input);
            assert_eq!(stages.after_dictionary, input);
            assert_eq!(stages.final_text(), expected);
            assert_eq!(stages.into_final(), expected);
        }
    }

    #[test]
    fn dictation_output_exposes_dictionary_result_before_formatting() {
        use super::{OutputPipeline, OutputRules};
        use crate::dictation_dictionary::parse_rules;

        let dictionary = parse_rules("vp → VoicePort").unwrap();
        let pipeline = OutputPipeline::compile(
            &dictionary,
            OutputRules {
                trim_edges: true,
                normalize_newlines: true,
                ..Default::default()
            },
        )
        .unwrap();
        let stages = pipeline.process(" vp\r\n🙂 ");
        assert_eq!(stages.original, " vp\r\n🙂 ");
        assert_eq!(stages.after_dictionary, " VoicePort\r\n🙂 ");
        assert_eq!(stages.final_text(), "VoicePort\n🙂");
        assert_eq!(pipeline.process("\r\n \t\u{3000}").final_text(), "");
    }
}
