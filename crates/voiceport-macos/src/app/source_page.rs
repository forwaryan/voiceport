//! Workbench source selection. Browsing uses catalog snapshots and never starts an adapter.
use super::*;
use crate::local_models::{Catalog, SessionSource};
use objc2::{Message, rc::Weak};
use source_manager::destination::Destination;
use voiceport_core::language;

#[cfg(debug_assertions)]
pub(super) mod fixture;

const NEXT_DICTATION: &str = "切换用于下一轮听写。已有录音和手动重试继续使用当时的来源与配置。";
const SOURCE_CHANGED: &str = "来源或听写设置已变化，请重新查看并确认音频去向。";
const UNAVAILABLE: &str = "所选来源不可用，请选择其他来源。";
const CHOOSE_LANGUAGE: &str = "请选择兼容语言";
const UNSELECTED_LANGUAGE: &str = "-";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Choice {
    id: String,
    title: String,
    source: SessionSource,
}

impl Choice {
    fn resolve(catalog: &Catalog, id: &str) -> Option<Self> {
        let entry = catalog.entries.iter().find(|entry| entry.id == id)?;
        Some(Self {
            id: entry.id.clone(),
            title: entry.title.clone(),
            source: entry.current().ok()?.clone(),
        })
    }

    fn supports(&self, language: &str) -> bool {
        language::supported(language) && supports_language(&self.source, language)
    }

    fn matches(&self, controller: &Controller, language: &str) -> bool {
        !controller.busy()
            && !controller.discovering()
            && self.supports(language)
            && controller.catalog.entries.iter().any(|entry| {
                entry.id == self.id
                    && entry.title == self.title
                    && entry.current() == Ok(&self.source)
            })
    }

    fn apply(
        self,
        controller: &mut Controller,
        confirmed: bool,
        original_source: &str,
        original_language: &str,
        language: &str,
        persist: impl FnOnce(&mut Controller, String, &str) -> Result<(), String>,
    ) -> Result<(), String> {
        if !confirmed {
            return Ok(());
        }
        if controller.source_id != original_source
            || controller.language != original_language
            || !self.matches(controller, language)
        {
            return Err(SOURCE_CHANGED.into());
        }
        persist(controller, self.id, language)
    }
}

#[test]
fn gguf_stale_choice_cannot_replace_the_current_source() {
    let mut c = Controller::new();
    let entry = crate::local_runtime::gguf::removed_entry();
    let choice = Choice {
        id: entry.id.clone(),
        title: entry.title.clone(),
        source: entry.source.clone().unwrap(),
    };
    c.catalog.entries.push(entry);
    let original = c.source_id.clone();
    let language = c.language.clone();
    assert!(Choice::resolve(&c.catalog, &choice.id).is_none());
    assert_eq!(
        choice.apply(
            &mut c,
            true,
            &original,
            &language,
            &language,
            |_, _, _| panic!("stale selection")
        ),
        Err(SOURCE_CHANGED.into())
    );
    assert_eq!(c.source_id, original);
}

pub(super) fn supports_language(source: &SessionSource, language: &str) -> bool {
    match source {
        SessionSource::Local(model) => model.kind.supports_language(language),
        SessionSource::ChatGpt | SessionSource::Plugin(_) => true,
    }
}

pub(super) fn language_allowed(c: &Controller, code: &str) -> bool {
    language::supported(code)
        && c.catalog
            .snapshot(&c.source_id)
            .as_ref()
            .map_or(true, |source| supports_language(source, code))
}

pub(super) fn sync_language_menu(
    control: &NSPopUpButton,
    source: Option<&SessionSource>,
    code: &str,
) {
    for (item, (option, _)) in control.itemArray().iter().zip(language::LANGUAGES) {
        let enabled = source.is_none_or(|source| supports_language(source, option));
        if item.isEnabled() != enabled {
            item.setEnabled(enabled);
        }
    }
    let selected = language::index(code) as isize;
    // Re-selecting an unchanged item dismisses native menu tracking.
    if control.indexOfSelectedItem() != selected {
        control.selectItemAtIndex(selected);
    }
}

