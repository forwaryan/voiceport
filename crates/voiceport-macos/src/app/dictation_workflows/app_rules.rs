use super::*;
use crate::{
    controller::FailedAppRule,
    dictation_app_rules::{AppRuleSelection, AppRules, MAX_RULES, RuleRow, valid_bundle_id},
    local_models::SessionSource,
};
use objc2::{Message, runtime::Sel};
use objc2_foundation::NSRange;

use super::source_manager::destination::Destination;

const CHOOSE_APPLICATION: &str = "选择应用…";
const CHOOSE_ERROR: &str = "所选应用没有有效的 Bundle ID。";
const PREVIEW_PROMPT: &str = "选择本机应用，或输入 Bundle ID 后预览。";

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
    preview_id: Retained<NSTextField>,
    preview_result: Retained<NSTextView>,
    previewed_id: RefCell<Option<String>>,
    restore: OnceCell<Retained<NSButton>>,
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
            let state = self.ivars();
            match state.owner.choose_application() {
                Some(Ok(id)) => {
                    self.store_row();
                    let index = state.selected.get();
                    state.rows.borrow_mut()[index].bundle_id = id;
                    self.display_row(index, None);
                    self.focus(&state.scene);
                }
                Some(Err(error)) => {
                    self.feedback(error);
                    self.focus(&state.id);
                }
                None => {}
            }
        }

        #[unsafe(method(choosePreviewApplication:))]
        fn choose_preview_app(&self, _sender: &NSButton) {
            let field = &self.ivars().preview_id;
            match self.ivars().owner.choose_application() {
                Some(Ok(id)) => {
                    field.abortEditing();
                    field.setStringValue(&NSString::from_str(&id));
                    self.preview_selected_id();
                }
                Some(Err(error)) => self.display_match_preview(Some(error)),
                None => {}
            }
        }

        #[unsafe(method(previewSavedAppRule:))]
        fn preview_match(&self, _sender: &AnyObject) { self.preview_selected_id(); }

        #[unsafe(method(restoreAppRules:))]
        fn restore_app_rules(&self, _sender: &NSButton) {
            let state = self.ivars();
            if state.owner.ivars().quitting.get() { return; }
            let notice = match state.owner.restore_saved_matching() {
                Ok(()) => "已恢复应用匹配。规则草稿仍需另行保存。".into(),
                Err(error) => format!("无法恢复应用匹配：{error}"),
            };
            self.display_match_preview(Some(&notice));
            self.focus(&state.preview_result);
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
        let view = owner.workflow_view(493.);
        let title = NSTextField::labelWithString(ns_string!("应用匹配预览"), mtm);
        title.setFont(Some(&NSFont::boldSystemFontOfSize(13.)));
        title.setFrame(rect(0., 464., 235., 22.));
        view.addSubview(&title);
        let saved = NSTextField::labelWithString(
            ns_string!("按已保存的设置预览。下方的规则草稿需另行保存。"),
            mtm,
        );
        saved.setFrame(rect(0., 437., 410., 21.));
        view.addSubview(&saved);
        let preview_id =
            NSTextField::initWithFrame(NSTextField::alloc(mtm), rect(0., 402., 229., 24.));
        preview_id.setPlaceholderString(Some(ns_string!("输入 Bundle ID")));
        preview_id.setAccessibilityLabel(Some(ns_string!("要预览的应用 Bundle ID")));
        preview_id.setAccessibilityIdentifier(Some(ns_string!("voiceport.app-rules.preview-id")));
        view.addSubview(&preview_id);
        let preview_result = owner.workflow_text(&view, "", "应用匹配结果", 282., 112., false);
        preview_result
            .setAccessibilityIdentifier(Some(ns_string!("voiceport.app-rules.preview-result")));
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
            preview_id,
            preview_result,
            previewed_id: RefCell::new(None),
            restore: OnceCell::new(),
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
        unsafe {
            state.preview_id.setTarget(Some(&*editor));
            state.preview_id.setAction(Some(sel!(previewSavedAppRule:)));
        }
        editor
            .button(
                &state.view,
                CHOOSE_APPLICATION,
                sel!(choosePreviewApplication:),
                rect(234., 399., 108., 30.),
            )
            .setAccessibilityLabel(Some(ns_string!("选择要预览的应用")));
        editor
            .button(
                &state.view,
                "预览",
                sel!(previewSavedAppRule:),
                rect(346., 399., 64., 30.),
            )
            .setAccessibilityLabel(Some(ns_string!("预览已保存的应用匹配")));
        state
            .restore
            .set(editor.button(
                &state.view,
                "恢复应用匹配",
                sel!(restoreAppRules:),
                rect(268., 460., 142., 30.),
            ))
            .unwrap();
        editor
            .button(
                &state.form,
                CHOOSE_APPLICATION,
                sel!(chooseRuleApplication:),
                rect(295., 83., 115., 30.),
            )
            .setAccessibilityLabel(Some(ns_string!("选择规则要绑定的应用")));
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
        save.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
        editor.display_match_preview(None);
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
}

