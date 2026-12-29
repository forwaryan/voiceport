use crate::{
    dictation_app_rules::valid_bundle_id,
    dictation_dictionary::{Rule, parse_rules},
};
use unicode_segmentation::UnicodeSegmentation;

/// AppKit selections use UTF-16 offsets. Only accept complete graphemes.
pub(crate) fn selected_word(text: &str, start: usize, length: usize) -> Result<String, String> {
    let error = "请在正文中选中完整的原词。";
    let end = start.checked_add(length).ok_or(error)?;
    let mut position = 0;
    let mut offset = 0;
    let mut first = None;
    for part in text.graphemes(true) {
        if position == start {
            first = Some(offset);
        }
        position += part.encode_utf16().count();
        offset += part.len();
        if position == end {
            let word = text[first.ok_or(error)?..offset].trim();
            if word.is_empty() || word.chars().count() > 128 || word.chars().any(char::is_control) {
                return Err("请选择 1–128 个字符的单行原词。".into());
            }
            return Ok(word.to_owned());
        }
        if position > end {
            break;
        }
    }
    Err(error.into())
}

/// A dismissed dialog has no candidate to commit.
pub(crate) fn add_correction(
    rules: &[Rule],
    target: Option<&str>,
    original: &str,
    replacement: Option<&str>,
) -> Result<Option<Vec<Rule>>, String> {
    let Some(replacement) = replacement else {
        return Ok(None);
    };
    let target = target
        .filter(|id| valid_bundle_id(id))
        .ok_or("无法确认原目标应用，未保存词条。")?;
    let input = original.trim();
    let output = replacement.trim();
    if input.contains("→")
        || input.chars().any(char::is_control)
        || output.chars().any(char::is_control)
    {
        return Err("原词不能含规则分隔符，词条不能含控制字符。".into());
    }
    if output != replacement {
        return Err("请去掉改词两端的空白。".into());
    }
    if input == output {
        return Err("请输入与原词不同的改词。".into());
    }
    let mut parsed = parse_rules(&format!("[{target}]\n{input} → {output}"))?;
    let correction = parsed.pop().ok_or("无法读取纠错词条。")?;
    if !parsed.is_empty()
        || correction.input != input
        || correction.output != output
        || correction.bundle_id.as_deref() != Some(target)
    {
        return Err("请只输入一条纠错规则。".into());
    }
    if rules.iter().any(|rule| rule.key() == correction.key()) {
        return Err("该应用已有相同原词的词条或整句规则，请在个人词典中修改。".into());
    }
    let mut candidate = rules.to_vec();
    candidate.push(correction);
    crate::dictation_dictionary::Dictionary::compile(&candidate)?;
    Ok(Some(candidate))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_produces_no_dictionary_to_save() {
        let rules = parse_rules("北经 → 背景").unwrap();
        assert_eq!(
            add_correction(&rules, Some("com.example.Mail"), "北经", None).unwrap(),
            None
        );
    }

    #[test]
    fn selection_uses_utf16_without_splitting_graphemes() {
        let text = "😀北经e\u{301}";
        assert_eq!(selected_word(text, 2, 2).unwrap(), "北经");
        for (start, length) in [(0, 0), (1, 1), (4, 1), (3, 99), (usize::MAX, 1)] {
            assert!(selected_word(text, start, length).is_err());
        }
    }

    #[test]
    fn correction_is_scoped_to_the_next_pipeline_for_the_original_application() {
        let target = Some("com.example.Mail");
        let mut workflows = crate::dictation_workflows::Workflows {
            rules: parse_rules("北经 → 背景\n[com.example.Chat]\n北经 → 北京市").unwrap(),
            dictionary_enabled: true,
            ..Default::default()
        };
        let previous = workflows.output_for_target(true, Default::default(), target);
        workflows.rules = add_correction(&workflows.rules, target, "北经", Some("北京"))
            .unwrap()
            .unwrap();
        assert_eq!(previous.process("北经").final_text(), "背景");
        for (app, expected) in [
            (target, "北京"),
            (Some("com.example.Chat"), "北京市"),
            (None, "背景"),
        ] {
            let next = workflows.output_for_target(true, Default::default(), app);
            assert_eq!(next.process("北经").final_text(), expected);
        }
        assert_eq!(
            workflows
                .output_for_target(false, Default::default(), target)
                .process("北经")
                .final_text(),
            "北经"
        );
    }

    #[test]
    fn correction_rejects_missing_identity_invalid_terms_and_same_group_conflicts() {
        let target = Some("com.example.Mail");
        let rules = parse_rules("[com.example.Mail]\ncafé → coffee").unwrap();
        for app in [None, Some(""), Some("bad id")] {
            assert!(add_correction(&rules, app, "北经", Some("北京")).is_err());
        }
        for (input, output) in [
            ("cafe\u{301}", "茶"),
            ("原词", "原词"),
            ("词", " "),
            ("词", "改\n词"),
        ] {
            assert!(add_correction(&rules, target, input, Some(output)).is_err());
        }
        assert_eq!(
            rules,
            parse_rules("[com.example.Mail]\ncafé → coffee").unwrap()
        );
    }
}
