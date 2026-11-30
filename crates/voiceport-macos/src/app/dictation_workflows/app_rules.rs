use super::*;
use crate::{
    controller::FailedAppRule,
    dictation_app_rules::{AppRuleSelection, AppRules, MAX_RULES, RuleRow, valid_bundle_id},
};
use objc2::{Message, runtime::Sel};

struct EditorState {
    owner: Retained<Delegate>,
    rows: RefCell<Vec<RuleRow>>,
    selected: Cell<usize>,
    view: Retained<NSView>,
    form: Retained<NSView>,
    enabled: Retained<NSButton>,
    list: Retained<NSPopUpButton>,
    id: Retained<NSTextField>,
    scene: Retained<NSPopUpButton>,
    missing_scene: RefCell<Option<String>>,
    scope: Retained<NSPopUpButton>,
    feedback: Retained<NSTextField>,
    add: OnceCell<Retained<NSButton>>,
    remove: OnceCell<Retained<NSButton>>,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = EditorState]
    struct Editor;
    unsafe impl NSObjectProtocol for Editor {}
    impl Editor {
        #[unsafe(method(selectAppRule:))]
        fn select_row(&self, sender: &NSPopUpButton) {
            self.store_row();
            self.display_row(sender.indexOfSelectedItem() as usize, None);
        }

        #[unsafe(method(previewAppRule:))]
        fn preview_row(&self, _sender: &NSPopUpButton) { self.preview(); }

        #[unsafe(method(addAppRule:))]
        fn add_row(&self, _sender: &NSButton) {
            self.store_row();
            let mut rows = self.ivars().rows.borrow_mut();
            let index = rows.len();
            rows.push(RuleRow::default());
            drop(rows);
            self.display_row(index, None);
            self.focus(&self.ivars().id);
        }

        #[unsafe(method(removeAppRule:))]
        fn remove_row(&self, _sender: &NSButton) {
            let state = self.ivars();
            self.store_row();
            let mut rows = state.rows.borrow_mut();
            rows.remove(state.selected.get());
            let index = state.selected.get().min(rows.len().saturating_sub(1));
            drop(rows);
            self.display_row(index, None);
            if state.form.isHidden() {
                self.focus(state.add.get().unwrap());
            } else {
                self.focus(&state.id);
            }
        }

        #[unsafe(method(saveAppRules:))]
        fn save(&self, _sender: &NSButton) {
            let owner = &self.ivars().owner;
            if !owner.ivars().quitting.get() && self.try_save(|next| owner.update_workflows(next)) {
                NSApplication::sharedApplication(self.mtm()).stopModalWithCode(NSModalResponseOK);
            }
        }

        #[unsafe(method(chooseRuleApplication:))]
        fn choose_app(&self, _sender: &NSButton) {
            let panel = NSOpenPanel::openPanel(self.mtm());
            panel.setCanChooseFiles(true);
            panel.setCanChooseDirectories(false);
            panel.setAllowsMultipleSelection(false);
            panel.setTreatsFilePackagesAsDirectories(false);
            panel.setPrompt(Some(ns_string!("选择应用")));
            #[allow(deprecated)]
            panel.setAllowedFileTypes(Some(&NSArray::from_slice(&[ns_string!("app")])));
            if panel.runModal() != NSModalResponseOK || self.ivars().owner.ivars().quitting.get() { return; }
            let id = panel.URL().and_then(|url| NSBundle::bundleWithURL(&url))
                .and_then(|bundle| bundle.bundleIdentifier()).filter(|id| valid_bundle_id(&id.to_string()));
            if let Some(id) = id {
                self.store_row();
                let state = self.ivars();
                let index = state.selected.get();
                state.rows.borrow_mut()[index].bundle_id = id.to_string();
                self.display_row(index, None);
                self.focus(&state.scene);
            } else {
                self.feedback("所选应用没有有效的 Bundle ID。");
                self.focus(&self.ivars().id);
            }
        }
    }
);