impl Delegate {
    pub(super) fn choose_application(&self) -> Option<Result<String, &'static str>> {
        let panel = NSOpenPanel::openPanel(self.mtm());
        panel.setCanChooseFiles(true);
        panel.setCanChooseDirectories(false);
        panel.setAllowsMultipleSelection(false);
        panel.setTreatsFilePackagesAsDirectories(false);
        panel.setPrompt(Some(ns_string!("选择应用")));
        #[allow(deprecated)]
        panel.setAllowedFileTypes(Some(&NSArray::from_slice(&[ns_string!("app")])));
        if panel.runModal() != NSModalResponseOK || self.ivars().quitting.get() {
            return None;
        }
        Some(
            panel
                .URL()
                .and_then(|url| NSBundle::bundleWithURL(&url))
                .and_then(|bundle| bundle.bundleIdentifier())
                .map(|id| id.to_string())
                .filter(|id| valid_bundle_id(id))
                .ok_or(CHOOSE_ERROR),
        )
    }
}

impl Editor {
    fn preview_selected_id(&self) {
        let state = self.ivars();
        let value = state
            .preview_id
            .currentEditor()
            .map_or_else(|| state.preview_id.stringValue(), |editor| editor.string())
            .to_string();
        let id = value.trim();
        let valid = valid_bundle_id(id);
        state.previewed_id.replace(valid.then(|| id.to_owned()));
        self.display_match_preview((!valid).then_some("请输入有效的 Bundle ID。"));
        self.focus(if valid {
            &state.preview_result as &NSView
        } else {
            &state.preview_id
        });
    }

