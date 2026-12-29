use super::*;
use crate::{
    dictation_dictionary::{Dictionary, Rule},
    dictation_output::OutputPipeline,
};
use objc2_foundation::NSBundle;
use std::{
    cell::{OnceCell, RefCell},
    collections::HashMap,
};

pub(super) struct List {
    mode: Retained<NSPopUpButton>,
    search: Retained<NSSearchField>,
    scroll: Retained<NSScrollView>,
    status: Retained<NSTextField>,
    pub(super) add_app: OnceCell<Retained<NSButton>>,
    rows: RefCell<Vec<Rule>>,
    names: RefCell<HashMap<String, String>>,
}

impl List {
    pub(super) fn new(owner: &Delegate, view: &NSView) -> Self {
        let mode = owner.workflow_picker(
            view,
            ["纠错", "常用短语", "批量编辑"],
            "词典编辑方式",
            493.,
            0,
        );
        let search = NSSearchField::initWithFrame(
            NSSearchField::alloc(owner.mtm()),
            rect(0., 458., 410., 26.),
        );
        search.setPlaceholderString(Some(ns_string!("搜索触发词、替换文字、应用名或 Bundle ID")));
        search.setAccessibilityLabel(Some(ns_string!("搜索词典")));
        search.setSendsWholeSearchString(false);
        view.addSubview(&search);
        let status = owner.label(view, "", rect(0., 420., 410., 32.), 12.);
        let scroll =
            NSScrollView::initWithFrame(NSScrollView::alloc(owner.mtm()), rect(0., 0., 410., 416.));
        scroll.setBorderType(NSBorderType::BezelBorder);
        scroll.setHasVerticalScroller(true);
        view.addSubview(&scroll);
        Self {
            mode,
            search,
            scroll,
            status,
            add_app: OnceCell::new(),
            rows: RefCell::new(Vec::new()),
            names: RefCell::new(HashMap::new()),
        }
    }

    pub(super) fn connect(&self, target: &DictionaryPreview) {
        unsafe {
            self.mode.setTarget(Some(target));
            self.mode.setAction(Some(sel!(filterDictionary:)));
            self.search.setTarget(Some(target));
            self.search.setAction(Some(sel!(filterDictionary:)));
        }
    }

    fn scope(&self, rule: &Rule) -> String {
        let Some(id) = rule.bundle_id.as_deref() else {
            return "全局".into();
        };
        let mut names = self.names.borrow_mut();
        names
            .entry(id.to_owned())
            .or_insert_with(|| {
                let name = NSWorkspace::sharedWorkspace()
                    .URLForApplicationWithBundleIdentifier(&NSString::from_str(id))
                    .and_then(|url| NSBundle::bundleWithURL(&url))
                    .and_then(|bundle| {
                        ["CFBundleDisplayName", "CFBundleName"]
                            .into_iter()
                            .find_map(|key| {
                                bundle
                                    .objectForInfoDictionaryKey(&NSString::from_str(key))
                                    .and_then(|value| value.downcast::<NSString>().ok())
                                    .map(|name| name.to_string())
                                    .filter(|name| !name.trim().is_empty())
                            })
                    });
                name.map_or_else(|| id.to_owned(), |name| format!("{name} · {id}"))
            })
            .clone()
    }
}

fn visible(rule: &Rule, query: &str, scope: &str) -> bool {
    [rule.input.as_str(), &rule.output, scope]
        .iter()
        .any(|field| field.to_lowercase().contains(query))
}

fn edit_draft(
    text: &str,
    index: usize,
    expected: &Rule,
    replacement: Rule,
) -> Result<String, String> {
    let mut rules = exchange::parse_editor(text)?;
    if rules.get(index) != Some(expected) {
        return Err("草稿已变化，请重新选择词条。".into());
    }
    rules[index] = replacement;
    Dictionary::compile(&rules)?;
    let updated = if exchange::is_csv_editor(text) {
        exchange::format_csv(&rules)
    } else {
        exchange::format_editor(&rules)
    };
    if exchange::parse_editor(&updated)? != rules {
        return Err("草稿无法保留修改后的词条。".into());
    }
    Ok(updated)
}

