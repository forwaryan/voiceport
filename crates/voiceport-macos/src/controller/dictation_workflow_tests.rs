//! Exercise production start admission and completion with a synthetic worker.
use super::*;

pub(super) fn trace_scope() -> (tempfile::TempDir, voiceport_control::trace::Journal) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .unwrap();
    let journal = voiceport_control::trace::Journal::for_socket_in(
        &dir.path().join("control.sock"),
        &dir.path().join("diagnostics"),
    );
    (dir, journal)
}

pub(super) fn complete(c: &mut Controller, generation: u64, original: &str) {
    complete_with_processing(c, generation, original, None);
}

fn complete_with_processing(
    c: &mut Controller,
    generation: u64,
    original: &str,
    processed: Option<Result<String, TextProcessingFailure>>,
) {
    let (jobs, _incoming) = mpsc::sync_channel(1);
    let (outgoing, results) = mpsc::channel();
    c.worker = Some(Worker { jobs, results });
    c.active = Some(ActiveJob {
        text_receipt: None,
        generation,
        cancel: CancellationToken::new(),
        custody: Custody::default(),
        _recording: None,
    });
    outgoing
        .send(Completion {
            processed: c.recorded_output.prepare_text(original, |_| processed),
            generation,
            elapsed: None,
            result: Ok(original.into()),
        })
        .unwrap();
    c.poll();
    assert_eq!(c.state.phase, Phase::Ready);
}

#[test]
fn text_processing_preserves_original_and_blocks_delivery_on_failure() {
    for success in [true, false] {
        let mut c = Controller::new();
        c.workflows.output_rules.trim_edges = true;
        let (generation, _) = c
            .prepare_start_with(StartProfile::gui(None), false, |_| unreachable!())
            .unwrap();
        c.capture_started(generation, false, None, None);
        assert!(c.state.transcribe());
        c.allow_delivery = true;
        let processed = if success {
            Ok(" 整理后的文字。 ".into())
        } else {
            Err(TextProcessingFailure::Http { http_status: 503 })
        };
        complete_with_processing(&mut c, generation, " 原始文字 ", Some(processed));
        if success {
            assert_eq!(c.transcript, "整理后的文字。");
            assert_eq!(c.raw_transcript.as_deref(), Some(" 原始文字 "));
        } else {
            assert_eq!(c.transcript, " 原始文字 ");
            assert!(!c.allow_delivery);
            assert!(c.message.contains("未自动输入"));
            assert_eq!(
                c.app_source_issue(),
                Some(("文字处理失败", c.message.as_str()))
            );
        }
    }
}