    fn display_match_preview(&self, notice: Option<&str>) {
        let state = self.ivars();
        let slot = state.owner.ivars().controller.borrow();
        let c = slot.as_ref().unwrap();
        state
            .restore
            .get()
            .unwrap()
            .setHidden(manual_scene(&c.workflows).is_none());
        let result = match state.previewed_id.borrow().as_deref() {
            Some(id) => {
                let own_id = NSBundle::mainBundle().bundleIdentifier();
                match_preview(c, id, own_id.is_some_and(|own| own.to_string() == id))
            }
            None => format!("{}\n{PREVIEW_PROMPT}", matching_summary(&c.workflows)),
        };
        let message = match notice {
            Some(notice) => format!("{notice}\n\n{result}"),
            None => result,
        };
        state
            .preview_result
            .setString(&NSString::from_str(&message));
        state
            .preview_result
            .scrollRangeToVisible(NSRange::new(0, 0));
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

pub(super) fn manual_scene(preferences: &Workflows) -> Option<&str> {
    match preferences.app_rules.selection(None, &preferences.presets) {
        AppRuleSelection::Manual(name) => Some(name),
        _ => None,
    }
}

pub(super) fn matching_summary(preferences: &Workflows) -> String {
    if let Some(name) = manual_scene(preferences) {
        format!("当前使用手动场景「{name}」，应用匹配已暂停。")
    } else if preferences.app_rules.enabled {
        "应用匹配已启用。听写开始时按应用匹配，未命中时使用全局设置。".into()
    } else {
        "应用匹配已关闭，当前使用全局设置。".into()
    }
}

impl Delegate {
    pub(super) fn restore_saved_matching(&self) -> Result<(), String> {
        let slot = self.ivars().controller.borrow();
        let c = slot.as_ref().ok_or("听写尚未就绪。")?;
        let mut next = c.workflows.clone();
        if manual_scene(&next).is_none() {
            return Err("当前没有手动场景覆盖。".into());
        }
        next.app_rules
            .set_enabled(true, &next.presets, &c.catalog)?;
        drop(slot);
        self.update_workflows(next)
    }
}

fn match_preview(c: &Controller, bundle_id: &str, own_app: bool) -> String {
    let workflows = &c.workflows;
    let (reason, local_preset) = match workflows
        .app_rules
        .selection((!own_app).then_some(bundle_id), &workflows.presets)
    {
        AppRuleSelection::Global => {
            let reason = if !workflows.app_rules.enabled {
                "应用规则已关闭"
            } else if own_app {
                "从 VoicePort 自身开始"
            } else {
                "无可用的精确匹配"
            };
            (format!("{reason} · 使用全局设置"), None)
        }
        AppRuleSelection::Manual(name) => {
            (format!("手动场景「{name}」优先 · 使用当前全局设置"), None)
        }
        AppRuleSelection::Application {
            preset,
            local_source,
        } => {
            let scope = if local_source {
                "同时使用本机模型"
            } else {
                "仅输出，使用全局来源与语言"
            };
            (
                format!("精确命中场景「{}」 · {scope}", preset.name),
                local_source.then_some(preset),
            )
        }
        AppRuleSelection::MissingLocalScene(name) => {
            return format!(
                "应用：{bundle_id}\n精确匹配的场景「{name}」已不存在\n来源与识别语言：不可用\n音频去向：无（无法开始听写）"
            );
        }
    };
    let (source_id, code) = local_preset.map_or((&c.source_id, &c.language), |preset| {
        (&preset.source_id, &preset.language)
    });
    let configured = c.catalog.snapshot(source_id);
    let checking = c.discovering() && configured.is_err();
    let source = match local_preset {
        Some(preset) if !checking => preset
            .app_local_model(&c.catalog)
            .map(SessionSource::Local)
            .map_err(|(_, error)| error),
        _ => configured.and_then(|source| {
            if let SessionSource::Local(model) = &source {
                model.validate()?;
            }
            Ok(source)
        }),
    };
    let source = source.and_then(|source| {
        if let SessionSource::Local(model) = &source
            && model.managed
            && let Some(definition) = crate::model_library::MODELS
                .iter()
                .find(|definition| definition.kind == model.kind)
        {
            definition.validate_assets(&model.directory)?;
        }
        Ok(source)
    });
    let (destination, status) = match source {
        Ok(source) => (
            Destination::for_session(&source).summary(),
            if source.is_local() {
                "\n模型就绪尚未确认，开始听写时仍需验证。".into()
            } else {
                String::new()
            },
        ),
        Err(_) if checking => (
            "待确认".into(),
            "\n正在检查来源状态，稍后可再次预览。".into(),
        ),
        Err(error) => ("无（来源不可用）".into(), format!("\n{error}")),
    };
    let title = c
        .catalog
        .entries
        .iter()
        .find(|entry| &entry.id == source_id)
        .map_or_else(
            || crate::local_models::title(source_id),
            |entry| &entry.title,
        );
    let language = language::LANGUAGES
        .iter()
        .find(|(key, _)| key == code)
        .map_or(code.as_str(), |(_, label)| *label);
    format!(
        "应用：{bundle_id}\n{reason}\n来源：{title}\n识别语言：{language}\n音频去向：{destination}{status}"
    )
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

#[cfg(all(debug_assertions, target_arch = "aarch64"))]
pub(in crate::app) fn isolated_match_preview_regression(
    owner: &Delegate,
    defaults: &NSUserDefaults,
    model: &crate::local_models::Model,
) {
    const LOCAL: &str = "com.example.Editor";
    const OUTPUT: &str = "com.example.Writer";
    let key = ns_string!("dictationWorkflowsV1");
    let saved_text = || defaults.stringForKey(key).unwrap().to_string();
    owner.with_controller(|c| {
        c.language = "en".into();
        let mut next = c.workflows.clone();
        next.presets[0].language = "zh".into();
        next.app_rules
            .assign(OUTPUT, "Synthetic", &next.presets)
            .unwrap();
        next.app_rules.prioritize_manual_scene("Synthetic");
        owner.commit_workflows(c, next).unwrap();
    });
    let (_, editor) = owner.app_rule_editor(None).unwrap();
    let state = editor.ivars();
    let alert = NSAlert::new(owner.mtm());
    alert.setAccessoryView(Some(&state.view));
    alert.layout();
    assert!(!state.preview_result.isEditable() && state.preview_result.isSelectable());
    assert_eq!(
        state.preview_id.accessibilityLabel().unwrap().to_string(),
        "要预览的应用 Bundle ID"
    );
    assert_eq!(
        state
            .preview_result
            .accessibilityLabel()
            .unwrap()
            .to_string(),
        "应用匹配结果"
    );
    let restore = state.restore.get().unwrap();
    let app = NSApplication::sharedApplication(owner.mtm());
    let preview = |id: &str, takes_app_model: bool, expected: &[&str]| {
        owner.with_controller(|c| {
            let target = crate::delivery::model::ApplicationTarget {
                pid: i32::MAX,
                bundle: id.into(),
            };
            assert_eq!(c.requires_app_local_source(Some(&target)), takes_app_model);
        });
        state.preview_id.setStringValue(&NSString::from_str(id));
        assert!(unsafe {
            app.sendAction_to_from(
                sel!(previewSavedAppRule:),
                Some(&*editor),
                Some(&*state.preview_id),
            )
        });
        let text = state.preview_result.string().to_string();
        for expected in expected {
            assert!(text.contains(expected), "{expected}: {text}");
        }
    };
    assert!(!restore.isHidden());
    let overridden = saved_text();
    preview(
        LOCAL,
        false,
        &["手动场景「Synthetic」优先", "ChatGPT", "English"],
    );
    state.enabled.setState(NSControlStateValueOff);
    state
        .id
        .setStringValue(ns_string!("com.example.UnsavedDraft"));
    state.scope.selectItemAtIndex(0);
    let check_draft = || {
        assert_eq!(
            state.id.stringValue().to_string(),
            "com.example.UnsavedDraft"
        );
        assert_eq!(state.enabled.state(), NSControlStateValueOff);
        assert_eq!(state.scope.indexOfSelectedItem(), 0);
        assert_eq!(state.selected.get(), 0);
    };
    let encoder = std::fs::OpenOptions::new()
        .write(true)
        .open(&model.encoder)
        .unwrap();
    let length = encoder.metadata().unwrap().len();
    encoder.set_len(1).unwrap();
    unsafe { restore.performClick(None) };
    assert!(
        state
            .preview_result
            .string()
            .to_string()
            .contains("无法恢复应用匹配")
    );
    assert!(!restore.isHidden());
    assert_eq!(saved_text(), overridden);
    check_draft();
    encoder.set_len(length).unwrap();
    unsafe { restore.performClick(None) };
    assert!(
        state
            .preview_result
            .string()
            .to_string()
            .contains("已恢复应用匹配")
    );
    assert!(restore.isHidden());
    let mut expected: serde_json::Value = serde_json::from_str(&overridden).unwrap();
    assert_eq!(
        expected["app_rules"]
            .as_object_mut()
            .unwrap()
            .remove("manual_scene"),
        Some(serde_json::json!("Synthetic"))
    );
    let restored: serde_json::Value = serde_json::from_str(&saved_text()).unwrap();
    assert!(
        restored == expected,
        "restoring must change only the saved override"
    );
    check_draft();

    let unchanged = saved_text();
    preview(
        LOCAL,
        true,
        &[
            "同时使用本机模型",
            "Paraformer",
            "识别语言：中文",
            "音频去向：本机模型",
            "模型就绪尚未确认",
        ],
    );
    preview(
        OUTPUT,
        false,
        &["仅输出", "English", "音频去向：远端服务 · ChatGPT"],
    );
    preview(
        "com.example.editor",
        false,
        &["无可用的精确匹配", "English"],
    );
    encoder.set_len(1).unwrap();
    preview(
        LOCAL,
        true,
        &["同时使用本机模型", "音频去向：无（来源不可用）"],
    );
    encoder.set_len(length).unwrap();
    check_draft();
    assert_eq!(saved_text(), unchanged);
    owner.with_controller(|c| {
        assert_eq!(c.state.generation(), 0);
        assert_eq!(c.source_id, crate::local_models::CHATGPT);
        assert_eq!(c.language, "en");
        let mut disabled = c.workflows.clone();
        disabled
            .app_rules
            .set_enabled(false, &disabled.presets, &c.catalog)
            .unwrap();
        owner.commit_workflows(c, disabled).unwrap();
    });
    let disabled = saved_text();
    preview(LOCAL, false, &["应用规则已关闭", "ChatGPT", "English"]);
    assert_eq!(saved_text(), disabled);
    println!(
        "PASS saved app match preview and native restore: selection, paths, unavailable and unconfirmed model, settings transaction and draft retention"
    );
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
            let detail = if preferences.presets.is_empty() {
                "在「听写场景…」保存场景后即可添加规则。"
            } else {
                "预览指定应用的匹配结果，或在下方编辑规则。"
            };
            let alert = self.workflow_alert("应用输出规则", detail, &["取消"]);
            let state = editor.ivars();
            alert.setAccessoryView(Some(&state.view));
            let initial = if recovery.is_some() {
                &state.id
            } else {
                &state.preview_id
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
