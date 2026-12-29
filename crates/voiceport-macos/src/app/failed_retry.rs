//! The model picker only stages a choice. Each attempt requires a separate confirmation.
use super::{
    Delegate, file_transcription::disambiguate_source_titles, picker,
    source_manager::destination::Destination,
};
use crate::{
    controller::{Controller, failed_retry::Choice},
    local_models::SessionSource,
};
use block2::RcBlock;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, rc::Retained};
use objc2_app_kit::{
    NSAccessibility, NSAlert, NSAlertSecondButtonReturn, NSAlertThirdButtonReturn,
    NSControlStateValueOn, NSModalPanelRunLoopMode, NSPopUpButton,
};
use objc2_foundation::{NSPoint, NSRect, NSRunLoop, NSSize, NSString, NSTimer};
use std::{ptr::NonNull, time::Instant};

fn confirmation(
    source: &SessionSource,
    title: &str,
    id: &str,
    language: &str,
) -> Option<(String, &'static str)> {
    let destination = Destination::for_session(source);
    if matches!(
        destination,
        Destination::Unknown | Destination::HttpNotConfigured
    ) {
        return None;
    }
    let action = if destination.requires_confirmation() {
        "同意发送并重试"
    } else {
        "本机重试"
    };
    let language = if language.is_empty() {
        "自动检测"
    } else {
        language
    };
    Some((
        format!(
            "音频去向：{}\n来源标识：{id}\n识别语言：{}\n\n将使用「{}」重新转写完整录音。结果仅在工作台显示原文，不自动输入或润色。",
            destination.summary(),
            language,
            title
        ),
        action,
    ))
}

fn retry_picker(mtm: MainThreadMarker, choices: &[Choice]) -> Retained<NSPopUpButton> {
    let control = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        NSRect::new(NSPoint::ZERO, NSSize::new(360., 30.)),
        false,
    );
    control.setAccessibilityLabel(Some(&NSString::from_str("重试转写来源")));
    let mut rows = vec![(String::new(), "请选择转写模型或来源".into())];
    rows.extend(
        choices
            .iter()
            .map(|choice| (choice.id.clone(), choice.title.clone())),
    );
    disambiguate_source_titles(&mut rows);
    picker::set_rows(&control, &rows);
    control
}

fn choice_for_id(choices: Vec<Choice>, selected: Option<String>) -> Option<Choice> {
    let id = selected.filter(|id| !id.is_empty())?;
    choices.into_iter().find(|choice| choice.id == id)
}

fn confirmation_alert(mtm: MainThreadMarker, choice: &Choice) -> Option<Retained<NSAlert>> {
    let (details, action) =
        confirmation(&choice.source, &choice.title, &choice.id, &choice.language)?;
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("重试本轮转写？"));
    alert.setInformativeText(&NSString::from_str(&details));
    alert.addButtonWithTitle(&NSString::from_str("取消并清理"));
    alert.addButtonWithTitle(&NSString::from_str(action));
    Some(alert)
}

fn picker_details(hint: &str) -> String {
    format!("{hint}\n取消将清理本机录音。")
}

fn retention_notice(until: Instant, now: Instant) -> String {
    if now >= until {
        return "本轮录音已到期，无法再重试。".into();
    }
    let seconds = (until - now).as_secs();
    let remaining = match seconds {
        0 => "不足 1 秒".into(),
        1..=59 => format!("{seconds} 秒"),
        _ => format!("{} 分 {} 秒", seconds / 60, seconds % 60),
    };
    format!("录音剩余保留时间 {remaining}。到期将中止重试，失败不会续期。")
}

fn update_deadline(
    alert: &NSAlert,
    picker: Option<&NSPopUpButton>,
    details: &str,
    until: Instant,
    now: Instant,
) {
    let text = format!("{details}\n\n{}", retention_notice(until, now));
    if alert.informativeText().to_string() != text {
        alert.setInformativeText(&NSString::from_str(&text));
        let enabled = now < until;
        alert.buttons().objectAtIndex(1).setEnabled(enabled);
        if let Some(picker) = picker {
            picker.setEnabled(enabled);
        }
        alert.layout();
    }
}