#[cfg(debug_assertions)]
#[test]
fn text_processing_without_history_preserves_manual_recovery_and_skips_history() {
    use crate::controller::recent_dictations::fixture::SyntheticDictations;

    use voiceport_control::trace::{CopyKind, Evidence, history};
    let original = "synthetic-private-text。听写结束。";
    for without_history in [true, false] {
        for (failure, reason) in [
            (None, None),
            (
                Some(TextProcessingFailure::Http { http_status: 503 }),
                Some("http"),
            ),
            (Some(TextProcessingFailure::Timeout), Some("timeout")),
            (Some(TextProcessingFailure::Refused), Some("refused")),
        ] {
            let success = failure.is_none();
            let mut rig = SyntheticDictations::new();
            rig.controller.workflows.output_rules.stop_phrase =
                Some(crate::dictation_output::StopPhrase::Chinese);
            let (_dir, journal) = trace_scope();
            rig.controller.gui_traces.bind(journal.clone());
            let (generation, target) = if without_history {
                rig.begin_without_history(!success)
            } else {
                rig.begin(true, !success)
            };
            let c = &mut rig.controller;
            let processed = failure.map_or_else(|| Ok("整理结果。".into()), Err);
            complete_with_processing(c, generation, original, Some(processed));
            assert_eq!(c.gui_result_context.without_history, without_history);
            assert_eq!(c.gui_result_context.text_issue.is_some(), !success);
            assert_eq!(c.transcript, if success { "整理结果。" } else { original });
            assert_eq!(c.raw_transcript.as_deref(), success.then_some(original));
            assert!(c.has_unretrieved_dictation_text());
            assert_eq!(c.has_unretrieved_raw_transcript(), success);
            if without_history {
                assert!(!c.has_latest_result());
                assert!(!c.has_recent_dictations());
                assert_eq!(
                    c.copy_latest_with(|_| unreachable!()).error.unwrap().code,
                    "not_found"
                );
            }
            let receipt = c.gui_dictation_receipt().unwrap();
            assert_eq!(receipt.transcription, TranscriptionState::Completed);
            assert_eq!(receipt.delivery.submitted_operations, 0);
            assert_eq!(receipt.delivery.confirmed_operations, 0);
            assert_eq!(target.borrow().writes, 0);
            let id = c.trace_id(generation).unwrap();
            let before = history::dictation(&journal.records().unwrap());
            assert_eq!(before[0].failed, !success);
            if success {
                c.record_raw_copy(generation, original);
                assert!(!c.has_unretrieved_raw_transcript());
            } else {
                if without_history {
                    c.record_final_copy(generation, original);
                } else {
                    assert_eq!(
                        c.copy_latest_with(|text| {
                            assert_eq!(text, original);
                            false
                        })
                        .error
                        .unwrap()
                        .code,
                        "clipboard_error"
                    );
                    let first = history::dictation(&journal.query(id).unwrap().events);
                    assert!(first[0].failed);
                    assert_eq!(first[0].copy, Some((CopyKind::Final, TraceOutcome::Failed)));
                    assert_eq!(first[0].stage, "text_processing");
                    assert_eq!(first[0].reason, reason);
                    assert_eq!(
                        c.gui_dictation_receipt().unwrap().delivery,
                        receipt.delivery
                    );
                    assert!(c.copy_latest_with(|text| text == original).error.is_none());
                }
                assert!(!c.has_unretrieved_dictation_text());
            }
            assert_eq!(
                c.gui_dictation_receipt().unwrap().delivery,
                receipt.delivery
            );
            assert_eq!(target.borrow().writes, 0);
            let events = journal.query(id).unwrap().events;
            assert!(events.iter().all(|row| row.generation == generation));
            assert!(events.iter().any(|row| matches!(
                row.evidence,
                Evidence::Operation(TraceEvent::Transcription {
                    state: TranscriptionState::Completed,
                    failure: None,
                    ..
                })
            )));
            assert!(events.iter().any(|row| matches!(
                row.evidence,
                Evidence::Operation(TraceEvent::ResultReady {
                    kind: ResultKind::Final
                })
            )));
            let failures: Vec<_> = events
                .iter()
                .filter_map(|row| match row.evidence {
                    Evidence::Operation(TraceEvent::TextProcessingFailed { failure }) => {
                        Some(failure)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(failures, failure.as_slice());
            let entries = history::dictation(&events);
            let row = &entries[0];
            assert_eq!(row.failed, !success);
            assert_eq!(
                row.stage,
                if success { "copied" } else { "text_processing" }
            );
            assert_eq!(
                row.copy,
                Some((
                    if success {
                        CopyKind::Raw
                    } else {
                        CopyKind::Final
                    },
                    TraceOutcome::Completed
                ))
            );
            if !success {
                assert_eq!(row.reason, reason);
                assert_eq!(
                    row.text_processing_http_status,
                    (reason == Some("http")).then_some(503)
                );
            }
            let saved = std::fs::read_to_string(journal.current_path()).unwrap();
            for private in [
                original,
                "synthetic-private-text",
                "整理结果",
                "synthetic-key",
                crate::text_processing::ENDPOINT,
            ] {
                assert!(!saved.contains(private));
            }
        }
    }
}

#[test]
fn text_processing_invalid_settings_block_gui_but_never_pinned_capture() {
    let mut c = Controller::new();
    c.text_processing = crate::text_processing::Policy::Invalid;
    assert!(
        c.prepare_start_with(StartProfile::gui(None), false, |_| unreachable!())
            .is_none()
    );
    assert!(c.message.contains("文字处理设置无效"));
    assert!(
        c.prepare_start_with(
            StartProfile::Pinned(SessionSource::ChatGpt, "zh".into()),
            false,
            |_| unreachable!()
        )
        .is_some()
    );
    assert!(c.recorded_text_processing.is_none());
}

#[test]
fn dictation_workflow_frozen_gui_profile_preserves_original_and_keeps_cli_literal() {
    use crate::dictation_dictionary::parse_rules;

    let mut c = Controller::new();
    c.workflows.rules = parse_rules("北经 → 北京\nvp → VoicePort").unwrap();
    c.workflows.dictionary_enabled = true;
    const ORIGINAL: &str = "  北经的vp🙂\r\n第二行 \r\n听写结束。";
    for gui in [true, false] {
        c.workflows.output_rules.stop_phrase = Some(crate::dictation_output::StopPhrase::Chinese);
        c.workflows.output_rules.trim_edges = true;
        c.workflows.output_rules.normalize_newlines = true;
        assert!(c.state.can_start());
        c.language = "zh".into();
        let profile = if gui {
            StartProfile::gui(None)
        } else {
            StartProfile::Pinned(SessionSource::ChatGpt, "zh".into())
        };
        let (generation, _) = c
            .prepare_start_with(profile, false, |_| {
                panic!("panel-only session cannot capture an input target")
            })
            .unwrap();
        if !gui {
            assert_eq!(c.raw_transcript.as_deref(), Some(ORIGINAL));
        }
        c.capture_started(generation, false, None, None);
        assert!(c.raw_transcript.is_none());
        assert!(c.state.transcribe());
        c.workflows.rules = parse_rules("北经 → 南京\nvp → later").unwrap();
        c.workflows.output_rules = Default::default();
        c.source_id = "later-source".into();
        c.language = "en".into();
        assert_eq!(c.recorded_source, SessionSource::ChatGpt);
        assert_eq!(c.recorded_language, "zh");

        complete(&mut c, generation, ORIGINAL);
        if gui {
            assert_eq!(c.transcript, "北京的VoicePort🙂\n第二行");
            assert_eq!(c.raw_transcript.as_deref(), Some(ORIGINAL));
        } else {
            assert_eq!(c.transcript, ORIGINAL);
            assert!(c.raw_transcript.is_none());
        }
    }
}

#[test]
fn dictation_workflow_whitespace_preserves_asr_until_explicitly_trimmed() {
    use crate::dictation_output::StopPhrase;

    let raw = " \n";
    for stop_phrase in [None, Some(StopPhrase::Chinese)] {
        for trim_edges in [false, true] {
            let mut c = Controller::new();
            c.workflows.output_rules.stop_phrase = stop_phrase;
            c.workflows.output_rules.trim_edges = trim_edges;
            let (generation, _) = c
                .prepare_start_with(StartProfile::gui(None), false, |_| unreachable!())
                .unwrap();
            c.capture_started(generation, false, None, None);
            assert!(c.state.transcribe());
            complete_with_processing(
                &mut c,
                generation,
                raw,
                Some(Err(TextProcessingFailure::Local)),
            );
            assert_eq!(c.transcript, if trim_edges { "" } else { raw });
            assert!(c.visible_transcript.is_none());
            assert!(!c.has_unretrieved_raw_transcript());
            assert!(c.gui_result_context.text_issue.is_none());
            assert_eq!(
                c.gui_dictation_receipt().unwrap().transcription,
                TranscriptionState::Empty
            );
        }
    }
}

#[test]
fn dictation_workflow_stop_phrase_only_has_no_retrievable_raw_text() {
    use crate::dictation_output::StopPhrase;

    let mut c = Controller::new();
    for (phrase, raw, expected) in [
        (StopPhrase::Chinese, "听写结束。", ""),
        (StopPhrase::Chinese, "  听写结束！ ", ""),
        (StopPhrase::English, "\n END DICTATION! ", ""),
        (StopPhrase::English, "end dictation", ""),
        (StopPhrase::Chinese, "听写结束。听写结束。", "听写结束。"),
        (
            StopPhrase::English,
            "end dictation. END DICTATION!",
            "end dictation.",
        ),
        (StopPhrase::Chinese, "正文。听写结束。", "正文。"),
    ] {
        c.workflows.output_rules.stop_phrase = Some(phrase);
        let (generation, _) = c
            .prepare_start_with(StartProfile::gui(None), false, |_| {
                panic!("panel-only session cannot capture an input target")
            })
            .unwrap();
        c.capture_started(generation, false, None, None);
        assert!(c.state.transcribe());
        complete(&mut c, generation, raw);
        assert_eq!(c.transcript, expected);
        assert_eq!(
            c.raw_transcript.as_deref(),
            (!expected.is_empty()).then_some(raw)
        );
        assert_eq!(c.has_unretrieved_raw_transcript(), !expected.is_empty());
        assert_eq!(c.visible_transcript.is_some(), !expected.is_empty());
    }
}

#[test]
fn rejected_start_keeps_corrected_result_and_copy_receipts_on_the_original_generation() {
    let mut c = Controller::new();
    c.workflows.dictionary_enabled = true;
    c.workflows.rules = crate::dictation_dictionary::parse_rules("北经 → 北京").unwrap();
    let (generation, _) = c
        .prepare_start_with(StartProfile::gui(None), false, |_| unreachable!())
        .unwrap();
    c.capture_started(generation, false, None, None);
    assert!(c.state.transcribe());
    complete(&mut c, generation, "北经");

    c.reject_start("目标应用发生变化。");
    let rejected = c.gui_dictation_receipt().unwrap();
    assert_eq!(rejected.transcription, TranscriptionState::NotStarted);
    assert_ne!(rejected.generation, generation);
    assert_eq!(
        c.retained_gui_result().unwrap().receipt.generation,
        generation
    );
    assert_eq!(c.transcript, "北京");
    assert_eq!(c.raw_transcript.as_deref(), Some("北经"));
    assert_eq!(c.raw_transcript_generation(), generation);

    c.record_final_copy(rejected.generation, "北京");
    c.record_raw_copy(rejected.generation, "北经");
    c.record_raw_copy(generation, "北京");
    assert!(c.has_unretrieved_dictation_text());
    assert!(c.has_unretrieved_raw_transcript());
    c.record_final_copy(generation, "北京");
    assert!(!c.has_unretrieved_dictation_text());
    assert!(c.has_unretrieved_raw_transcript());
    c.record_raw_copy(generation, "北经");
    assert!(!c.has_unretrieved_raw_transcript());
}

#[test]
fn app_rules_gui_start_freezes_scene_or_global_output_only() {
    use crate::{
        dictation_dictionary::parse_rules, dictation_output::OutputRules,
        dictation_workflows::Preset,
    };

    let editor = ApplicationTarget {
        pid: 1,
        bundle: "com.example.Editor".into(),
    };
    let different_case = ApplicationTarget {
        bundle: "com.example.editor".into(),
        ..editor.clone()
    };
    let own = ApplicationTarget {
        pid: std::process::id() as i32,
        ..editor.clone()
    };
    const ORIGINAL: &str = "  vp\r\n🙂  ";
    const GLOBAL: &str = "  VoicePort\n🙂  ";
    for (gui, enabled, target, expected, rule) in [
        (true, true, Some(&editor), "vp\r\n🙂", Some("场景「编辑」")),
        (true, true, None, GLOBAL, Some("全局规则")),
        (true, true, Some(&different_case), GLOBAL, Some("全局规则")),
        (true, true, Some(&own), GLOBAL, Some("全局规则")),
        (true, false, Some(&editor), "  EditorPort\n🙂  ", None),
        (false, true, Some(&editor), ORIGINAL, None),
    ] {
        let mut c = Controller::new();
        c.workflows.rules =
            parse_rules("vp → VoicePort\n[com.example.Editor]\nvp → EditorPort").unwrap();
        c.workflows.dictionary_enabled = true;
        c.workflows.output_rules.normalize_newlines = true;
        c.workflows
            .add_preset(Preset {
                name: "编辑".into(),
                source_id: "unavailable-fixture-source".into(),
                language: "ja".into(),
                dictionary_enabled: false,
                output_rules: OutputRules {
                    trim_edges: true,
                    ..Default::default()
                },
            })
            .unwrap();
        c.workflows.app_rules.enabled = enabled;
        c.workflows
            .app_rules
            .assign(&editor.bundle, "编辑", &c.workflows.presets)
            .unwrap();
        c.language = "zh".into();
        let profile = if gui {
            StartProfile::gui(target)
        } else {
            StartProfile::Pinned(SessionSource::ChatGpt, "zh".into())
        };
        let (generation, _) = c
            .prepare_start_with(profile, false, |_| {
                panic!("panel-only session cannot capture an input target")
            })
            .unwrap();
        assert_eq!(c.active_app_rule(), rule);
        // Change the binding, switches and dictionary before either preview or final text.
        c.workflows = Workflows::default();
        c.source_id = "later-source".into();
        c.language = "en".into();
        c.capture_started(generation, false, None, None);
        assert_eq!(c.active_app_rule(), rule);
        assert_eq!(c.recorded_source, SessionSource::ChatGpt);
        assert_eq!(c.recorded_language, "zh");
        assert!(c.state.transcribe());
        complete(&mut c, generation, ORIGINAL);
        assert_eq!(c.transcript, expected);
        assert_eq!(c.raw_transcript.as_deref(), gui.then_some(ORIGINAL));
        assert_eq!(c.active_app_rule(), None);
    }
}

fn set_local_rule(c: &mut Controller, source_id: &str, language: &str, validate: bool) {
    use crate::dictation_app_rules::AppRules;
    c.workflows = Workflows::load(Some(
        &serde_json::json!({
            "presets": [{"name":"编辑", "source_id":source_id, "language":language,
                         "dictionary_enabled":false, "output_rules":{"trim_edges":true}}],
        })
        .to_string(),
    ))
    .unwrap();
    c.workflows.app_rules = AppRules::from_editor(
        validate,
        "本机 com.example.Editor → 编辑",
        &c.workflows.presets,
        &c.catalog,
    )
    .unwrap();
    c.workflows.app_rules.enable_fixture();
}

impl Controller {
    pub(crate) fn bind_fixture_editor(&mut self, id: &str) -> ApplicationTarget {
        set_local_rule(self, id, "zh", false);
        editor()
    }

    // Stop at the real GUI route, before asking for permissions or capturing audio.
    pub(crate) fn fixture_gui_route(
        &mut self,
        target: Option<&ApplicationTarget>,
    ) -> Option<(SessionSource, String)> {
        let prepared = self.gui_profile(
            target,
            GuiTrigger {
                origin: Origin::Menu,
                automatic: false,
            },
        )?;
        if let Some(assets) = prepared.app_assets {
            assets.verify().unwrap();
        }
        Some((prepared.source, prepared.language))
    }
}

fn editor() -> ApplicationTarget {
    ApplicationTarget {
        pid: 1,
        bundle: "com.example.Editor".into(),
    }
}

#[test]
fn first_correction_uses_original_frontmost_app_without_rebinding_input() {
    let mut c = Controller::new();
    c.workflows = Default::default();
    c.automatic = true;
    let mut target = editor();
    for expected in [Some("com.example.Editor"), None] {
        let (generation, _) = c
            .prepare_gui_start(
                GuiStartOrigin::Frontmost,
                expected.map(|_| &target),
                |_, input, _| {
                    assert!(input.is_none());
                    Ok(())
                },
                |_| unreachable!(),
            )
            .unwrap();
        c.capture_started(generation, false, None, None);
        target.bundle = "com.example.Other".into();
        assert!(c.state.transcribe());
        complete(&mut c, generation, "北经");
        assert_eq!(c.gui_result_context().target_bundle_id.as_deref(), expected);
        assert_eq!(c.transcript, "北经");
    }
}

#[test]
fn scoped_dictionary_freezes_start_application_until_completion() {
    let mut c = Controller::new();
    c.automatic = false;
    c.workflows.dictionary_enabled = true;
    c.workflows.rules = crate::dictation_dictionary::parse_rules(
        "vp → global\n[com.example.Chat]\nvp → chat\n[com.example.Editor]\nvp → editor",
    )
    .unwrap();
    let mut app = ApplicationTarget {
        pid: 1,
        bundle: "com.example.Chat".into(),
    };
    for (expected, next_pid) in [
        ("chat", 1),
        ("editor", std::process::id() as i32),
        ("global", 0),
        ("global", 0),
    ] {
        let target = (app.pid != 0).then_some(&app);
        let (generation, _) = c
            .prepare_gui_start(
                GuiStartOrigin::Shortcut(target),
                None,
                |_, _, _| panic!("panel-only start cannot capture a target"),
                |_| None,
            )
            .unwrap();
        c.capture_started(generation, false, None, None);
        app.bundle = "com.example.Editor".into();
        app.pid = next_pid;
        assert!(c.state.transcribe());
        complete(&mut c, generation, "vp");
        assert_eq!(c.transcript, expected);
        let bundle = match expected {
            "chat" => Some("com.example.Chat"),
            "editor" => Some("com.example.Editor"),
            _ => None,
        };
        assert_eq!(c.gui_result_context().target_bundle_id.as_deref(), bundle);
    }
}

#[test]
fn app_local_rejects_unavailable_and_external_sources_without_dispatch() {
    use crate::{
        local_models::{Entry, Model, ModelKind},
        plugins,
    };
    let mut c = Controller::new();
    let store: plugins::Store = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "plugins": [{"schema_version":1,"protocol_version":1,"id":"fixture.jsonl",
            "version":"1","name":"Local-looking adapter","origin":"Synthetic",
            "adapter":"jsonl","capabilities":{"batch":true,"streaming":false,"system_preview":false},
            "fields":[], "program":{"executable":"/usr/bin/false","args":[]}}],
        "sources": [
            {"id":"fixture-http","name":"Loopback","plugin_id":plugins::HTTP,"plugin_version":"1",
             "enabled":true,"config":{"endpoint":"http://127.0.0.1:1/transcribe","model":"test"},"credential_refs":{}},
            {"id":"fixture-jsonl","name":"Local-looking adapter","plugin_id":"fixture.jsonl","plugin_version":"1",
             "enabled":true,"config":{},"credential_refs":{}}
        ],
    })).unwrap();
    store.validate().unwrap();
    c.catalog.add_configured(&store);
    let temp = tempfile::tempdir().unwrap();
    let absent = temp.path().join("absent");
    c.catalog.entries.push(Entry {
        id: "fixture-stale".into(),
        title: "Stale local".into(),
        detail: String::new(),
        source: Ok(SessionSource::Local(Model {
            managed: false,
            kind: ModelKind::Paraformer,
            directory: absent.clone(),
            runtime: absent.clone(),
            encoder: absent.clone(),
            decoder: absent.clone(),
            tokens: absent,
            joiner: None,
        })),
    });

    for (id, language, expected, detail) in [
        (
            "missing",
            "zh",
            BlockReason::SourceUnavailable,
            "转写来源不可用",
        ),
        (CHATGPT, "zh", BlockReason::SourceUnavailable, "仅可选择"),
        (
            "fixture-http",
            "zh",
            BlockReason::SourceUnavailable,
            "仅可选择",
        ),
        (
            "fixture-jsonl",
            "zh",
            BlockReason::SourceUnavailable,
            "仅可选择",
        ),
        (
            "fixture-stale",
            "zh",
            BlockReason::SourceUnavailable,
            "缺少可读",
        ),
        (
            "fixture-stale",
            "ja",
            BlockReason::UnsupportedLanguage,
            "不支持场景",
        ),
        (
            "fixture-stale",
            "made-up",
            BlockReason::UnsupportedLanguage,
            "不支持场景",
        ),
    ] {
        set_local_rule(&mut c, id, language, false);
        c.transcript = "之前的结果".into();
        assert!(
            c.prepare_start_with(StartProfile::gui(Some(&editor())), true, |_| {
                panic!("invalid app source reached target capture: {id}")
            })
            .is_none()
        );
        let receipt = c.gui_dictation_receipt().unwrap();
        assert_eq!(receipt.transcription, TranscriptionState::NotStarted);
        assert_eq!(receipt.block_reason, Some(expected), "{id}");
        assert!(
            c.app_source_issue().unwrap().1.contains(detail),
            "{id}: {}",
            c.message
        );
        assert!(c.message.contains("不会改用全局来源"));
        assert!(c.events.try_recv().is_err());
        assert!(c.worker.is_none() && c.capture.is_none() && c.recording.is_none());
        assert_eq!(c.transcript, "之前的结果");
    }
    c.workflows.presets.clear(); // Stale persisted mapping, unlike explicit scene deletion.
    assert!(
        c.prepare_start_with(
            StartProfile::gui(Some(&editor())),
            false,
            |_| unreachable!()
        )
        .is_none()
    );
    assert!(c.app_source_issue().unwrap().1.contains("已不存在"));

    // Existing explicitly selected sources do not go through the automatic local gate.
    set_local_rule(&mut c, "missing", "zh", false);
    let unknown = ApplicationTarget { pid: 0, ..editor() };
    let own = ApplicationTarget {
        pid: std::process::id() as i32,
        ..editor()
    };
    let no_match = ApplicationTarget {
        bundle: "com.example.editor".into(),
        ..editor()
    };
    for target in [None, Some(&unknown), Some(&own), Some(&no_match)] {
        c.prepare_start_with(StartProfile::gui(target), false, |_| unreachable!())
            .unwrap();
        assert_eq!(c.active_app_rule(), Some("全局规则"));
        assert_eq!(c.recorded_source, SessionSource::ChatGpt);
        c.cancel();
    }
    for id in [CHATGPT, "fixture-http", "fixture-jsonl"] {
        let source = c.catalog.snapshot(id).unwrap().pin().unwrap();
        c.source_id = id.into();
        c.language = "en".into();
        let mut manual = c.workflows.presets[0].clone();
        manual.name = format!("手动 {id}");
        manual.source_id = id.into();
        manual.language = "en".into();
        c.workflows.add_preset(manual.clone()).unwrap();
        c.workflows.apply_preset_output(&manual);
        c.prepare_start_with(
            StartProfile::gui(Some(&editor())),
            false,
            |_| unreachable!(),
        )
        .unwrap();
        assert!(c.active_app_rule().unwrap().starts_with("手动场景"));
        assert_eq!(c.recorded_source, source);
        assert_eq!(c.recorded_language, "en");
        c.cancel();
        c.prepare_start(source.clone(), "ja".into(), false).unwrap();
        assert_eq!(c.recorded_source, source);
        assert_eq!(c.recorded_language, "ja");
        assert!(c.recorded_output.is_identity());
        c.cancel();
    }
    c.workflows.app_rules.enable_fixture();
    assert!(
        c.prepare_start_with(
            StartProfile::gui(Some(&editor())),
            false,
            |_| unreachable!()
        )
        .is_none()
    );
    assert!(c.app_source_issue().is_some());
}

