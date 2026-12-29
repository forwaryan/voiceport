use crate::{
    dictation_app_rules::valid_bundle_id,
    dictation_dictionary::{Rule, parse_rules},
};

/// Build a new dictionary only after the user confirms an application correction.
pub(crate) fn add_correction(
    rules: &[Rule],
    target: Option<&str>,
    original: &str,
    replacement: &str,
) -> Result<Vec<Rule>, String> {
    let target = target
        .filter(|id| valid_bundle_id(id))
        .ok_or("无法确认原目标应用，未保存词条。")?;
    let input = original.trim();
    let output = replacement.trim();
    if input.contains("⇒")
        || input.contains("→")
        || input.chars().any(char::is_control)
        || output.chars().any(char::is_control)
    {
        return Err("原词不能含规则分隔符，词条不能含控制字符。".into());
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
    Ok(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn correction_is_scoped_to_the_next_pipeline_for_the_original_application() {
        let target = Some("com.example.Mail");
        let mut workflows = crate::dictation_workflows::Workflows {
            rules: parse_rules("北经 → 背景\n[com.example.Chat]\n北经 → 北京市").unwrap(),
            dictionary_enabled: true,
            ..Default::default()
        };
        let previous = workflows.output_for_target(true, Default::default(), target);
        workflows.rules = add_correction(&workflows.rules, target, "北经", "北京").unwrap();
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
            assert!(add_correction(&rules, app, "北经", "北京").is_err());
        }
        for (input, output) in [
            ("cafe\u{301}", "茶"),
            ("原词", "原词"),
            ("词", " "),
            ("词", "改\n词"),
        ] {
            assert!(add_correction(&rules, target, input, output).is_err());
        }
        assert_eq!(
            rules,
            parse_rules("[com.example.Mail]\ncafé → coffee").unwrap()
        );
    }
}