fn run_with_deadline(alert: &NSAlert, picker: Option<&NSPopUpButton>, until: Instant) -> bool {
    let details = alert.informativeText().to_string();
    let panel = alert.retain();
    let picker = picker.map(Message::retain);
    let update =
        move || update_deadline(&panel, picker.as_deref(), &details, until, Instant::now());
    update();
    let tick = RcBlock::new(move |_: NonNull<NSTimer>| update());
    // The modal run loop invokes the block on the main thread until the alert closes.
    let timer = unsafe {
        let timer = NSTimer::timerWithTimeInterval_repeats_block(0.25, true, &tick);
        NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSModalPanelRunLoopMode);
        timer
    };
    let accepted = alert.runModal() == NSAlertSecondButtonReturn;
    timer.invalidate();
    accepted && Instant::now() < until
}

fn discard_retry(c: &mut Controller, generation: u64) -> Option<&'static str> {
    c.poll_failed_retry();
    let (current, recording) = c.gui_failed_recording().or_else(|| c.comparison_offer())?;
    if current != generation {
        return None;
    }
    let expected = std::sync::Arc::downgrade(recording);
    c.discard_gui_recording(generation, &expected)
}

impl Delegate {
    pub(super) fn choose_failed_retry(&self, generation: u64) {
        if self
            .ivars()
            .controller
            .borrow()
            .as_ref()
            .is_some_and(|c| c.comparison().is_some() && c.state.accepts(generation))
        {
            self.show_comparison(generation);
            return;
        }
        let mut choices = Vec::new();
        let mut hint = "";
        self.with_controller(|c| {
            choices = c.retry_choices(generation);
            hint = c.fallback_hint();
        });
        choices.retain(|choice| {
            confirmation(&choice.source, &choice.title, &choice.id, &choice.language).is_some()
        });
        let Some(until) = choices.first().map(|choice| choice.until) else {
            self.retry_feedback("录音或转写来源已不可用，请检查本轮状态。");
            return;
        };
        let picker = retry_picker(self.mtm(), &choices);
        let alert = NSAlert::new(self.mtm());
        let second = choices[0].second;
        let title = if second {
            "选择第二个模型"
        } else {
            "选择本轮重试来源"
        };
        alert.setMessageText(&NSString::from_str(title));
        let mut details = picker_details(hint);
        let compare = if second {
            alert.setAccessoryView(Some(&picker));
            None
        } else {
            details.push_str("\n对照时，第一稿完成后仅在原五分钟期限内暂留录音。选择第二个模型后须再次确认去向。普通重试成功后立即清理。");
            let view = self.workflow_view(66.);
            picker.setFrameOrigin(NSPoint::new(0., 35.));
            view.addSubview(&picker);
            let check = self.workflow_checkbox(&view, "对照两次转写", false, 0.);
            alert.setAccessoryView(Some(&view));
            Some(check)
        };
        alert.setInformativeText(&NSString::from_str(&details));
        alert.addButtonWithTitle(&NSString::from_str("取消并清理"));
        alert.addButtonWithTitle(&NSString::from_str("查看去向"));
        if !run_with_deadline(&alert, Some(&picker), until) {
            self.cancel_failed_retry(generation);
            return;
        }
        let Some(choice) = choice_for_id(choices, picker::selected_id(&picker)) else {
            self.retry_feedback("请先选择转写来源。");
            return;
        };
        let Some(confirm) = confirmation_alert(self.mtm(), &choice) else {
            return;
        };
        if !run_with_deadline(&confirm, None, choice.until) {
            self.cancel_failed_retry(generation);
            return;
        }
        if self.settings_locked() || self.ivars().quitting.get() {
            return;
        }
        let mut started = false;
        let compare = compare.is_some_and(|check| check.state() == NSControlStateValueOn);
        self.with_controller(|c| {
            started = if compare {
                c.retry_choice_with_comparison(choice, true)
            } else {
                c.retry_choice(choice)
            }
        });
        if !started {
            self.retry_feedback("录音或来源已变化，未启动重试。请重新检查。");
        }
    }