#[cfg(debug_assertions)]
fn synthetic_receiver() -> std::rc::Rc<std::cell::RefCell<recent_dictations::fixture::ReceiverState>>
{
    use crate::{
        controller::recent_dictations::fixture::ReceiverState,
        delivery::model::{Snapshot, TextRange},
    };
    use std::{cell::RefCell, rc::Rc};
    Rc::new(RefCell::new(ReceiverState {
        snapshot: Snapshot {
            text: "A|B".into(),
            selection: TextRange {
                location: 1,
                length: 1,
            },
        },
        writes: 0,
        confirm: true,
        failure: None,
    }))
}

#[test]
fn scoped_dictionary_only_binds_active_frontmost_rules() {
    use crate::dictation_dictionary::parse_rules;
    let target = editor();
    for without_history in [false, true] {
        for (scope, paused, enabled, bound, result) in [
            ("com.example.Editor", true, true, false, "global"),
            ("com.example.Editor", false, true, true, "local"),
            ("com.example.Other", false, true, false, "global"),
            ("com.example.Editor", false, false, false, "vp"),
        ] {
            let mut c = Controller::new();
            c.automatic = true;
            c.workflows.dictionary_enabled = enabled;
            c.workflows.rules =
                parse_rules(&format!("vp → global\n[{scope}]\nvp → local")).unwrap();
            c.workflows.rules[1].paused = paused;
            let origin = if without_history {
                GuiStartOrigin::FrontmostWithoutHistory
            } else {
                GuiStartOrigin::Frontmost
            };
            let mut captured = false;
            c.prepare_gui_start(origin, Some(&target), |_, expected, _| {
                captured = true;
                assert_eq!(expected, bound.then_some(&target), "scope={scope}, paused={paused}, enabled={enabled}, without_history={without_history}");
                Ok(())
            }, |_| None).unwrap();
            assert!(captured);
            assert_eq!(c.recorded_output.process_final("vp").final_text(), result);
        }
    }
}