pub(super) fn preview(rules: &[Rule], pipeline: &OutputPipeline, sample: &str) -> String {
    let mut seen = vec![false; rules.len()];
    let mut hits = Vec::new();
    let stages = pipeline.process_matches(sample, None, |index| {
        if !seen[index] {
            seen[index] = true;
            let rule = &rules[index];
            let scope = rule.bundle_id.as_deref().unwrap_or("全局");
            let kind = if rule.whole_phrase {
                "常用短语"
            } else {
                "纠错"
            };
            hits.push(format!(
                "{scope} · {kind} · {} → {}",
                rule.input, rule.output
            ));
        }
    });
    let hits = if hits.is_empty() {
        "无".into()
    } else {
        hits.join("\n")
    };
    format!(
        "词典结果\n{}\n\n最终输出\n{}\n\n命中规则\n{hits}",
        stages.after_dictionary,
        stages.final_text()
    )
}

impl DictionaryPreview {
    pub(super) fn refresh_list(&self) {
        self.render_list(false);
    }

    fn render_list(&self, sender_changed_rows: bool) {
        let fields = self.ivars();
        let list = &fields.list;
        let mode = list.mode.indexOfSelectedItem();
        let batch = mode == 2;
        fields
            .rules
            .enclosingScrollView()
            .unwrap()
            .setHidden(!batch);
        list.add_app.get().unwrap().setHidden(!batch);
        list.search.setHidden(batch);
        list.status.setHidden(batch);
        list.scroll.setHidden(batch);
        if batch {
            return;
        }
        let rules = match exchange::parse_editor(&fields.rules.string().to_string()) {
            Ok(rules) => rules,
            Err(error) => {
                list.mode.selectItemAtIndex(2);
                self.refresh_list();
                fields
                    .result
                    .setString(&NSString::from_str(&format!("检查草稿规则：{error}")));
                return;
            }
        };
        let query = list.search.stringValue().to_string().trim().to_lowercase();
        let rows: Vec<_> = rules
            .iter()
            .enumerate()
            .filter(|(_, rule)| rule.whole_phrase == (mode == 1))
            .filter(|(_, rule)| visible(rule, &query, &list.scope(rule)))
            .collect();
        let status = if rows.is_empty() {
            if query.is_empty() {
                "暂无词条，可在批量编辑中添加。".to_owned()
            } else {
                "没有匹配的词条，请更换关键词或清空搜索。".to_owned()
            }
        } else {
            format!("{} 条 · 触发词 → 替换文字", rows.len())
        };
        list.status.setStringValue(&NSString::from_str(&status));
        let width = list.scroll.contentSize().width;
        let height = (rows.len() as f64 * 76.).max(list.scroll.contentSize().height);
        let document =
            NSView::initWithFrame(NSView::alloc(self.mtm()), rect(0., 0., width, height));
        for (row, (index, rule)) in rows.into_iter().enumerate() {
            let y = height - (row + 1) as f64 * 76.;
            let text = format!("{} → {}", rule.input, rule.output);
            let scope = format!(
                "{} · {}",
                if rule.paused {
                    "已暂停"
                } else {
                    "已启用"
                },
                list.scope(rule)
            );
            let split = (width - 122.) / 2.;
            for (value, x, offset, length, size) in [
                (rule.input.as_str(), 10., 40., split, 13.),
                ("→", 10. + split, 40., 22., 13.),
                (&rule.output, 32. + split, 40., split, 13.),
                (&scope, 10., 13., width - 100., 12.),
            ] {
                let label =
                    fields
                        .owner
                        .label(&document, value, rect(x, y + offset, length, 22.), size);
                label.setMaximumNumberOfLines(1);
                label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
                label.setToolTip(Some(&NSString::from_str(value)));
            }
            for (title, offset, toggle) in [
                ("编辑", 38., false),
                (if rule.paused { "恢复" } else { "暂停" }, 5., true),
            ] {
                let button = fields.owner.button(
                    &document,
                    title,
                    sel!(changeDictionaryRule:),
                    width - 84.,
                    y + offset,
                    76.,
                );
                button.setTag((index * 2 + usize::from(toggle)) as isize);
                button.setAccessibilityLabel(Some(&NSString::from_str(&format!(
                    "{title} {text} {scope}"
                ))));
                unsafe { button.setTarget(Some(self)) };
            }
        }
        let previous = list.scroll.documentVisibleRect();
        let offset = if sender_changed_rows {
            list.scroll.documentView().map_or(0., |old| {
                old.frame().size.height - previous.origin.y - previous.size.height
            })
        } else {
            0.
        };
        list.scroll.setDocumentView(Some(&document));
        document.scrollPoint(NSPoint::new(0., height - previous.size.height - offset));
        *list.rows.borrow_mut() = rules;
    }