    fn show_comparison(&self, generation: u64) {
        self.workflow_dialog(|| {
            let view = self.workflow_view(342.);
            let detail = {
                let controller = self.ivars().controller.borrow();
                let Some(c) = controller.as_ref() else {
                    return Ok(());
                };
                let Some(pair) = c.comparison().filter(|_| c.state.accepts(generation)) else {
                    return Ok(());
                };
                let changes =
                    crate::controller::failed_retry::diff::changes(&pair.first, &c.transcript);
                for (title, body, y, ranges) in [
                    (
                        format!("原稿 · 第一次识别原文 · {}", pair.first_source),
                        pair.first.as_str(),
                        178.,
                        &changes.first,
                    ),
                    (
                        format!(
                            "重试稿 · 第二次识别原文 · {}",
                            c.gui_result_context().source_id()
                        ),
                        c.transcript.as_str(),
                        0.,
                        &changes.second,
                    ),
                ] {
                    self.label(
                        &view,
                        &title,
                        super::dictation_page::rect(0., y + 142., 410., 22.),
                        13.,
                    );
                    let text = self.workflow_text(&view, body, &title, y, 140., false);
                    super::dictation_page::highlight_changes(&text, ranges);
                }
                if pair.first == c.transcript {
                    "两次识别原文相同。"
                } else {
                    "高亮处为变化的文字。复制保留所选稿件的完整原文。"
                }
            };
            let alert =
                self.workflow_alert("对照两次转写", detail, &["关闭", "复制原稿", "复制重试稿"]);
            alert.setAccessoryView(Some(&view));
            let first = match alert.runModal() {
                response if response == NSAlertSecondButtonReturn => true,
                response if response == NSAlertThirdButtonReturn => false,
                _ => return Ok(()),
            };
            let mut copied = None;
            self.with_controller(|c| {
                copied = c.copy_comparison(generation, first, |text| self.copy_dictation_text(text))
            });
            self.retry_feedback(match copied {
                Some(true) if first => "已复制原稿。",
                Some(true) => "已复制重试稿。",
                Some(false) => "复制失败，请重试。",
                None => "本轮结果已变化，请重新检查。",
            });
            Ok(())
        });
    }

    fn cancel_failed_retry(&self, generation: u64) {
        if self.ivars().quitting.get() {
            return;
        }
        let mut feedback = None;
        self.with_controller(|c| feedback = discard_retry(c, generation));
        if let Some(message) = feedback {
            self.retry_feedback(message);
        }
    }

    fn retry_feedback(&self, message: &str) {
        if let Some(page) = self.ivars().dictation_result.get() {
            page.show_feedback(message);
        }
    }
}

