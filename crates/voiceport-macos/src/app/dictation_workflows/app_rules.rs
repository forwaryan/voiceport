use super::*;
use crate::dictation_app_rules::{AppRuleSelection, AppRules, MAX_RULES, RuleRow, valid_bundle_id};
use objc2::Message;

struct EditorState {
    owner: Retained<Delegate>,
    rows: RefCell<Vec<RuleRow>>,
    selected: Cell<usize>,
    list: Retained<NSPopUpButton>,
    form: Retained<NSView>,
    id: Retained<NSTextField>,
    scene: Retained<NSPopUpButton>,
    scope: Retained<NSPopUpButton>,
    feedback: Retained<NSTextField>,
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
            self.display_row(sender.indexOfSelectedItem() as usize);
        }

        #[unsafe(method(previewAppRule:))]
        fn preview_row(&self, _sender: &NSPopUpButton) { self.preview(""); }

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
                self.display_row(index);
            } else {
                self.preview("所选应用没有有效的 Bundle ID。");
            }
        }
    }
);

impl Editor {
    fn store_row(&self) {
        let state = self.ivars();
        let mut rows = state.rows.borrow_mut();
        if let Some(row) = rows.get_mut(state.selected.get()) {
            let slot = state.owner.ivars().controller.borrow();
            let presets = &slot.as_ref().unwrap().workflows.presets;
            row.bundle_id = state
                .id
                .currentEditor()
                .map_or_else(|| state.id.stringValue(), |editor| editor.string())
                .to_string();
            state.id.abortEditing();
            row.scene = presets
                .get((state.scene.indexOfSelectedItem() - 1) as usize)
                .map_or_else(String::new, |preset| preset.name.clone());
            row.local_source = state.scope.indexOfSelectedItem() == 1;
        }
    }

    fn display_row(&self, index: usize) {
        let state = self.ivars();
        let rows = state.rows.borrow();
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
        if rows.is_empty() {
            state.list.addItemWithTitle(ns_string!("没有规则"));
        }
        state.list.setEnabled(!rows.is_empty());
        state.form.setHidden(rows.is_empty());
        if let Some(row) = rows.get(index) {
            state.list.selectItemAtIndex(index as isize);
            state.id.setStringValue(&NSString::from_str(&row.bundle_id));
            let slot = state.owner.ivars().controller.borrow();
            let selected = slot
                .as_ref()
                .unwrap()
                .workflows
                .presets
                .iter()
                .position(|p| p.name == row.scene);
            state
                .scene
                .selectItemAtIndex(selected.map_or(0, |index| index as isize + 1));
            state.scope.selectItemAtIndex(row.local_source as isize);
        }
        drop(rows);
        self.preview("");
    }

    fn preview(&self, save_error: &str) {
        let state = self.ivars();
        let slot = state.owner.ivars().controller.borrow();
        let c = slot.as_ref().unwrap();
        let mut description = String::new();
        if let Some(preset) = c
            .workflows
            .presets
            .get((state.scene.indexOfSelectedItem() - 1) as usize)
        {
            let local = state.scope.indexOfSelectedItem() == 1;
            let (id, code) = if local {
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
            description = format!("命中时：{title} · {language}");
            if local
                && save_error.is_empty()
                && let Err((_, error)) = preset.app_local_model(&c.catalog)
            {
                description.push_str(&format!("\n{error}"));
            }
        }
        if !save_error.is_empty() {
            description.push_str(&format!(
                "\n第 {} 行：{save_error}",
                state.selected.get() + 1
            ));
        }
        let description = NSString::from_str(description.trim());
        state.feedback.setStringValue(&description);
        state.feedback.setToolTip(Some(&description));
    }
}

impl Delegate {
    pub(in crate::app) fn show_app_rules(&self) {
        self.workflow_dialog(|| self.edit_app_rules());
    }