#[cfg(debug_assertions)]
#[test]
fn scoped_dictionary_binds_frontmost_identity_before_input_capture() {
    use crate::{
        controller::recent_dictations::fixture::{SyntheticDictations, SyntheticTarget},
        delivery::model::{OwnedSpan, verify_application},
        dictation_dictionary::parse_rules,
    };
    let original = editor();
    let changed = ApplicationTarget {
        pid: 2,
        bundle: "com.example.Other".into(),
    };
    for (observed, writes) in [(&original, 1), (&changed, 0)] {
        let mut rig = SyntheticDictations::new();
        let c = &mut rig.controller;
        c.automatic = true;
        c.workflows.dictionary_enabled = true;
        c.workflows.rules = parse_rules("[com.example.Editor]\nvp → EditorPort").unwrap();
        let receiver = synthetic_receiver();
        let mut captured = None;
        // Use the production identity check and owned span independently of the AppKit main-thread gate.
        c.prepare_gui_start(
            GuiStartOrigin::Frontmost,
            Some(&original),
            |_, expected, _| {
                verify_application(expected, observed.pid, &observed.bundle)
                    .map_err(|e| e.message())?;
                captured = Some(OwnedSpan::capture(SyntheticTarget(receiver.clone())).unwrap());
                Ok(())
            },
            |_| unreachable!(),
        )
        .unwrap();
        assert!(!c.recorded_output.is_identity());
        c.update_dictation_partial(c.state.generation(), "vp".into());
        assert_eq!(c.transcript, "vp");
        assert_eq!(receiver.borrow().writes, 0);
        c.apply_dictation_final("vp".into(), None);
        assert_eq!(c.transcript, "EditorPort");
        if let Some(mut span) = captured {
            span.update(&c.transcript, true).unwrap();
        }
        assert_eq!(receiver.borrow().writes, writes);
        assert_eq!(
            receiver.borrow().snapshot.text,
            if writes == 0 { "A|B" } else { "AEditorPortB" }
        );
    }
}

