use super::{
    Delegate,
    dictation_page::{Page, label, rect},
};
use crate::dictation_workflows::Workflows;
use crate::{
    controller::{Controller, VisibleTranscript},
    dictation_correction::add_correction,
};
use objc2::{DefinedClass, MainThreadOnly};
use objc2_app_kit::NSAlertFirstButtonReturn;
use objc2_foundation::{NSString, NSUserDefaults, ns_string};
use voiceport_control::TranscriptionState;

#[derive(PartialEq, Eq)]
struct Selection {
    generation: u64,
    bundle: String,
    original: String,
}

fn correction_selection(page: &Page, c: &Controller) -> Result<Selection, String> {
    let stale = "听写结果已变化，请重新选择原词。";
    let Some(VisibleTranscript::Final(generation)) = c.visible_transcript else {
        return Err(stale.into());
    };
    if c.busy() {
        return Err(stale.into());
    }
    let range = page
        .correction_range(generation, &c.transcript)
        .ok_or(stale)?;
    let context = if c.gui_dictation_receipt().is_some_and(|receipt| {
        receipt.generation == generation && receipt.transcription == TranscriptionState::Completed
    }) {
        c.gui_result_context()
    } else {
        &c.retained_gui_result()
            .filter(|result| {
                result.receipt.generation == generation
                    && result.receipt.transcription == TranscriptionState::Completed
            })
            .ok_or(stale)?
            .context
    };
    let bundle = context.correction_target()?.to_owned();
    let original =
        crate::dictation_correction::selected_word(&c.transcript, range.location, range.length)?;
    Ok(Selection {
        generation,
        bundle,
        original,
    })
}

impl Delegate {
    pub(in crate::app) fn correct_selected_word(&self) -> Result<(), String> {
        let page = self
            .ivars()
            .dictation_result
            .get()
            .ok_or("听写结果尚未就绪。")?;
        if !page.correction.isEnabled() {
            return Ok(());
        }
        let (selection, rules) = {
            let slot = self.ivars().controller.borrow();
            let c = slot.as_ref().ok_or("听写尚未就绪。")?;
            (correction_selection(page, c)?, c.workflows.rules.clone())
        };
        let alert = self.workflow_alert(
            "选词纠错",
            &format!("原目标应用（Bundle ID）\n{}\n\n保存到该应用的个人词典。下次在该应用听写且启用词典时，按转写后替换规则生效。", selection.bundle),
            &["确认保存", "取消"],
        );
        let mtm = self.mtm();
        let view = objc2_app_kit::NSView::initWithFrame(
            objc2_app_kit::NSView::alloc(mtm),
            rect(0., 0., 410., 170.),
        );
        label(mtm, &view, "原词", rect(0., 148., 410., 20.), 13.);
        self.workflow_text(&view, &selection.original, "原词", 93., 52., false);
        label(mtm, &view, "改词", rect(0., 67., 410., 20.), 13.);
        let replacement = self.workflow_text(&view, "", "改词", 0., 64., true);
        alert.setAccessoryView(Some(&view));
        alert.window().setInitialFirstResponder(Some(&replacement));
        let confirmed =
            alert.runModal() == NSAlertFirstButtonReturn && !self.ivars().quitting.get();
        let Some(candidate) = add_correction(
            &rules,
            Some(&selection.bundle),
            &selection.original,
            confirmed
                .then(|| replacement.string().to_string())
                .as_deref(),
        )?
        else {
            return Ok(());
        };
        let mut slot = self.ivars().controller.borrow_mut();
        let c = slot.as_mut().ok_or("听写尚未就绪。")?;
        if correction_selection(page, c)? != selection || c.workflows.rules != rules {
            return Err("听写结果或词典已变化，请重新确认。".into());
        }
        let mut preferences = c.workflows.clone();
        preferences.rules = candidate;
        page.show_feedback("");
        let defaults = self.workflow_defaults();
        save_correction(&mut c.workflows, preferences, &defaults, || {
            defaults.synchronize()
        })?;
        page.show_feedback("已保存到原应用词典。下次听写启用词典时生效。");
        Ok(())
    }
}

fn save_correction(
    current: &mut Workflows,
    candidate: Workflows,
    defaults: &NSUserDefaults,
    synchronize: impl Fn() -> bool,
) -> Result<(), String> {
    let encoded = serde_json::to_string(&candidate).map_err(|_| "无法保存纠错词条。")?;
    let key = ns_string!("dictationWorkflowsV1");
    Delegate::sync_workflow_preferences(
        defaults,
        &[(key, NSString::from_str(&encoded))],
        synchronize,
    )?;
    *current = candidate;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::AnyThread;
    use std::cell::Cell;

    #[test]
    fn correction_sync_publishes_rules_only_after_success_and_restores_on_failure() {
        let domain = NSString::from_str(&format!("voiceport.correction.{}", uuid::Uuid::new_v4()));
        let defaults =
            NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&domain)).unwrap();
        let key = ns_string!("dictationWorkflowsV1");
        let mut current = Workflows {
            rules: crate::dictation_dictionary::parse_rules("原词 → 旧词").unwrap(),
            ..Default::default()
        };
        let previous = serde_json::to_string(&current).unwrap();
        unsafe { defaults.setObject_forKey(Some(&NSString::from_str(&previous)), key) };
        let mut candidate = current.clone();
        candidate.rules =
            add_correction(&current.rules, Some("com.example.A"), "北经", Some("北京"))
                .unwrap()
                .unwrap();
        for rollback_ok in [true, false] {
            let calls = Cell::new(0);
            let result = save_correction(&mut current, candidate.clone(), &defaults, || {
                calls.set(calls.get() + 1);
                calls.get() == 2 && rollback_ok
            });
            assert!(result.is_err());
            assert_eq!(calls.get(), 2);
            assert_eq!(serde_json::to_string(&current).unwrap(), previous);
            assert_eq!(defaults.stringForKey(key).unwrap().to_string(), previous);
        }
        save_correction(&mut current, candidate, &defaults, || true).unwrap();
        assert_eq!(current.rules.len(), 2);
        assert_eq!(
            defaults.stringForKey(key).unwrap().to_string(),
            serde_json::to_string(&current).unwrap()
        );
        defaults.removePersistentDomainForName(&domain);
    }
}