    fn edit_app_rules(&self) -> Result<(), String> {
        let mut preferences = self
            .ivars()
            .controller
            .borrow()
            .as_ref()
            .unwrap()
            .workflows
            .clone();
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
        let view = self.workflow_view(230.);
        let enabled = self.workflow_checkbox(
            &view,
            "启用应用输出规则",
            preferences.app_rules.enabled,
            204.,
        );
        let list = self.workflow_picker(&view, ["没有规则"], "规则行", 169., 0);
        let form = self.workflow_view(163.);
        view.addSubview(&form);
        let id =
            NSTextField::initWithFrame(NSTextField::alloc(self.mtm()), rect(0., 131., 290., 24.));
        id.setPlaceholderString(Some(ns_string!("com.example.Editor")));
        id.setAccessibilityLabel(Some(ns_string!("应用 Bundle ID")));
        form.addSubview(&id);
        let names: Vec<_> = preferences
            .presets
            .iter()
            .map(|p| format!("场景 · {}", p.name))
            .collect();
        let scene = self.workflow_picker(
            &form,
            std::iter::once("选择听写场景…").chain(names.iter().map(String::as_str)),
            "已保存的听写场景",
            94.,
            0,
        );
        scene.setFrame(rect(0., 94., 225., 30.));
        let scope = self.workflow_picker(&form, ["仅输出", "同时使用本机模型"], "规则范围", 94., 0);
        scope.setFrame(rect(225., 94., 185., 30.));
        let feedback = NSTextField::wrappingLabelWithString(ns_string!(""), self.mtm());
        feedback.setFrame(rect(0., 8., 410., 82.));
        form.addSubview(&feedback);
        let state = Editor::alloc(self.mtm()).set_ivars(EditorState {
            owner: self.retain(),
            rows: RefCell::new(preferences.app_rules.rows().collect()),
            selected: Cell::new(0),
            list,
            form,
            id,
            scene,
            scope,
            feedback,
        });
        let editor: Retained<Editor> = unsafe { msg_send![super(state), init] };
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
        let choose = unsafe {
            NSButton::buttonWithTitle_target_action(
                ns_string!("选择应用…"),
                Some(&*editor),
                Some(sel!(chooseRuleApplication:)),
                self.mtm(),
            )
        };
        choose.setFrame(rect(295., 128., 115., 30.));
        state.form.addSubview(&choose);
        let alert = self.workflow_alert("应用输出规则", &detail, &["保存", "取消"]);
        let add = alert.addButtonWithTitle(ns_string!("添加规则"));
        let remove = alert.addButtonWithTitle(ns_string!("移除选中行"));
        alert.setAccessoryView(Some(&view));
        editor.display_row(0);
        loop {
            let count = state.rows.borrow().len();
            add.setEnabled(count < MAX_RULES && !preferences.presets.is_empty());
            remove.setEnabled(count > 0);
            let response = alert.runModal();
            if self.ivars().quitting.get() {
                return Ok(());
            }
            editor.store_row();
            match response {
                response if response == NSAlertThirdButtonReturn => {
                    state.rows.borrow_mut().push(RuleRow::default());
                    editor.display_row(count);
                    alert.window().makeFirstResponder(Some(&state.id));
                }
                response if response == NSAlertThirdButtonReturn + 1 => {
                    let index = state.selected.get();
                    state.rows.borrow_mut().remove(index);
                    editor.display_row(index.min(count.saturating_sub(2)));
                }
                response if response == NSAlertFirstButtonReturn => {
                    let candidate = AppRules::from_rows(
                        enabled.state() == NSControlStateValueOn,
                        state.rows.borrow().iter().cloned(),
                        &preferences.presets,
                        &self.ivars().controller.borrow().as_ref().unwrap().catalog,
                    );
                    match candidate {
                        Ok(rules) => {
                            preferences.app_rules = rules;
                            return self.update_workflows(preferences);
                        }
                        Err((index, error)) => {
                            editor.display_row(index);
                            editor.preview(&error);
                        }
                    }
                }
                _ => return Ok(()),
            }
        }
    }
}