struct Controls {
    current: Retained<NSTextField>,
    source: Retained<NSPopUpButton>,
    language: Retained<NSPopUpButton>,
    availability: Retained<NSTextField>,
    destination: Retained<NSTextField>,
    permission: Retained<NSTextField>,
    apply: Retained<NSButton>,
    refresh: Retained<NSButton>,
    manage: Retained<NSButton>,
    test: Retained<NSButton>,
}

#[derive(Default)]
pub(super) struct SourceLabels {
    input: Vec<(String, String)>,
    display: Vec<(String, String)>,
}

impl SourceLabels {
    pub(super) fn refresh(&mut self, catalog: &Catalog, current: &str) -> bool {
        let mut input: Vec<_> = catalog
            .entries
            .iter()
            .map(|entry| (entry.id.clone(), entry.title.clone()))
            .collect();
        if !input.iter().any(|(id, _)| id == current) {
            input.push((current.into(), format!("{current}（不可用）")));
        }
        if self.input == input {
            return false;
        }
        self.display.clone_from(&input);
        file_transcription::disambiguate_source_titles(&mut self.display);
        self.input = input;
        true
    }

    pub(super) fn current_title(&self, catalog: &Catalog, current: &str) -> String {
        let title = self.display.iter().find(|(id, _)| id == current);
        let Some((_, title)) = title else {
            return format!("{current}（不可用）");
        };
        if catalog
            .entries
            .iter()
            .any(|entry| entry.id == current && entry.current().is_err())
        {
            format!("{title}（不可用）")
        } else {
            title.clone()
        }
    }
}

#[derive(Default)]
struct Rows {
    sources: SourceLabels,
    languages: Vec<(String, String)>,
}

pub(super) struct PageIvars {
    owner: Weak<Delegate>,
    controls: OnceCell<Controls>,
    rows: RefCell<Rows>,
    current_id: RefCell<Option<String>>,
    current_language: RefCell<Option<String>>,
    draft: RefCell<Option<Choice>>,
}

// The root owns its controls and their native target, and weakly references the delegate.
define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = PageIvars]
    pub(super) struct Page;

    impl Page {
        #[unsafe(method(previewDictationSource:))]
        fn preview_action(&self, sender: &NSPopUpButton) {
            if let Some(owner) = self.ivars().owner.load()
                && (std::ptr::eq(sender, &*self.controls().source)
                    || std::ptr::eq(sender, &*self.controls().language))
            {
                self.refresh_from(&owner);
            }
        }

        #[unsafe(method(applyDictationSource:))]
        fn apply_action(&self, sender: &NSButton) {
            let draft = self.ivars().draft.borrow().clone();
            if let Some(owner) = self.ivars().owner.load()
                && std::ptr::eq(sender, &*self.controls().apply)
                && sender.isEnabled()
                && let Some(choice) = draft
                && picker::selected_id(&self.controls().source).as_deref() == Some(choice.id.as_str())
                && let Some(language) = picker::selected_id(&self.controls().language)
            {
                owner.review_source_choice(choice, Some(&language));
                self.refresh_from(&owner);
            }
        }
    }
);

impl Page {
    pub(super) fn build(owner: &Delegate, frame: NSRect) -> Retained<Self> {
        let mtm = owner.mtm();
        let page = Self::alloc(mtm).set_ivars(PageIvars {
            owner: Weak::from_retained(&owner.retain()),
            controls: OnceCell::new(),
            rows: RefCell::new(Rows::default()),
            current_id: RefCell::new(None),
            current_language: RefCell::new(None),
            draft: RefCell::new(None),
        });
        let page: Retained<Self> = unsafe { msg_send![super(page), initWithFrame: frame] };
        page.setAccessibilityIdentifier(Some(ns_string!("voiceport.sources")));
        let width = frame.size.width;
        let height = frame.size.height;
        let title = owner.label(&page, "转写来源", rect(0., height - 29., width, 28.), 21.);
        title.setFont(Some(&NSFont::systemFontOfSize_weight(21., unsafe {
            NSFontWeightSemibold
        })));
        let subtitle = owner.caption(&page, NEXT_DICTATION, rect(0., height - 67., width, 33.));
        let current = owner.label(
            &page,
            "当前来源：正在读取…",
            rect(0., height - 112., width, 31.),
            14.,
        );
        let picker_label = owner.label(&page, "查看来源", rect(0., height - 151., 80., 20.), 13.);
        picker_label.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
        let source = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            rect(84., height - 157., width - 84., 30.),
            false,
        );
        source.setAccessibilityLabel(Some(ns_string!("查看来源")));
        source.setAccessibilityIdentifier(Some(ns_string!("voiceport.sources.picker")));
        unsafe {
            source.setTarget(Some(&page));
            source.setAction(Some(sel!(previewDictationSource:)));
        }
        page.addSubview(&source);

