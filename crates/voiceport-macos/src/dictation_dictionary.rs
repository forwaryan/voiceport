//! Deterministic local substitutions for final dictation and the settings preview.
use crate::{delivery::model::automatic, dictation_app_rules::valid_bundle_id};
use objc2_foundation::NSString;
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};
use unicode_segmentation::UnicodeSegmentation;

pub(crate) const RULE_LIMIT: usize = 256;
const TERM_LIMIT: usize = 128;
const EXPANSION_LIMIT: usize = 512;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct Rule {
    pub(crate) input: String,
    pub(crate) output: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) bundle_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) whole_phrase: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) paused: bool,
}

pub(crate) fn parse_rules(text: &str) -> Result<Vec<Rule>, String> {
    let mut rules = Vec::new();
    let mut bundle_id = None;
    let mut whole_phrase = false;
    let mut paused = false;
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line == "[暂停]" && !paused && !whole_phrase {
            paused = true;
            continue;
        }
        if line == "[整句]" && !whole_phrase {
            whole_phrase = true;
            continue;
        }
        if let Some(id) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
            && !id.contains('→')
        {
            if whole_phrase || paused {
                return Err("[暂停] 或 [整句] 后须紧接一条规则。".into());
            }
            bundle_id = match id {
                "全局" => None,
                id if valid_bundle_id(id) => Some(id.to_owned()),
                _ => return Err(format!("第 {} 行的应用 Bundle ID 无效。", index + 1)),
            };
            continue;
        }
        let (input, output) = line
            .split_once('→')
            .ok_or_else(|| format!("第 {} 行需要用 → 分隔原词与新文字。", index + 1))?;
        rules.push(Rule {
            input: input.trim().into(),
            output: output.trim().into(),
            bundle_id: bundle_id.clone(),
            whole_phrase,
            paused,
        });
        paused = false;
        whole_phrase = false;
    }
    if whole_phrase || paused {
        return Err("[暂停] 或 [整句] 后须紧接一条规则。".into());
    }
    Dictionary::compile(&rules)?;
    Ok(rules)
}

pub(crate) fn format_rules(rules: &[Rule]) -> String {
    let mut lines = Vec::new();
    let mut scope = None;
    for rule in rules {
        if scope != rule.bundle_id.as_deref() {
            scope = rule.bundle_id.as_deref();
            lines.push(format!("[{}]", scope.unwrap_or("全局")));
        }
        if rule.paused {
            lines.push("[暂停]".into());
        }
        if rule.whole_phrase {
            lines.push("[整句]".into());
        }
        lines.push(format!("{} → {}", rule.input, rule.output));
    }
    lines.join("\n")
}

impl Rule {
    pub(crate) fn key(&self) -> (Option<&str>, Vec<String>) {
        let parts = self
            .input
            .graphemes(true)
            .map(|part| canonical(part).into_owned())
            .collect();
        (self.bundle_id.as_deref(), parts)
    }
}

#[derive(Default)]
pub(crate) struct Dictionary(Node);

#[derive(Default)]
struct Node {
    edges: HashMap<String, Node>,
    replacement: Option<Replacement>,
}

enum Replacement {
    Word(usize, String),
    WholePhrase(usize, String),
}

fn canonical(grapheme: &str) -> Cow<'_, str> {
    if grapheme.is_ascii() {
        Cow::Borrowed(grapheme)
    } else {
        Cow::Owned(
            NSString::from_str(grapheme)
                .precomposedStringWithCanonicalMapping()
                .to_string(),
        )
    }
}

impl Dictionary {
    pub(crate) fn compile(rules: &[Rule]) -> Result<Self, String> {
        Self::compile_for_target(rules, None)
    }