    pub(super) fn change_rule(&self, sender: &NSButton) {
        let fields = self.ivars();
        let index = sender.tag() as usize / 2;
        let Some(rule) = fields.list.rows.borrow().get(index).cloned() else {
            return;
        };
        let mut next = rule.clone();
        if sender.tag() % 2 == 1 {
            next.paused = !next.paused;
        } else {
            let alert = fields.owner.workflow_alert(
                "编辑词条",
                "作用范围留空表示全局。",
                &["更新草稿", "取消"],
            );
            let view = fields.owner.workflow_view(160.);
            let mut inputs = Vec::new();
            for (i, (label, value)) in [
                ("触发词", rule.input.as_str()),
                ("替换文字", &rule.output),
                (
                    "应用 Bundle ID",
                    rule.bundle_id.as_deref().unwrap_or_default(),
                ),
            ]
            .into_iter()
            .enumerate()
            {
                let y = 108. - i as f64 * 54.;
                fields
                    .owner
                    .label(&view, label, rect(0., y + 25., 410., 20.), 12.);
                let field = NSTextField::initWithFrame(
                    NSTextField::alloc(self.mtm()),
                    rect(0., y, 410., 24.),
                );
                field.setAccessibilityLabel(Some(&NSString::from_str(label)));
                field.setStringValue(&NSString::from_str(value));
                view.addSubview(&field);
                inputs.push(field);
            }
            alert.setAccessoryView(Some(&view));
            if alert.runModal() != NSAlertFirstButtonReturn || fields.owner.ivars().quitting.get() {
                return;
            }
            next.input = inputs[0].stringValue().to_string();
            next.output = inputs[1].stringValue().to_string();
            let id = inputs[2].stringValue().to_string();
            next.bundle_id = (!id.trim().is_empty()).then(|| id.trim().to_owned());
        }
        match edit_draft(&fields.rules.string().to_string(), index, &rule, next) {
            Ok(text) => {
                fields.rules.setString(&NSString::from_str(&text));
                self.render_list(true);
            }
            Err(error) => {
                fields
                    .owner
                    .workflow_alert("无法更新词条", &error, &["关闭"])
                    .runModal();
            }
        }
    }
}