        let language_label = owner.label(&page, "识别语言", rect(0., height - 185., 80., 20.), 13.);
        language_label.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
        let language = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            rect(84., height - 191., width - 84., 30.),
            false,
        );
        language.setAccessibilityLabel(Some(ns_string!("此来源的识别语言")));
        language.setAccessibilityIdentifier(Some(ns_string!("voiceport.sources.language")));
        unsafe {
            language.setTarget(Some(&page));
            language.setAction(Some(sel!(previewDictationSource:)));
        }
        page.addSubview(&language);

        let availability = owner.label(&page, "", rect(0., height - 238., width, 40.), 13.);
        let destination = owner.label(&page, "", rect(0., height - 282., width, 40.), 13.);
        let permission = owner.caption(&page, "", rect(0., height - 324., width, 36.));
        let apply = unsafe {
            NSButton::buttonWithTitle_target_action(
                ns_string!("用于下一轮听写"),
                Some(&page),
                Some(sel!(applyDictationSource:)),
                mtm,
            )
        };
        apply.setFrame(rect(0., height - 358., 166., 32.));
        apply.setAccessibilityIdentifier(Some(ns_string!("voiceport.sources.apply")));
        apply.setEnabled(false);
        page.addSubview(&apply);
        let refresh = owner.button(&page, "刷新", sel!(refreshModels:), 0., height - 398., 66.);
        let manage = owner.button(
            &page,
            "管理来源…",
            sel!(manageSources:),
            74.,
            height - 398.,
            104.,
        );
        let test = owner.button(
            &page,
            "测试各来源连通性与耗时…",
            sel!(testSource:),
            186.,
            height - 398.,
            202.,
        );
        for (button, id) in [
            (&refresh, ns_string!("voiceport.sources.refresh")),
            (&manage, ns_string!("voiceport.sources.manage")),
            (&test, ns_string!("voiceport.sources.test")),
        ] {
            button.setAccessibilityIdentifier(Some(id));
            button.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
            button.setEnabled(false);
        }

        let views: [&NSView; 8] = [
            &title,
            &subtitle,
            &current,
            &source,
            &language,
            &availability,
            &destination,
            &permission,
        ];
        for view in views {
            view.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewMinYMargin
                    | NSAutoresizingMaskOptions::ViewWidthSizable,
            );
        }
        apply.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
        let _ = page.ivars().controls.set(Controls {
            current,
            source,
            language,
            availability,
            destination,
            permission,
            apply,
            refresh,
            manage,
            test,
        });
        page.refresh_from(owner);
        page
    }

    fn controls(&self) -> &Controls {
        self.ivars().controls.get().expect("source page controls")
    }

    pub(super) fn key_views(&self) -> [&NSView; 6] {
        let controls = self.controls();
        [
            &controls.source,
            &controls.language,
            &controls.apply,
            &controls.refresh,
            &controls.manage,
            &controls.test,
        ]
    }

    pub(super) fn preview_source(&self, owner: &Delegate, id: &str) {
        self.refresh_from(owner);
        picker::select_id(&self.controls().source, id);
        self.refresh_from(owner);
        if let Some(window) = self.window() {
            window.makeFirstResponder(Some(&*self.controls().source));
        }
    }

    fn refresh_from(&self, owner: &Delegate) {
        if let Some(controller) = owner.ivars().controller.borrow().as_ref() {
            self.refresh(
                controller,
                !owner.settings_locked()
                    && !owner.ivars().quitting.get()
                    && owner.ivars().permission_rx.borrow().is_none()
                    && owner.ivars().pending_hotkey.borrow().is_none(),
            );
        }
    }

    pub(super) fn refresh(&self, controller: &Controller, idle: bool) {
        let controls = self.controls();
        let ivars = self.ivars();
        let current = &controller.source_id;
        let mut rows = ivars.rows.borrow_mut();
        if rows.sources.refresh(&controller.catalog, current) {
            let previous = picker::selected_id(&controls.source);
            picker::set_rows(&controls.source, &rows.sources.display);
            if !picker::select_id(&controls.source, previous.as_deref().unwrap_or(current)) {
                picker::select_id(&controls.source, current);
            }
        }
        let source_changed = ivars.current_id.borrow().as_ref() != Some(current);
        if source_changed {
            *ivars.current_id.borrow_mut() = Some(current.clone());
            picker::select_id(&controls.source, current);
        }
        let current_title = rows.sources.current_title(&controller.catalog, current);
        let current_language = language_title(&controller.language);
        set_text(
            &controls.current,
            &format!("当前来源：{current_title} · {current_language}"),
        );

        let id = picker::selected_id(&controls.source);
        let choice = id
            .as_deref()
            .and_then(|id| Choice::resolve(&controller.catalog, id));
        let language_changed =
            ivars.current_language.borrow().as_ref() != Some(&controller.language);
        if language_changed {
            ivars
                .current_language
                .replace(Some(controller.language.clone()));
        }
        let mut languages = Vec::new();
        if let Some(choice) = &choice {
            if !choice.supports(&controller.language) {
                languages.push((UNSELECTED_LANGUAGE.into(), CHOOSE_LANGUAGE.into()));
            }
            languages.extend(
                language::LANGUAGES
                    .iter()
                    .filter(|(code, _)| choice.supports(code))
                    .map(|(code, label)| ((*code).to_owned(), (*label).to_owned())),
            );
        }
        let draft_changed = choice.as_ref().map(|choice| &choice.id)
            != ivars.draft.borrow().as_ref().map(|choice| &choice.id);
        let previous_language = picker::selected_id(&controls.language);
        let refresh_languages = rows.languages != languages;
        if refresh_languages {
            picker::set_rows(&controls.language, &languages);
            rows.languages = languages;
        }
        if refresh_languages || source_changed || draft_changed || language_changed {
            let preferred = if source_changed || draft_changed || language_changed {
                &controller.language
            } else {
                previous_language.as_ref().unwrap_or(&controller.language)
            };
            if !picker::select_id(&controls.language, preferred) {
                picker::select_id(&controls.language, UNSELECTED_LANGUAGE);
            }
        }
        let selected = picker::selected_id(&controls.language);
        let selected_language = selected.as_deref().filter(|code| language::supported(code));
        let (availability, destination, permission) = describe(
            controller,
            id.as_deref(),
            choice.as_ref(),
            selected_language,
        );
        set_text(&controls.availability, &availability);
        set_text(
            &controls.destination,
            &format!("音频去向：{}", destination.summary()),
        );
        set_text(&controls.permission, permission);
        controls.source.setEnabled(!rows.sources.display.is_empty());
        controls
            .language
            .setEnabled(idle && !controller.discovering() && !rows.languages.is_empty());
        controls
            .refresh
            .setEnabled(idle && !controller.busy() && !controller.discovering());
        controls
            .manage
            .setEnabled(idle && !controller.busy() && !controller.discovering());
        controls
            .test
            .setEnabled((idle || controller.source_tests.busy()) && !controller.discovering());
        controls.apply.setEnabled(
            idle && choice.as_ref().is_some_and(|choice| {
                selected_language.is_some_and(|language| {
                    (choice.id != *current || language != controller.language)
                        && choice.matches(controller, language)
                })
            }),
        );
        *ivars.draft.borrow_mut() = choice;
    }
}