    pub(crate) fn compile_for_target(rules: &[Rule], target: Option<&str>) -> Result<Self, String> {
        if rules.len() > RULE_LIMIT {
            return Err(format!("词典最多可保存 {RULE_LIMIT} 条规则。"));
        }
        let mut dictionary = Self::default();
        let mut seen = HashSet::new();
        for (index, rule) in rules.iter().enumerate() {
            if rule.input.trim().is_empty()
                || rule.output.trim().is_empty()
                || rule.input.contains('→')
                || rule.input.chars().any(char::is_control)
                || rule.output.chars().any(char::is_control)
                || rule.input.chars().take(TERM_LIMIT + 1).count() > TERM_LIMIT
                || rule.output.chars().take(EXPANSION_LIMIT + 1).count() > EXPANSION_LIMIT
            {
                return Err(format!("第 {} 条规则为空、过长或包含控制字符。", index + 1));
            }
            // The protected draft route sends the exact bytes. Check both fields
            // before a snippet can reach any transport, including a saved rule.
            if rule.whole_phrase
                && (automatic(&rule.input) != rule.input || automatic(&rule.output) != rule.output)
            {
                return Err(format!(
                    "第 {} 条整句规则不能包含换行或控制字符。",
                    index + 1
                ));
            }
            let (scope, parts) = rule.key();
            if scope.is_some_and(|id| !valid_bundle_id(id)) {
                return Err(format!("第 {} 条规则的应用 Bundle ID 无效。", index + 1));
            }
            if !seen.insert((scope, parts)) {
                return Err(format!("第 {} 条规则与同组的原词重复。", index + 1));
            }
            if rule.paused || scope.is_some() && scope != target {
                continue;
            }
            let mut node = &mut dictionary.0;
            for grapheme in rule.input.graphemes(true) {
                node = node
                    .edges
                    .entry(canonical(grapheme).into_owned())
                    .or_default();
            }
            // An exact local match wins regardless of the saved row order.
            if scope.is_some() || node.replacement.is_none() {
                node.replacement = Some(if rule.whole_phrase {
                    Replacement::WholePhrase(index, rule.output.clone())
                } else {
                    Replacement::Word(index, rule.output.clone())
                });
            }
        }
        Ok(dictionary)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.edges.is_empty()
    }

    pub(crate) fn expand(&self, body: &str) -> Option<&str> {
        self.expand_match(body).map(|(_, output)| output)
    }

    pub(crate) fn expand_match(&self, body: &str) -> Option<(usize, &str)> {
        let mut node = &self.0;
        for grapheme in body.graphemes(true) {
            node = node.edges.get(canonical(grapheme).as_ref())?;
        }
        match &node.replacement {
            Some(Replacement::WholePhrase(index, output)) => Some((*index, output)),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn apply<'a>(&self, original: &'a str) -> Cow<'a, str> {
        self.apply_matches(original, |_| {})
    }