#[cfg(debug_assertions)]
pub(super) fn isolated_regression(mtm: MainThreadMarker) {
    use crate::controller::failed_retry::fixture::collision;
    use crate::local_models::{CHATGPT, WHISPER, title};

    let mut fixture = collision();
    let generation = fixture.generation;
    let choices = fixture.controller.retry_choices(generation);
    let control = retry_picker(mtm, &choices);
    let alert = NSAlert::new(mtm);
    alert.setAccessoryView(Some(&control));
    alert.addButtonWithTitle(&NSString::from_str("取消并清理"));
    let next = alert.addButtonWithTitle(&NSString::from_str("查看去向"));
    let until = choices[0].until;
    let hint = fixture.controller.fallback_hint();
    let details = picker_details(hint);
    alert.setInformativeText(&NSString::from_str(&details));
    update_deadline(
        &alert,
        Some(&control),
        &details,
        until,
        until - std::time::Duration::from_millis(1),
    );
    let text = alert.informativeText().to_string();
    assert!(text.contains(hint) && text.contains("不足 1 秒"));
    assert!(!text.contains("5 分钟"));
    assert!(control.isEnabled() && next.isEnabled());
    update_deadline(&alert, Some(&control), &details, until, until);
    let text = alert.informativeText().to_string();
    assert!(text.contains(hint) && text.contains("已到期"));
    assert!(!control.isEnabled() && !next.isEnabled());
    assert!(alert.buttons().objectAtIndex(0).isEnabled());
    assert_eq!(control.numberOfItems(), 4);
    assert_eq!(
        control.titleOfSelectedItem().unwrap().to_string(),
        "请选择转写模型或来源"
    );
    assert!(choice_for_id(choices, picker::selected_id(&control)).is_none());
    let custom_title = format!("{} · custom", title(WHISPER));
    for (index, (id, label, destination, action)) in [
        (WHISPER, title(WHISPER), "本机模型", "本机重试"),
        (
            CHATGPT,
            title(CHATGPT),
            "远端服务 · ChatGPT",
            "同意发送并重试",
        ),
        (
            "custom",
            custom_title.as_str(),
            "远端 HTTP · https://example.invalid",
            "同意发送并重试",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let item = control.itemAtIndex(index as isize + 1).unwrap();
        assert_eq!(item.title().to_string(), label);
        control.selectItem(Some(&item));
        let choices = fixture.controller.retry_choices(generation);
        let choice = choice_for_id(choices, picker::selected_id(&control)).unwrap();
        assert_eq!(choice.id, id);
        let alert = confirmation_alert(mtm, &choice).unwrap();
        let details = alert.informativeText().to_string();
        assert!(details.starts_with(&format!("音频去向：{destination}\n")));
        assert!(!details.contains("synthetic") && !details.contains("/path"));
        assert_eq!(
            alert.buttons().objectAtIndex(0).title().to_string(),
            "取消并清理"
        );
        assert_eq!(alert.buttons().objectAtIndex(1).title().to_string(), action);
        fixture.assert_no_job();
    }
    // A removed row must neither resolve by position nor start from a stale confirmation.
    let stale = choice_for_id(
        fixture.controller.retry_choices(generation),
        picker::selected_id(&control),
    )
    .unwrap();
    fixture
        .controller
        .catalog
        .entries
        .retain(|entry| entry.id != "custom");
    assert!(
        choice_for_id(
            fixture.controller.retry_choices(generation),
            picker::selected_id(&control)
        )
        .is_none()
    );
    assert!(!fixture.controller.retry_choice(stale));
    assert!(!picker::select_id(&control, "missing"));
    assert!(
        choice_for_id(
            fixture.controller.retry_choices(generation),
            picker::selected_id(&control)
        )
        .is_none()
    );
    fixture.assert_no_job();

    // Both dialogs use the same cancellation path. Revoke even a staged remote choice.
    for staged in [false, true] {
        let mut fixture = collision();
        let generation = fixture.generation;
        let choices = fixture.controller.retry_choices(generation);
        let control = retry_picker(mtm, &choices);
        if staged {
            assert!(picker::select_id(&control, CHATGPT));
        }
        let choice = choice_for_id(choices, picker::selected_id(&control));
        assert_eq!(choice.is_some(), staged);
        assert!(discard_retry(&mut fixture.controller, generation).is_some());
        assert!(fixture.controller.gui_failed_recording().is_none());
        if let Some(choice) = choice {
            assert!(!fixture.controller.retry_choice(choice));
        }
        fixture.assert_no_job();
    }
    println!(
        "native failed retry: duplicate titles, stable IDs, destinations, cancellation and stale choices passed"
    );
}

#[test]
fn retry_notice_tracks_the_same_deadline_at_each_stage() {
    use std::time::Duration;
    let start = Instant::now();
    let until = start + Duration::from_secs(300);
    for (elapsed, expected) in [
        (Duration::ZERO, "5 分 0 秒"),
        (Duration::from_secs(241), "59 秒"),
        (Duration::from_millis(299_999), "不足 1 秒"),
    ] {
        let text = retention_notice(until, start + elapsed);
        assert!(text.contains(expected) && text.contains("到期将中止重试"));
    }
    assert!(retention_notice(until, until).contains("已到期"));
}

#[test]
fn colliding_retry_titles_resolve_only_by_id() {
    use crate::controller::failed_retry::fixture::collision;
    use crate::local_models::{CHATGPT, WHISPER};

    let mut fixture = collision();
    let choices = fixture.controller.retry_choices(fixture.generation);
    assert_eq!(
        choices
            .iter()
            .map(|choice| choice.id.as_str())
            .collect::<Vec<_>>(),
        [WHISPER, CHATGPT, "custom"]
    );
    assert_eq!(choices[0].title, choices[2].title);
    for id in [None, Some(""), Some("removed")] {
        let choices = fixture.controller.retry_choices(fixture.generation);
        assert!(choice_for_id(choices, id.map(String::from)).is_none());
    }
    let choice = choice_for_id(choices, Some(CHATGPT.into())).unwrap();
    assert_eq!(choice.source, SessionSource::ChatGpt);
    fixture.assert_no_job();
}

#[test]
fn same_origin_retry_shows_each_id_and_cancel_sends_nothing() {
    use crate::controller::failed_retry::fixture::same_origin;

    for id in ["custom", "other"] {
        let mut fixture = same_origin();
        let generation = fixture.generation;
        let c = &mut fixture.controller;
        let choice = choice_for_id(c.retry_choices(generation), Some(id.into())).unwrap();
        let (text, action) =
            confirmation(&choice.source, &choice.title, &choice.id, &choice.language).unwrap();
        assert_eq!(action, "同意发送并重试");
        assert!(text.contains("音频去向：远端 HTTP · https://example.invalid\n"));
        assert!(text.contains(&format!("来源标识：{id}\n")));
        assert!(text.contains(&choice.title));
        assert!(!text.contains("path") && !text.contains("key=") && !text.contains("synthetic"));
        assert!(discard_retry(c, generation).is_some());
        assert!(!c.retry_choice(choice));
        fixture.assert_no_job();
    }
}

#[test]
fn external_retry_requires_the_actual_destination_without_disclosing_secrets() {
    use crate::plugins::{HTTP, Source, Store};
    let plugin = Store::default().plugin(HTTP).unwrap();
    for language in ["zh", "ja"] {
        let (chat, action) =
            confirmation(&SessionSource::ChatGpt, "ChatGPT", "chatgpt", language).unwrap();
        assert_eq!(action, "同意发送并重试");
        assert!(chat.contains("远端服务 · ChatGPT"));
        assert!(chat.contains(language));
    }
    for endpoint in [
        "https://example.invalid/path?key=synthetic",
        "http://127.0.0.1:8/path?key=synthetic",
        "",
    ] {
        let source = SessionSource::Plugin(Box::new(crate::plugin_runtime::Snapshot {
            source: Source {
                id: "fixture".into(),
                name: "Fixture".into(),
                plugin_id: plugin.id.clone(),
                plugin_version: plugin.version.clone(),
                enabled: true,
                config: [("endpoint".into(), endpoint.into())].into(),
                credential_refs: Default::default(),
            },
            manifest: plugin.clone(),
            secrets: None,
        }));
        let prompt = confirmation(&source, "Fixture", "fixture", "zh");
        if endpoint.is_empty() {
            assert!(prompt.is_none());
            continue;
        }
        let (text, action) = prompt.unwrap();
        assert_eq!(action, "同意发送并重试");
        assert!(text.contains(endpoint.split("/path").next().unwrap()));
        assert!(!text.contains("synthetic") && !text.contains("/path"));
    }
}