fn set_text(label: &NSTextField, text: &str) {
    let value = NSString::from_str(text);
    if *label.stringValue() != *value {
        label.setStringValue(&value);
        label.setToolTip(Some(&value));
    }
}

pub(super) fn language_title(code: &str) -> &str {
    language::LANGUAGES
        .iter()
        .find(|(id, _)| *id == code)
        .map_or("未知语言", |(_, label)| *label)
}

fn describe(
    controller: &Controller,
    id: Option<&str>,
    choice: Option<&Choice>,
    language: Option<&str>,
) -> (String, Destination, &'static str) {
    let destination = choice.map_or(Destination::Unknown, |choice| {
        Destination::for_session(&choice.source)
    });
    let availability = if controller.discovering() {
        "正在检查来源".into()
    } else if let Some(choice) = choice {
        match language.filter(|code| choice.supports(code)) {
            None => format!(
                "不支持当前语言（{}），请在上方选择兼容语言。",
                language_title(&controller.language)
            ),
            Some(code) if destination.requires_confirmation() => {
                format!("支持 {} · 连接状态未检测", language_title(code))
            }
            Some(code) => format!("支持 {}", language_title(code)),
        }
    } else {
        format!(
            "不可用 · {}",
            id.map_or(UNAVAILABLE, |id| controller.catalog.detail(id))
        )
    };
    let permission = match &destination {
        Destination::OnDevice => "许可：音频在本机处理。",
        Destination::ChatGpt | Destination::RemoteHttp(_) => "许可：切换时确认音频将发送到此服务。",
        Destination::LoopbackHttp(_) | Destination::ExternalProgram => {
            "许可：切换时确认音频将交给此服务或程序。对方可能转发音频。"
        }
        _ => "许可：请先修复来源配置，再确认音频去向。",
    };
    (format!("可用性：{availability}"), destination, permission)
}