#[cfg(all(debug_assertions, target_arch = "aarch64"))]
pub(super) fn verify_app_local_delivery_and_retry() {
    use crate::{
        audio::devices::fixture::Backend,
        controller::recent_dictations::fixture::{SyntheticDictations, SyntheticTarget},
        dictation_app_rules::AppRules,
        local_models::{LEGACY_RUNTIME_VERSION, ModelKind, PARAFORMER, RUNTIME_VERSION, title},
        local_runtime::{fixture_catalog, install_fixture_sherpa, probe, write_fixture_weights},
        model_library::{MODELS, Paths},
        storage::{NAMESPACE, Storage},
    };
    use std::fs;
    assert!(objc2::MainThreadMarker::new().is_some());
    let temp = tempfile::tempdir().unwrap();
    let (catalog, [ort, sherpa]) = fixture_catalog(temp.path());
    let library_bytes = fs::read(&sherpa).unwrap();
    let ort_bytes = fs::read(&ort).unwrap();
    let paths = Paths {
        root: temp.path().into(),
    };
    let definition = MODELS.iter().find(|entry| entry.id == PARAFORMER).unwrap();
    let installed = paths.model(definition);
    let encoder = installed.join("encoder.int8.onnx");
    let cancel = CancellationToken::new();
    let storage = Storage::at(temp.path().canonicalize().unwrap().join(NAMESPACE));
    for (retry, damaged_snapshot) in [(false, false), (true, false), (true, true)] {
        install_fixture_sherpa(temp.path(), &ort, &sherpa, LEGACY_RUNTIME_VERSION, false);
        write_fixture_weights(&installed, 1);
        let mut rig = SyntheticDictations::new();
        let c = &mut rig.controller;
        c.catalog = catalog.clone();
        c.source_id = "unavailable-global".into();
        c.language = "en".into();
        set_local_rule(c, PARAFORMER, "zh", true);
        let saved = serde_json::to_string(&c.workflows).unwrap();
        c.workflows = Workflows::load(Some(&saved)).unwrap();
        if !retry {
            let backend = Backend::new(storage.clone());
            let asr = c.install_audio_fixture(backend.clone());
            c.automatic = false;
            c.start_from_shortcut(Some(&editor()));
            assert_eq!(c.active_app_source(), Some((title(PARAFORMER), "zh")));
            assert_eq!(
                c.events.try_recv().unwrap(),
                (
                    c.state.generation(),
                    AudioEvent::Permissions {
                        microphone: true,
                        speech: false,
                    }
                )
            );
            assert_eq!(backend.counts(), (0, 0, 0, 0));
            asr.assert_no_job();
            c.cancel();
        }
        let receiver = synthetic_receiver();
        let (jobs, queued) = mpsc::sync_channel(1);
        let (replies, results) = mpsc::channel();
        c.worker = Some(Worker { jobs, results });
        let (generation, speech) = c
            .prepare_start_with(StartProfile::gui(Some(&editor())), true, |delivery| {
                delivery.begin_fixture(Box::new(SyntheticTarget(receiver.clone())))
            })
            .unwrap();
        assert_eq!(c.active_app_source(), Some((title(PARAFORMER), "zh")));
        assert!(!speech);
        assert_eq!(c.source_id, "unavailable-global");
        assert_eq!(c.language, "en");
        assert_eq!(c.gui_result_context().source_id, PARAFORMER);
        let expected = c.recorded_source.clone();
        let SessionSource::Local(ref model) = expected else {
            panic!("configured native source must reach the worker");
        };
        let assets = c.recorded_app_assets.as_ref().unwrap().clone();
        let frozen_library = assets.path().join(sherpa.file_name().unwrap());
        assert_eq!(model.kind, ModelKind::Paraformer);
        assert_eq!(model.directory, assets.path().join("model"));
        assert_eq!(model.runtime, assets.path());
        assert_ne!(frozen_library, sherpa);
        if retry {
            // Removing the installed copy and changing the ABI after admission
            // must leave the recording and worker on their private asset set.
            write_fixture_weights(&installed, 2);
            fs::remove_dir_all(&installed).unwrap();
            assert!(!installed.exists());
            install_fixture_sherpa(temp.path(), &ort, &sherpa, RUNTIME_VERSION, false);
            assert_ne!(fs::read(&sherpa).unwrap(), library_bytes);
        }
        assert_eq!(fs::read(&frozen_library).unwrap(), library_bytes);
        let shown = c.gui_result_context().source.clone();
        assert_eq!(
            shown.as_deref(),
            Some(format!("{} · 中文 · 在本机处理", title(PARAFORMER)).as_str())
        );
        c.capture_started(generation, false, None, None);
        c.update_dictation_partial(generation, "未经处理的预览".into());
        assert_eq!(receiver.borrow().writes, 0);
        let recording = Arc::new(storage.create_recording().unwrap());
        c.finish_capture(Ok(recording.clone()));
        let check_job = |job: Job, generation| {
            assert_eq!(job.generation, generation);
            assert_eq!(job.source, expected);
            assert_eq!(job.language, "zh");
            assert!(job.proxy.is_none() && job.incoming.is_none());
            assert!(Arc::ptr_eq(job.recording.as_ref().unwrap(), &recording));
            assert!(Arc::ptr_eq(job.app_assets.as_ref().unwrap(), &assets));
            probe(model, &job.language, &cancel).unwrap();
        };
        check_job(queued.try_recv().unwrap(), generation);
        if retry {
            write_fixture_weights(&installed, 2);
            assert_eq!(
                std::io::Read::bytes(fs::File::open(&encoder).unwrap())
                    .next()
                    .unwrap()
                    .unwrap(),
                2
            );
            assert_eq!(
                std::io::Read::bytes(fs::File::open(&model.encoder).unwrap())
                    .next()
                    .unwrap()
                    .unwrap(),
                1
            );
        }
        c.source_id = CHATGPT.into();
        c.catalog = Catalog::pending(CHATGPT);
        c.workflows = Workflows::default();
        let final_generation = if retry {
            replies
                .send(Completion {
                    processed: None,
                    generation,
                    elapsed: None,
                    result: Err("synthetic engine failure".into()),
                })
                .unwrap();
            c.poll();
            assert!(c.can_retry_recording());
            assert_eq!(
                c.app_source_issue().unwrap().0,
                "场景本机转写失败 · 未切换来源"
            );
            if damaged_snapshot {
                fs::remove_file(&model.encoder).unwrap();
                c.retry();
                assert_eq!(c.state.generation(), generation);
                assert!(c.can_retry_recording());
                assert!(Arc::ptr_eq(c.recording.as_ref().unwrap(), &recording));
                assert!(c.app_source_issue().unwrap().1.contains("录音已保留"));
                assert!(queued.try_recv().is_err());
                assert_eq!(receiver.borrow().writes, 0);
                println!(
                    "app-local retry: missing private weight rejected before dispatch; original audio retained"
                );
                continue;
            }
            c.retry();
            let next = c.state.generation();
            assert_ne!(next, generation);
            assert_eq!(c.active_app_source(), Some((title(PARAFORMER), "zh")));
            check_job(queued.try_recv().unwrap(), next);
            next
        } else {
            generation
        };
        replies
            .send(Completion {
                processed: None,
                generation: final_generation,
                elapsed: None,
                result: Ok("  中🙂  ".into()),
            })
            .unwrap();
        c.poll();
        assert_eq!(c.transcript, "中🙂");
        assert_eq!(c.gui_result_context().source, shown);
        assert_eq!(c.app_source_issue(), None);
        let receipt = c.gui_dictation_receipt().unwrap();
        assert_eq!(receipt.transcription, TranscriptionState::Completed);
        let target = receiver.borrow();
        if retry {
            assert_eq!(receipt.block_reason, Some(BlockReason::RetryPanelOnly));
            assert_eq!(target.writes, 0);
            assert_eq!(target.snapshot.text, "A|B");
        } else {
            assert_eq!(receipt.delivery.confirmed_operations, 1);
            assert_eq!(target.writes, 1);
            assert_eq!(target.snapshot.text, "A中🙂B");
        }
        assert!(queued.try_recv().is_err());
        assert!(c.recorded_app_assets.is_none());
        drop(assets);
        assert!(!frozen_library.exists());
    }
    println!(
        "app-local source: original and retry decoded with the same snapshot after model deletion, replacement and installed ABI change; retry wrote nothing"
    );

    install_fixture_sherpa(temp.path(), &ort, &sherpa, LEGACY_RUNTIME_VERSION, false);
    write_fixture_weights(&installed, 1);
    let original = editor();
    let changed = ApplicationTarget {
        pid: 2,
        bundle: "com.example.Other".into(),
    };
    for (local, observed, writes) in [
        (true, &original, 1),
        (true, &changed, 0),
        (false, &original, 1),
        (false, &changed, 0),
    ] {
        let mut rig = SyntheticDictations::new();
        let c = &mut rig.controller;
        c.automatic = true;
        c.language = "en".into();
        c.catalog = catalog.clone();
        set_local_rule(c, PARAFORMER, "zh", false);
        if !local {
            c.workflows.app_rules = AppRules::from_editor(
                true,
                "com.example.Editor → 编辑",
                &c.workflows.presets,
                &c.catalog,
            )
            .unwrap();
        }
        let receiver = synthetic_receiver();
        let (generation, speech) = c
            .prepare_gui_start(
                GuiStartOrigin::Frontmost,
                Some(&original),
                |delivery, expected, _| {
                    assert_eq!(expected, Some(&original));
                    delivery.begin_fixture_in_application(
                        expected,
                        observed,
                        Box::new(SyntheticTarget(receiver.clone())),
                    )
                },
                |_| unreachable!("automatic start must not sample a second focus"),
            )
            .unwrap();
        assert_eq!(c.active_app_rule(), Some("场景「编辑」"));
        assert_eq!(speech, !local);
        assert_eq!(c.recorded_language, if local { "zh" } else { "en" });
        assert_eq!(c.delivery.failure_stage(), (writes == 0).then_some("focus"));
        c.capture_started(generation, false, None, None);
        assert!(c.state.transcribe());
        complete(c, generation, "  本机🙂  ");
        assert_eq!(c.transcript, "本机🙂");
        assert_eq!(receiver.borrow().writes, writes);
        assert_eq!(
            receiver.borrow().snapshot.text,
            if writes == 0 { "A|B" } else { "A本机🙂B" }
        );
    }
    println!(
        "app-rule frontmost: stable target received final text, A→B left text in the panel without writing"
    );

    install_fixture_sherpa(temp.path(), &ort, &sherpa, RUNTIME_VERSION, false);
    let assert_rejected = |diagnostic: &str| {
        let mut rejected = Controller::new();
        rejected.catalog = catalog.clone();
        set_local_rule(&mut rejected, PARAFORMER, "zh", false);
        let save_error = AppRules::from_editor(
            true,
            &rejected.workflows.app_rules.editor_text(),
            &rejected.workflows.presets,
            &rejected.catalog,
        )
        .expect_err("native runtime rejection must also reject saving the enabled rule");
        assert!(save_error.contains(diagnostic), "{save_error}");
        let backend = Backend::new(storage.clone());
        let asr = rejected.install_audio_fixture(backend.clone());
        rejected.automatic = false;
        rejected.start_from_shortcut(Some(&editor()));
        let receipt = rejected.gui_dictation_receipt().unwrap();
        assert_eq!(rejected.state.phase, Phase::Failed);
        assert_eq!(receipt.transcription, TranscriptionState::NotStarted);
        assert_eq!(receipt.block_reason, Some(BlockReason::SourceUnavailable));
        let (_, error) = rejected.app_source_issue().unwrap();
        assert!(error.contains(diagnostic), "{error}");
        let rule = rejected.failed_app_rule().unwrap();
        assert_eq!(rule.bundle_id, "com.example.Editor");
        assert_eq!(rule.scene, "编辑");
        assert_eq!(rule.issue, error);
        assert!(rejected.recorded_app_assets.is_none());
        assert!(rejected.events.try_recv().is_err());
        rejected.poll();
        assert_eq!(backend.counts(), (0, 0, 0, 0));
        asr.assert_no_job();
        println!(
            "app-local assets: {diagnostic} rejected at save and before permission, device or ASR"
        );
    };
    assert_rejected("Unsupported sherpa-onnx ABI: 2.0.1 (requires 1.12.37)");
    install_fixture_sherpa(temp.path(), &ort, &sherpa, LEGACY_RUNTIME_VERSION, true);
    assert_rejected("Missing runtime symbol: SherpaOnnxDecodeOfflineStream");
    install_fixture_sherpa(temp.path(), &ort, &sherpa, LEGACY_RUNTIME_VERSION, false);
    fs::OpenOptions::new()
        .write(true)
        .open(&ort)
        .unwrap()
        .set_len(8)
        .unwrap();
    assert_rejected("ONNX Runtime:");
    fs::write(&ort, ort_bytes).unwrap();

    // The discovery rules and both admission paths reject the same stale
    // record even though the recognizer fixture would accept a one-byte marker.
    write_fixture_weights(&installed, 1);
    assert!(paths.discover(definition).is_ok());
    fs::OpenOptions::new()
        .write(true)
        .open(&encoder)
        .unwrap()
        .set_len(1)
        .unwrap();
    assert!(paths.discover(definition).is_err());
    assert_rejected("固定 ONNX 文件集");
    fs::remove_file(&encoder).unwrap();
    assert!(paths.discover(definition).is_err());
    assert_rejected("缺少可读的非空普通文件");
    write_fixture_weights(&installed, 2);
    assert!(paths.discover(definition).is_ok()); // Same sizes, incompatible contents.
    assert_rejected("Cannot load streaming ASR model");

    let external = Catalog::discover(temp.path(), sherpa.parent().unwrap(), PARAFORMER, "aarch64");
    let mut external_start = Controller::new();
    external_start.catalog = external;
    write_fixture_weights(&installed, 1);
    set_local_rule(&mut external_start, PARAFORMER, "zh", true);
    let backend = Backend::new(storage);
    let asr = external_start.install_audio_fixture(backend.clone());
    write_fixture_weights(&installed, 2);
    external_start.automatic = false;
    external_start.start_from_shortcut(Some(&editor()));
    assert!(
        external_start
            .message
            .contains("Cannot load streaming ASR model")
    );
    assert!(external_start.events.try_recv().is_err());
    assert_eq!(backend.counts(), (0, 0, 0, 0));
    asr.assert_no_job();
}