    pub(crate) fn apply_matches<'a>(
        &self,
        original: &'a str,
        mut matched: impl FnMut(usize),
    ) -> Cow<'a, str> {
        if self.is_empty() || original.is_empty() {
            return Cow::Borrowed(original);
        }
        let boundaries: HashSet<_> = original
            .split_word_bound_indices()
            .map(|(at, _)| at)
            .collect();
        let parts: Vec<_> = original
            .grapheme_indices(true)
            .map(|(offset, grapheme)| (offset, canonical(grapheme), boundaries.contains(&offset)))
            .collect();
        let mut result = String::new();
        let mut copied = 0;
        let mut start = 0;
        while start < parts.len() {
            if !parts[start].2 {
                start += 1;
                continue;
            }
            let mut best = None;
            let mut node = &self.0;
            for (end, (_, grapheme, _)) in parts.iter().enumerate().skip(start) {
                let Some(next) = node.edges.get(grapheme.as_ref()) else {
                    break;
                };
                node = next;
                if let Some(Replacement::Word(index, replacement)) = &node.replacement
                    && parts.get(end + 1).is_none_or(|part| part.2)
                {
                    best = Some((end + 1, *index, replacement));
                }
            }
            if let Some((end, index, replacement)) = best {
                matched(index);
                result.push_str(&original[copied..parts[start].0]);
                result.push_str(replacement);
                copied = parts.get(end).map_or(original.len(), |part| part.0);
                start = end;
            } else {
                start += 1;
            }
        }
        if copied == 0 {
            return Cow::Borrowed(original);
        }
        result.push_str(&original[copied..]);
        Cow::Owned(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dictionary(rules: &str) -> Dictionary {
        Dictionary::compile(&parse_rules(rules).unwrap()).unwrap()
    }

    #[test]
    fn whole_phrase_is_explicit_and_scoped_without_changing_old_rules() {
        let mut rules = parse_rules(
            "[整句]\n评审清单 → 全局\n清单 → 列表\n[com.example.Editor]\n[整句]\n评审清单 → 本地",
        )
        .unwrap();
        for _ in 0..2 {
            let local = Dictionary::compile_for_target(&rules, Some("com.example.Editor")).unwrap();
            assert_eq!(local.expand("评审清单"), Some("本地"));
            assert_eq!(
                Dictionary::compile(&rules).unwrap().expand("评审清单"),
                Some("全局")
            );
            assert_eq!(local.apply("请发评审清单"), "请发评审列表");
            assert_eq!(parse_rules(&format_rules(&rules)).unwrap(), rules);
            rules.reverse();
        }
        let legacy: Rule = serde_json::from_str(r#"{"input":"签名","output":"谢谢"}"#).unwrap();
        assert!(!legacy.whole_phrase);
        assert_eq!(
            Dictionary::compile(&[legacy]).unwrap().apply("加签名"),
            "加谢谢"
        );
        for bad in [
            "[整句]",
            "[整句]\n[全局]\na → b",
            "[整句]\n[整句]\na → b",
            "a → b\n[整句]\na → c",
        ] {
            assert!(parse_rules(bad).is_err());
        }
    }

    #[test]
    fn whole_phrase_rejects_unsafe_terminal_text_on_every_rule_boundary() {
        for ch in [
            '\r', '\n', '\t', '\0', '\x1b', '\u{85}', '\u{2028}', '\u{2029}', '\u{202e}',
        ] {
            for (input, output) in [
                ("口令".to_owned(), format!("检查{ch}回归")),
                (format!("口{ch}令"), "检查".to_owned()),
            ] {
                let rule = Rule {
                    input,
                    output,
                    bundle_id: None,
                    whole_phrase: true,
                    paused: false,
                };
                assert!(Dictionary::compile(&[rule]).is_err());
            }
        }
        assert!(parse_rules("[整句]\n口令 → 检查\u{2028}回归").is_err());
    }

    #[test]
    fn scoped_dictionary_preserves_longest_match_and_uses_local_ties_in_either_order() {
        let mut rules = parse_rules("café → global\n你好呀 → longer\n[com.example.Chat]\ncafe\u{301} → local\n你好 → shorter\n[全局]\nvp → VoicePort").unwrap();
        for _ in 0..2 {
            let local = Dictionary::compile_for_target(&rules, Some("com.example.Chat")).unwrap();
            assert_eq!(
                local.apply("café 你好呀 你好 vp"),
                "local longer shorter VoicePort"
            );
            let global = Dictionary::compile(&rules).unwrap();
            assert_eq!(
                global.apply("café 你好呀 你好 vp"),
                "global longer 你好 VoicePort"
            );
            assert_eq!(parse_rules(&format_rules(&rules)).unwrap(), rules);
            rules.reverse();
        }
        assert!(parse_rules("[com.example.Chat]\ncafé → a\ncafe\u{301} → b").is_err());
        assert!(parse_rules("[bad id]\nvp → a").is_err());
        assert!(parse_rules("[]\nvp → a").is_err());
        assert_eq!(parse_rules("[原词 → 新词]").unwrap()[0].output, "新词]");
    }

    #[test]
    fn dictionary_uses_canonical_graphemes_and_preserves_unmatched_bytes() {
        let d = dictionary("café → Café™\n👩🏽‍💻 → 开发\n👍 → 好");
        let original = "cafe\u{301} 👩🏽‍💻 👍🏽 👍 e\u{301}";
        assert_eq!(d.apply(original), "Café™ 开发 👍🏽 好 e\u{301}");
        assert!(matches!(d.apply("☕ e\u{301}"), Cow::Borrowed(_)));
        assert!(parse_rules("cafe\u{301} → first\ncafé → second").is_err());
    }

    #[test]
    fn dictionary_respects_words_and_concatenated_chinese_english() {
        let d = dictionary("app → App\n北经 → 北京\nVoice Port → VoicePort\nλ → lambda");
        assert_eq!(
            d.apply("在北经用app和Voice Port。apple my_app app2 app.example app’s αλ λ (app)!"),
            "在北京用App和VoicePort。apple my_app app2 app.example app’s αλ lambda (App)!"
        );
    }

    #[test]
    fn dictionary_takes_longest_match_and_never_reprocesses_output() {
        let d = dictionary("你好 → 哈喽\n你好呀 → 欢迎\n欢迎 → 再见\n签名 → 谢谢，稍后跟进");
        assert_eq!(d.apply("你好呀！你好！签名"), "欢迎！哈喽！谢谢，稍后跟进");
        let rules = parse_rules("签名 → 谢谢 → 下一步\n\nvp → VoicePort").unwrap();
        assert_eq!(parse_rules(&format_rules(&rules)).unwrap(), rules);
        assert!(parse_rules("→ missing").is_err());
        assert!(parse_rules("empty →").is_err());
    }
}