impl Delegate {
    fn review_source_choice(&self, choice: Choice, language: Option<&str>) {
        self.workflow_dialog(|| {
            let (original_source, original_language) = {
                let slot = self.ivars().controller.borrow();
                let controller = slot.as_ref().ok_or(UNAVAILABLE)?;
                (controller.source_id.clone(), controller.language.clone())
            };
            let language = language.unwrap_or(&original_language);
            if !choice.supports(language) {
                return Err("所选来源不支持当前语言，请在「转写来源」页选择兼容语言。".into());
            }
            {
                let slot = self.ivars().controller.borrow();
                let controller = slot.as_ref().ok_or(UNAVAILABLE)?;
                if !choice.matches(controller, language) {
                    return Err(SOURCE_CHANGED.into());
                }
            }
            if original_source == choice.id && original_language == language {
                return Ok(());
            }
            let destination = Destination::for_session(&choice.source);
            let confirmed = !destination.requires_confirmation()
                || self
                    .workflow_alert(
                        "允许后续听写使用此来源？",
                        &format!(
                            "来源：{}\n来源标识：{}\n识别语言：{}\n\n{}\n\n{NEXT_DICTATION}",
                            choice.title,
                            choice.id,
                            language_title(language),
                            destination.details()
                        ),
                        &["确认切换", "取消"],
                    )
                    .runModal()
                    == NSAlertFirstButtonReturn;
            if self.ivars().quitting.get() {
                return Ok(());
            }
            let mut slot = self.ivars().controller.borrow_mut();
            let controller = slot.as_mut().ok_or(UNAVAILABLE)?;
            choice.apply(
                controller,
                confirmed,
                &original_source,
                &original_language,
                language,
                |c, id, language| self.save_recognition_choice(c, id, language),
            )?;
            Ok(())
        });
    }

    fn save_recognition_choice(
        &self,
        controller: &mut Controller,
        source: String,
        language: &str,
    ) -> Result<(), String> {
        let defaults = self.workflow_defaults();
        Self::sync_workflow_preferences(
            &defaults,
            &[
                (
                    ns_string!("transcriptionSource"),
                    NSString::from_str(&source),
                ),
                (ns_string!("language"), NSString::from_str(language)),
            ],
            || defaults.synchronize(),
        )?;
        controller.source_id = source;
        controller.language = language.into();
        self.ivars().legacy_language_invalid.set(false);
        Ok(())
    }

    /// The quick switch uses the same source review as the workbench.
    pub(super) fn request_dictation_source(&self, id: &str) {
        let choice = self
            .ivars()
            .controller
            .borrow()
            .as_ref()
            .and_then(|controller| Choice::resolve(&controller.catalog, id));
        if let Some(choice) = choice {
            self.review_source_choice(choice, None);
        }
    }
}