#[cfg(debug_assertions)]
pub(super) fn check_list(preview: &DictionaryPreview) {
    let fields = preview.ivars();
    let list = &fields.list;
    fields.rules.setString(ns_string!(
        "vp → 全局\n[整句]\n签名 → 谢谢\n[com.example.Chat]\nvp → 本地"
    ));
    list.search
        .setStringValue(ns_string!("不存在的测试词条-346002"));
    preview.refresh_list();
    assert!(list.status.stringValue().to_string().contains("没有匹配"));
    list.search.setStringValue(ns_string!("example.chat"));
    preview.refresh_list();
    let toggle = || {
        let document = list.scroll.documentView().unwrap();
        let button = document
            .subviews()
            .iter()
            .find_map(|view| {
                let button = view.downcast::<NSButton>().ok()?;
                (button.tag() == 5).then_some(button)
            })
            .unwrap();
        unsafe { button.performClick(None) };
    };
    toggle();
    let rules = fields.read(Workflows::default()).unwrap().rules;
    assert!(!rules[0].paused && rules[2].paused);
    toggle();
    assert!(!fields.read(Workflows::default()).unwrap().rules[2].paused);
    list.mode.selectItemAtIndex(1);
    list.search.setStringValue(ns_string!("签名"));
    preview.refresh_list();
    assert!(list.status.stringValue().to_string().starts_with("1 条"));
    list.mode.selectItemAtIndex(2);
    preview.refresh_list();
    assert!(!fields.rules.enclosingScrollView().unwrap().isHidden());
    fields.rules.setString(ns_string!("错误的草稿"));
    list.mode.selectItemAtIndex(0);
    preview.refresh_list();
    assert_eq!(list.mode.indexOfSelectedItem(), 2);
    assert_eq!(fields.rules.string().to_string(), "错误的草稿");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dictation_dictionary::parse_rules;

    #[test]
    fn search_keeps_original_indices_across_modes_and_application_names() {
        let rules = parse_rules(
            "vp → VoicePort\n[com.example.Chat]\n[暂停]\n[整句]\n签名 → 谢谢\nvp → 本地",
        )
        .unwrap();
        let filtered = |phrase, query| {
            rules
                .iter()
                .enumerate()
                .filter_map(|(index, rule)| {
                    let scope = if rule.bundle_id.is_some() {
                        "聊天工具 · com.example.Chat"
                    } else {
                        "全局"
                    };
                    (rule.whole_phrase == phrase && visible(rule, query, scope)).then_some(index)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(filtered(false, "vp"), [0, 2]);
        assert_eq!(filtered(false, "voiceport"), [0]);
        assert_eq!(filtered(true, "聊天"), [1]);
        assert_eq!(filtered(false, "example.chat"), [2]);
        assert_eq!(filtered(true, "谢谢"), [1]);
        assert!(filtered(true, "vp").is_empty());
    }

    #[test]
    fn editing_filtered_row_preserves_other_rules_csv_spaces_and_pause() {
        let text = r#"input,output,bundle_id,match
vp,global,,word
签名," 谢谢 ",com.example.Chat,whole_phrase
vp,local,com.example.Chat,word"#;
        let rules = exchange::parse_editor(text).unwrap();
        let mut changed = rules[1].clone();
        changed.paused = true;
        changed.output = " 谢谢，稍后联系 ".into();
        let draft = edit_draft(text, 1, &rules[1], changed.clone()).unwrap();
        assert!(exchange::is_csv_editor(&draft));
        assert_eq!(
            exchange::parse_editor(&draft).unwrap(),
            [rules[0].clone(), changed.clone(), rules[2].clone()]
        );
        assert!(edit_draft(&draft, 1, &rules[1], changed.clone()).is_err());
        let mut resumed = changed.clone();
        resumed.paused = false;
        resumed.bundle_id = None;
        let draft = edit_draft(&draft, 1, &changed, resumed.clone()).unwrap();
        assert_eq!(exchange::parse_editor(&draft).unwrap()[1], resumed);
        resumed.input = "vp".into();
        assert!(
            edit_draft(
                &draft,
                1,
                &exchange::parse_editor(&draft).unwrap()[1],
                resumed
            )
            .is_err()
        );
        assert!(edit_draft("invalid", 1, &rules[1], changed).is_err());
    }

    #[test]
    fn preview_reports_only_winning_matches_after_stop_phrase_and_toggle() {
        let mut draft = Workflows { rules: parse_rules("vp → global\n你好 → short\n你好呀 → long\n[com.example.Chat]\nvp → local\n[整句]\n签名 → vp").unwrap(), ..Default::default() };
        let show = |draft: &Workflows, enabled, sample| {
            let pipeline = draft.output_for_target(
                enabled,
                OutputRules {
                    stop_phrase: Some(StopPhrase::Chinese),
                    ..Default::default()
                },
                Some("com.example.Chat"),
            );
            preview(&draft.rules, &pipeline, sample)
        };
        let words = show(&draft, true, "你好呀 vp vp");
        assert!(words.ends_with(
            "命中规则\n全局 · 纠错 · 你好呀 → long\ncom.example.Chat · 纠错 · vp → local"
        ));
        assert!(
            show(&draft, true, "签名\n听写结束")
                .ends_with("命中规则\ncom.example.Chat · 常用短语 · 签名 → vp")
        );
        assert!(show(&draft, false, "vp").ends_with("命中规则\n无"));
        draft.rules[3].paused = true;
        draft.rules[4].paused = true;
        assert!(show(&draft, true, "vp").ends_with("命中规则\n全局 · 纠错 · vp → global"));
        assert!(show(&draft, true, "签名").ends_with("命中规则\n无"));
        draft.rules[4].paused = false;
        assert!(show(&draft, true, "签名").contains("常用短语 · 签名 → vp"));
    }
}