impl Editor {
    fn new(
        owner: &Delegate,
        preferences: &Workflows,
        row: usize,
        issue: Option<&str>,
    ) -> Retained<Self> {
        let mtm = owner.mtm();
        let view = owner.workflow_view(270.);
        let enabled = owner.workflow_checkbox(
            &view,
            "启用应用输出规则",
            preferences.app_rules.enabled,
            244.,
        );
        let list = owner.workflow_picker(&view, ["没有规则"], "规则行", 208., 0);
        list.setFrame(rect(0., 208., 238., 30.));
        let form = owner.workflow_view(126.);
        form.setFrameOrigin(NSPoint::new(0., 78.));
        view.addSubview(&form);
        let id = NSTextField::initWithFrame(NSTextField::alloc(mtm), rect(0., 86., 290., 24.));
        id.setPlaceholderString(Some(ns_string!("com.example.Editor")));
        id.setAccessibilityLabel(Some(ns_string!("应用 Bundle ID")));
        form.addSubview(&id);
        let names: Vec<_> = preferences
            .presets
            .iter()
            .map(|p| format!("场景 · {}", p.name))
            .collect();
        let scene = owner.workflow_picker(
            &form,
            std::iter::once("选择听写场景…").chain(names.iter().map(String::as_str)),
            "已保存的听写场景",
            44.,
            0,
        );
        scene.setFrame(rect(0., 44., 225., 30.));
        let scope =
            owner.workflow_picker(&form, ["仅输出", "同时使用本机模型"], "规则范围", 44., 0);
        scope.setFrame(rect(225., 44., 185., 30.));
        let feedback = NSTextField::wrappingLabelWithString(ns_string!(""), mtm);
        feedback.setFrame(rect(0., 38., 410., 76.));
        view.addSubview(&feedback);
        let state = Self::alloc(mtm).set_ivars(EditorState {
            owner: owner.retain(),
            rows: RefCell::new(preferences.app_rules.rows().collect()),
            selected: Cell::new(0),
            view,
            form,
            enabled,
            list,
            id,
            scene,
            missing_scene: RefCell::new(None),
            scope,
            feedback,
            add: OnceCell::new(),
            remove: OnceCell::new(),
        });
        let editor: Retained<Self> = unsafe { msg_send![super(state), init] };
        let state = editor.ivars();
        for (popup, action) in [
            (&state.list, sel!(selectAppRule:)),
            (&state.scene, sel!(previewAppRule:)),
            (&state.scope, sel!(previewAppRule:)),
        ] {
            unsafe {
                popup.setTarget(Some(&*editor));
                popup.setAction(Some(action));
            }
        }
        editor.button(
            &state.form,
            "选择应用…",
            sel!(chooseRuleApplication:),
            rect(295., 83., 115., 30.),
        );
        state
            .add
            .set(editor.button(
                &state.view,
                "添加规则",
                sel!(addAppRule:),
                rect(241., 208., 84., 30.),
            ))
            .unwrap();
        state
            .remove
            .set(editor.button(
                &state.view,
                "移除选中行",
                sel!(removeAppRule:),
                rect(325., 208., 85., 30.),
            ))
            .unwrap();
        let save = editor.button(
            &state.view,
            "保存规则",
            sel!(saveAppRules:),
            rect(295., 0., 115., 32.),
        );
        save.setKeyEquivalent(ns_string!("\r"));
        editor.display_row(row, issue);
        editor
    }