#[cfg(debug_assertions)]
#[test]
fn app_rules_manual_scene_repaste_guards_the_main_thread() {
    verify_manual_scene_history_and_repaste(false);
}

#[cfg(debug_assertions)]
pub(super) fn verify_manual_scene_history_and_repaste(on_main: bool) {
    use crate::{
        controller::recent_dictations::fixture::{SyntheticDictations, SyntheticTarget},
        dictation_dictionary::parse_rules,
        dictation_output::OutputRules,
        dictation_workflows::Preset,
    };
    use voiceport_control::HistoryDelivery;

    let mut rig = SyntheticDictations::new();
    let editor = ApplicationTarget {
        pid: 1,
        bundle: "com.example.Editor".into(),
    };
    let manual = Preset {
        name: "手选".into(),
        source_id: CHATGPT.into(),
        language: "zh".into(),
        dictionary_enabled: true,
        output_rules: OutputRules {
            trim_edges: true,
            ..Default::default()
        },
    };
    let bound = Preset {
        name: "绑定".into(),
        dictionary_enabled: false,
        output_rules: OutputRules::default(),
        ..manual.clone()
    };
    let c = &mut rig.controller;
    c.workflows.rules = parse_rules("vp → VoicePort").unwrap();
    c.workflows.add_preset(manual.clone()).unwrap();
    c.workflows.add_preset(bound).unwrap();
    c.workflows.app_rules.enable_fixture();
    c.workflows
        .app_rules
        .assign(&editor.bundle, "绑定", &c.workflows.presets)
        .unwrap();
    c.workflows.apply_preset_output(&manual);
    let saved = serde_json::to_string(&c.workflows).unwrap();
    c.workflows = Workflows::load(Some(&saved)).unwrap();

    let (generation, receiver) = rig.begin_with_rule_target(true, false, Some(&editor));
    assert_eq!(rig.controller.active_app_rule(), Some("手动场景「手选」"));
    rig.controller.workflows.app_rules.enable_fixture();
    assert_eq!(rig.controller.active_app_rule(), Some("手动场景「手选」"));
    const RAW: &str = "  vp🙂  ";
    const FINAL: &str = "VoicePort🙂";
    rig.finish(generation, RAW);
    let c = &mut rig.controller;
    assert_eq!(c.transcript, FINAL);
    assert_eq!(c.raw_transcript.as_deref(), Some(RAW));
    use super::recent_dictations::ApplicationFilter::Any;
    let entries = c.search_recent_dictations(5, "voiceport", Some(HistoryDelivery::NotSent), Any);
    assert_eq!(entries.len(), 1);
    assert_eq!(
        c.read_recent_dictation(&entries[0].id).as_deref(),
        Some(FINAL)
    );
    assert!(c.search_recent_dictations(5, "vp", None, Any).is_empty());
    assert!(
        c.search_recent_dictations(5, "voiceport", Some(HistoryDelivery::Confirmed), Any)
            .is_empty()
    );

    assert_eq!(objc2::MainThreadMarker::new().is_some(), on_main);
    let original_receipt = c.gui_dictation_receipt().unwrap();
    assert_eq!(receiver.borrow().writes, 0);
    let repaste = c.repaste_latest_with(|delivery| {
        delivery.begin_fixture(Box::new(SyntheticTarget(receiver.clone())))
    });
    println!(
        "manual-scene repaste: os_main_thread={on_main}, response={repaste:?}, writes={}",
        receiver.borrow().writes
    );
    if on_main {
        assert!(repaste.error.is_none(), "{repaste:?}");
        assert_eq!(repaste.data["delivery"]["state"], "confirmed");
        assert_eq!(receiver.borrow().snapshot.text, format!("A{FINAL}B"));
        assert_eq!(receiver.borrow().writes, 1);
        let duplicate = c.repaste_latest_with(|_| panic!("duplicate must not capture a target"));
        assert_eq!(duplicate.error.unwrap().code, "possible_duplicate");
        assert_eq!(receiver.borrow().writes, 1);
    } else {
        assert_eq!(repaste.error.unwrap().code, "paste_blocked");
        assert_eq!(repaste.data["failure_stage"], "mainThread");
        assert_eq!(receiver.borrow().snapshot.text, "A|B");
        assert_eq!(receiver.borrow().writes, 0);
    }
    assert_eq!(repaste.data["generation"], generation);
    assert_eq!(c.repaste_receipt().as_ref(), Some(&repaste.data));
    assert_eq!(c.gui_dictation_receipt().unwrap(), original_receipt);
    assert_eq!(
        c.search_recent_dictations(5, "voiceport", Some(HistoryDelivery::NotSent), Any)[0].id,
        entries[0].id
    );

    let (next, _) = rig.begin_with_rule_target(true, false, Some(&editor));
    assert_eq!(rig.controller.active_app_rule(), Some("场景「绑定」"));
    rig.finish(next, RAW);
    assert_eq!(rig.controller.transcript, RAW);
}