    fn button(&self, view: &NSView, title: &str, action: Sel, frame: NSRect) -> Retained<NSButton> {
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(title),
                Some(self),
                Some(action),
                self.mtm(),
            )
        };
        button.setFrame(frame);
        view.addSubview(&button);
        button
    }

    fn store_row(&self) {
        let state = self.ivars();
        let mut rows = state.rows.borrow_mut();
        if let Some(row) = rows.get_mut(state.selected.get()) {
            row.bundle_id = state
                .id
                .currentEditor()
                .map_or_else(|| state.id.stringValue(), |editor| editor.string())
                .to_string();
            state.id.abortEditing();
            state.id.setStringValue(&NSString::from_str(&row.bundle_id));
            let slot = state.owner.ivars().controller.borrow();
            let selected = state.scene.indexOfSelectedItem();
            row.scene = if selected == 0 {
                state.missing_scene.borrow().clone().unwrap_or_default()
            } else {
                slot.as_ref()
                    .and_then(|c| c.workflows.presets.get((selected - 1) as usize))
                    .map_or_else(String::new, |preset| preset.name.clone())
            };
            row.local_source = state.scope.indexOfSelectedItem() == 1;
        }
    }

    fn display_row(&self, index: usize, error: Option<&str>) {
        let state = self.ivars();
        let rows = state.rows.borrow();
        let slot = state.owner.ivars().controller.borrow();
        let presets = &slot.as_ref().unwrap().workflows.presets;
        state.selected.set(index);
        state.list.removeAllItems();
        for (n, row) in rows.iter().enumerate() {
            let id = if row.bundle_id.trim().is_empty() {
                "未填写应用"
            } else {
                row.bundle_id.trim()
            };
            state
                .list
                .addItemWithTitle(&NSString::from_str(&format!("第 {} 行 · {id}", n + 1)));
        }
        if let Some(row) = rows.get(index) {
            state.list.selectItemAtIndex(index as isize);
            state.id.setStringValue(&NSString::from_str(&row.bundle_id));
            let selected = presets.iter().position(|p| p.name == row.scene);
            let missing = (selected.is_none() && !row.scene.is_empty()).then(|| row.scene.clone());
            let placeholder = missing
                .as_ref()
                .map_or_else(|| "选择听写场景…".into(), |name| format!("已缺失 · {name}"));
            state.missing_scene.replace(missing);
            state
                .scene
                .itemAtIndex(0)
                .unwrap()
                .setTitle(&NSString::from_str(&placeholder));
            state
                .scene
                .selectItemAtIndex(selected.map_or(0, |index| index as isize + 1));
            state.scope.selectItemAtIndex(row.local_source as isize);
        } else {
            state.list.addItemWithTitle(ns_string!("没有规则"));
        }
        state.list.setEnabled(!rows.is_empty());
        state.form.setHidden(rows.is_empty());
        state.remove.get().unwrap().setEnabled(!rows.is_empty());
        state
            .add
            .get()
            .unwrap()
            .setEnabled(rows.len() < MAX_RULES && !presets.is_empty());
        drop(slot);
        drop(rows);
        if let Some(error) = error {
            self.feedback(error);
        } else {
            self.preview();
        }
    }

    fn preview(&self) {
        let state = self.ivars();
        let slot = state.owner.ivars().controller.borrow();
        let c = slot.as_ref().unwrap();
        let Some(preset) = c
            .workflows
            .presets
            .get((state.scene.indexOfSelectedItem() - 1) as usize)
            .filter(|_| !state.form.isHidden())
        else {
            self.feedback("");
            return;
        };
        let (id, code) = if state.scope.indexOfSelectedItem() == 1 {
            if let Err((_, error)) = preset.app_local_model(&c.catalog) {
                self.feedback(&error);
                return;
            }
            (&preset.source_id, &preset.language)
        } else {
            (&c.source_id, &c.language)
        };
        let title = c
            .catalog
            .entries
            .iter()
            .find(|entry| &entry.id == id)
            .map_or_else(
                || crate::local_models::title(id),
                |entry| entry.title.as_str(),
            );
        let language = language::LANGUAGES
            .iter()
            .find(|(key, _)| key == code)
            .map_or(code.as_str(), |(_, label)| *label);
        self.feedback(&format!("命中时：{title} · {language}"));
    }

    fn feedback(&self, message: &str) {
        let message = NSString::from_str(message);
        self.ivars().feedback.setStringValue(&message);
        self.ivars().feedback.setToolTip(Some(&message));
    }

    fn focus(&self, view: &NSView) {
        if let Some(window) = view.window() {
            window.makeFirstResponder(Some(view));
        }
    }

    fn try_save(&self, commit: impl FnOnce(Workflows) -> Result<(), String>) -> bool {
        self.store_row();
        let state = self.ivars();
        let slot = state.owner.ivars().controller.borrow();
        let Some(c) = slot.as_ref() else {
            self.feedback("听写尚未就绪。");
            return false;
        };
        let mut next = c.workflows.clone();
        let rows = state.rows.borrow();
        let candidate = AppRules::from_rows(
            state.enabled.state() == NSControlStateValueOn,
            rows.iter().cloned(),
            &next.presets,
            &c.catalog,
        );
        drop(slot);
        match candidate {
            Ok(rules) => {
                next.app_rules = rules;
                if let Err(error) = commit(next) {
                    self.feedback(&format!("无法保存：{error}"));
                    return false;
                }
                true
            }
            Err((index, error)) => {
                let id = rows[index].bundle_id.trim();
                let focus_id = !valid_bundle_id(id)
                    || rows[..index].iter().any(|row| row.bundle_id.trim() == id);
                drop(rows);
                self.display_row(index, Some(&format!("第 {} 行：{error}", index + 1)));
                self.focus(if focus_id {
                    &state.id
                } else {
                    &state.scene as &NSView
                });
                false
            }
        }
    }
}

#[cfg(debug_assertions)]
pub(in crate::app) fn isolated_editor_regression(mtm: MainThreadMarker) {
    let owner = Delegate::new(mtm);
    let mut controller = Controller::new();
    controller.language = "en".into();
    controller.workflows = Workflows::load(Some(r#"{
        "presets":[{"name":"写作 → 简短","source_id":"chatgpt","language":"zh","dictionary_enabled":false}],
        "app_rules":{"enabled":true,"manual_scene":"写作 → 简短","bindings":{"com.example.A":"已删除场景"}}
    }"#)).unwrap();
    let saved = controller.workflows.app_rules.clone();
    owner.ivars().controller.replace(Some(controller));
    let (_, editor) = owner.app_rule_editor(None).unwrap();
    let state = editor.ivars();
    let alert = NSAlert::new(mtm);
    alert.setAccessoryView(Some(&state.view));
    alert.layout();
    assert!(
        state
            .scene
            .titleOfSelectedItem()
            .unwrap()
            .to_string()
            .contains("已删除场景")
    );
    unsafe { state.add.get().unwrap().performClick(None) };
    assert_eq!(state.selected.get(), 1);
    let select = |index| {
        state.list.selectItemAtIndex(index);
        assert!(unsafe {
            NSApplication::sharedApplication(mtm).sendAction_to_from(
                sel!(selectAppRule:),
                Some(&*editor),
                Some(&*state.list),
            )
        });
    };
    select(0);
    select(1);
    assert_eq!(state.rows.borrow()[0].scene, "已删除场景");
    assert!(!editor.try_save(|_| panic!("unfilled rule must not reach commit")));
    assert_eq!(state.selected.get(), 0);
    assert!(state.feedback.stringValue().to_string().contains("第 1 行"));
    state.scene.selectItemAtIndex(1);
    state.scope.selectItemAtIndex(1);
    editor.preview();
    let local = state.feedback.stringValue().to_string();
    assert!(
        local.contains("仅可选择") && !local.contains("命中时"),
        "{local}"
    );
    state.scope.selectItemAtIndex(0);
    editor.preview();
    assert!(state.feedback.stringValue().to_string().contains("English"));
    select(1);
    unsafe { state.remove.get().unwrap().performClick(None) };
    assert_eq!(state.rows.borrow().len(), 1);
    assert_eq!(state.scene.indexOfSelectedItem(), 1);
    state.scene.selectItemAtIndex(0);
    assert!(
        !editor.try_save(|_| panic!("the ordinary placeholder must not keep the previous scene"))
    );
    assert_eq!(state.selected.get(), 0);
    assert!(state.rows.borrow()[0].scene.is_empty());
    assert!(state.feedback.stringValue().to_string().contains("第 1 行"));
    state.scene.selectItemAtIndex(1);
    if let Some(field_editor) = state.id.currentEditor() {
        field_editor.setString(ns_string!("com.example.Edited"));
    } else {
        state.id.setStringValue(ns_string!("com.example.Edited"));
    }
    assert!(!editor.try_save(|next| {
        assert_eq!(
            next.app_rules.rows().next().unwrap().bundle_id,
            "com.example.Edited"
        );
        Err("合成提交失败".into())
    }));
    assert_eq!(state.id.stringValue().to_string(), "com.example.Edited");
    assert!(
        state
            .feedback
            .stringValue()
            .to_string()
            .contains("合成提交失败")
    );
    owner.with_controller(|c| {
        assert_eq!(c.workflows.app_rules, saved);
        assert_eq!(c.source_id, crate::local_models::CHATGPT);
        assert_eq!(c.language, "en");
        assert_eq!(c.state.generation(), 0);
    });
    println!(
        "PASS app rule editor controls: draft isolation, missing scene, rejected source, row error and injected commit failure; no audio or source change"
    );

    use crate::controller::recent_dictations::fixture::SyntheticDictations;
    let mut controller = Controller::new();
    SyntheticDictations::reject_missing_scene_model(&mut controller, true);
    let generation = controller.state.generation();
    let rule = controller.failed_app_rule().unwrap();
    let saved = controller.workflows.app_rules.clone();
    let receipt = controller.gui_dictation_receipt();
    owner.ivars().controller.replace(Some(controller));
    let (_, editor) = owner.app_rule_editor(Some((generation, &rule))).unwrap();
    let state = editor.ivars();
    assert_eq!(state.list.indexOfSelectedItem(), 1);
    assert_eq!(state.id.stringValue().to_string(), "com.example.Editor");
    assert_eq!(state.missing_scene.borrow().as_deref(), Some("写作"));
    assert_eq!(state.scope.indexOfSelectedItem(), 1);
    assert_eq!(state.feedback.stringValue().to_string(), rule.issue);
    owner.with_controller(|c| {
        assert_eq!(c.workflows.app_rules, saved);
        assert_eq!(c.source_id, crate::local_models::CHATGPT);
        assert_eq!(c.state.generation(), generation);
        assert_eq!(c.gui_dictation_receipt(), receipt);
        assert!(c.workflows.app_rules.remove(&rule.bundle_id));
    });
    assert!(owner.app_rule_editor(Some((generation, &rule))).is_none());
    println!("PASS app rule recovery: exact saved row, current issue and stale binding rejection");
}

impl Delegate {
    pub(in crate::app) fn show_app_rules(&self) {
        self.present_app_rules(None);
    }

    pub(in crate::app) fn show_failed_app_rule(&self, generation: u64, rule: &FailedAppRule) {
        self.present_app_rules(Some((generation, rule)));
    }

    fn app_rule_editor(
        &self,
        recovery: Option<(u64, &FailedAppRule)>,
    ) -> Option<(Workflows, Retained<Editor>)> {
        let slot = self.ivars().controller.borrow();
        let c = slot.as_ref()?;
        let preferences = c.workflows.clone();
        let (row, issue) = if let Some((generation, rule)) = recovery {
            if !c.state.accepts(generation) || c.failed_app_rule().as_ref() != Some(rule) {
                return None;
            }
            let row = preferences.app_rules.rows().position(|row| {
                row.bundle_id == rule.bundle_id && row.scene == rule.scene && row.local_source
            })?;
            (row, Some(rule.issue.as_str()))
        } else {
            (0, None)
        };
        drop(slot);
        let editor = Editor::new(self, &preferences, row, issue);
        Some((preferences, editor))
    }

    fn present_app_rules(&self, recovery: Option<(u64, &FailedAppRule)>) {
        self.workflow_dialog(|| {
            let Some((preferences, editor)) = self.app_rule_editor(recovery) else {
                return Ok(());
            };
            let mut detail = String::from(if preferences.presets.is_empty() {
                "请先在「听写场景…」保存场景。"
            } else {
                "添加规则，或选择要编辑的规则行。"
            });
            if let AppRuleSelection::Manual(name) =
                preferences.app_rules.selection(None, &preferences.presets)
            {
                detail.push_str(&format!(
                    "\n当前优先使用手动场景「{name}」。勾选并保存可恢复应用匹配。"
                ));
            }
            let alert = self.workflow_alert("应用输出规则", &detail, &["取消"]);
            let state = editor.ivars();
            alert.setAccessoryView(Some(&state.view));
            let initial: &NSView = if !state.form.isHidden() {
                &state.id
            } else if state.add.get().unwrap().isEnabled() {
                state.add.get().unwrap()
            } else {
                &state.enabled
            };
            alert.window().setInitialFirstResponder(Some(initial));
            if recovery.is_some() {
                NSApplication::sharedApplication(self.mtm()).activate();
            }
            alert.runModal();
            Ok(())
        });
    }
}
