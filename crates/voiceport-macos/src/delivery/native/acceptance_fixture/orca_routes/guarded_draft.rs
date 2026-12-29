use super::*;
use std::{
    fs,
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
    thread,
};
use uuid::Uuid;

const SAMPLE: &str = "请把这一整段中英文和 emoji🙂 留在当前草稿，按原光标插入后保留用户原来的后缀。\n第二行仍应留在同一轮。";
const RUNTIME_ID: &str = "48600486-0486-4486-8486-000000000486";

// The CLI double checks the actual invocation and records only synthetic text.
const CLI: &str = r#"#!/bin/sh
set -eu
cd "$ORCA_USER_DATA_PATH"
[ "${ORCA_ENVIRONMENT-unset}" = unset ]
[ "${ORCA_PAIRING_CODE-unset}" = unset ]
runtime=48600486-0486-4486-8486-000000000486
mode=$(/bin/cat mode)
if [ "$*" = 'terminal draft-bind --help' ]; then
    if [ "$mode" = unsupported ]; then
        printf '%s\n' 'Unknown command: terminal draft-bind' >&2
        exit 1
    fi
    exit 0
fi
if [ "$*" = 'status --environment local --json' ]; then
    if [ "$mode" = missing-capability ]; then
        capability='[]'
    else
        capability='["terminal.draft.runtime-pin.v1"]'
    fi
    printf '{"ok":true,"result":{"target":{"kind":"local"},"app":{"running":true,"pid":%s},"runtime":{"reachable":true,"runtimeId":"%s","capabilities":%s}}}\n' "$PPID" "$runtime" "$capability"
    exit 0
fi
if [ "$*" = "terminal draft-bind --environment local --expected-runtime-id $runtime --json" ]; then
    printf 'bind\n' >> calls
    if [ "$mode" = delayed-bind ]; then
        while [ ! -f release ]; do /bin/sleep 0.01; done
    fi
    printf '{"ok":true,"_meta":{"runtimeId":"%s"},"result":{"state":"bound","binding":"fixture-binding"}}\n' "$runtime"
    exit 0
fi
[ "$#" = 12 ]
[ "$1 $2 $3 $4 $5 $6 $7 $8 $9" = "terminal draft-write --environment local --expected-runtime-id $runtime --binding fixture-binding --request-id" ]
[ "${11} ${12}" = '--text-stdin --json' ]
printf 'write %s\n' "${10}" >> calls
/bin/cat > body
case "$mode" in
    cancel-write) while [ ! -f release ]; do /bin/sleep 0.01; done ;;
    lost-reply) exit 2 ;;
    mismatched-reply) runtime=wrong ;;
esac
case "$mode" in accepted|delayed-bind|mismatched-reply|cancel-write) state=accepted ;; *) state=$mode ;; esac
printf '{"ok":true,"_meta":{"runtimeId":"%s"},"result":{"state":"%s"}}\n' "$runtime" "$state"
"#;

struct Endpoint {
    directory: tempfile::TempDir,
    _socket: UnixListener,
}

impl Endpoint {
    fn new(mode: &str, matching_pid: bool) -> Self {
        let directory = tempfile::Builder::new()
            .prefix("vp486-")
            .tempdir_in("/tmp")
            .unwrap();
        let root = directory.path();
        let endpoint = root.join("runtime.sock");
        let socket = UnixListener::bind(&endpoint).unwrap();
        fs::write(root.join("mode"), mode).unwrap();
        let program = root.join("orca");
        fs::write(&program, CLI).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let metadata = serde_json::json!({
            "pid": if matching_pid { std::process::id() } else { std::process::id() + 1 },
            "runtimeId": RUNTIME_ID,
            "transports": [{"kind": "unix", "endpoint": endpoint}],
        });
        fs::write(root.join("orca-runtime.json"), metadata.to_string()).unwrap();
        Self {
            directory,
            _socket: socket,
        }
    }

    fn root(&self) -> &Path {
        self.directory.path()
    }

    fn cli(&self) -> orca_draft::Cli {
        orca_draft::Cli {
            program: self.root().join("orca"),
            prefix: Vec::new(),
            profile: self.root().into(),
            home: self.root().into(),
            desktop_pid: std::process::id() as i32,
        }
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.root().join("calls")).unwrap_or_default()
    }
}

fn begin(menu: bool, cli: orca_draft::Cli) -> (Fixture, Delivery) {
    let fixture = Fixture::orca_terminal_without_echo();
    orca_draft::FIXTURE_CLI.set(Some(cli));
    let mut delivery = Delivery::new();
    if !menu {
        delivery.set_stop_shortcut(Some(crate::shortcut::Shortcut::DEFAULT.stop_chord()));
    }
    let mut original = crate::delivery::OriginalApplication::default();
    let app = model::ApplicationTarget {
        pid: pid().unwrap(),
        bundle: ORCA.into(),
    };
    if menu {
        let focus = overlay_focus::MenuFocus::capture(app.pid).unwrap();
        delivery
            .begin_from_menu(Some(&app), &mut original, Some(&focus), Default::default())
            .unwrap();
    } else {
        let mut focus = overlay_focus::ShortcutFocus::default();
        focus.capture_input = Some(terminal_focus::HidInput::sample());
        focus.bind_window(&number(WINDOW)).unwrap();
        original.shortcut = Some(Rc::new(focus));
        delivery
            .begin_in_application_reporting(Some(&app), Some(&mut original), None)
            .unwrap();
    }
    (fixture, delivery)
}

fn until(mut condition: impl FnMut() -> bool) {
    let expires = Instant::now() + Duration::from_secs(12);
    while !condition() {
        assert!(Instant::now() < expires, "guarded draft fixture timed out");
        thread::sleep(Duration::from_millis(5));
    }
}

fn finish(delivery: &mut Delivery) {
    finish_text(delivery, SAMPLE);
}

fn finish_text(delivery: &mut Delivery, text: &str) {
    delivery.finish_preview();
    delivery.deliver(text, true);
    delivery.deliver("duplicate while pending", true);
    until(|| {
        delivery.poll();
        !delivery.has_pending()
    });
    delivery.deliver("duplicate after settlement", true);
    delivery.poll();
}

impl Fixture {
    pub(crate) fn verify_guarded_draft(
        check_display: impl Fn(voiceport_control::trace::DeliveryObservation, &str),
    ) {
        let rules =
            crate::dictation_dictionary::parse_rules("[整句]\n评审清单 → 检查边界、回归和证据")
                .unwrap();
        let pipeline =
            crate::dictation_output::OutputPipeline::compile(&rules, Default::default()).unwrap();
        let stages = pipeline.process_final("评审清单");
        for mode in ["accepted", "refused"] {
            let endpoint = Endpoint::new(mode, true);
            let (fixture, mut delivery) = begin(false, endpoint.cli());
            finish_text(&mut delivery, stages.final_text());
            assert_eq!(fixture.readback().1, 0);
            assert_eq!(endpoint.calls().lines().count(), 2);
            assert_eq!(
                fs::read(endpoint.root().join("body")).unwrap(),
                "检查边界、回归和证据".as_bytes()
            );
            assert_eq!(
                delivery.receipt().submitted_operations,
                usize::from(mode == "accepted")
            );
            assert_eq!(delivery.receipt().confirmed_operations, 0);
        }
        println!(
            "PASS whole phrase: guarded draft bytes, accepted and refused, no Quartz fallback"
        );
        for case in [
            "before-poll",
            "after-poll",
            "extra-key",
            "click",
            "not-stopped",
        ] {
            let endpoint = Endpoint::new("delayed-bind", true);
            let (fixture, mut delivery) = begin(false, endpoint.cli());
            until(|| endpoint.calls() == "bind\n");
            let at = Instant::now();
            STATE.with_borrow_mut(|slot| {
                let state = slot.as_mut().unwrap();
                state.hid_input[2] += if case == "extra-key" { 2 } else { 1 };
                if case == "click" {
                    state.hid_input[0] += 1;
                }
            });
            if case != "before-poll" {
                delivery.poll();
            }
            if case != "not-stopped" {
                delivery.confirm_shortcut_stop(at);
            }
            fs::write(endpoint.root().join("release"), b"").unwrap();
            finish(&mut delivery);
            let accepted = matches!(case, "before-poll" | "after-poll");
            assert_eq!(
                delivery.receipt().submitted_operations,
                usize::from(accepted),
                "{case}"
            );
            assert_eq!(fixture.readback().1, 0);
            assert_eq!(
                endpoint.calls().lines().count(),
                1 + usize::from(accepted),
                "{case}"
            );
            if accepted {
                assert_eq!(
                    fs::read(endpoint.root().join("body")).unwrap(),
                    SAMPLE.as_bytes()
                );
            } else {
                assert_eq!(
                    delivery.trace_observation().guard,
                    Some(DeliveryGuard::UserInput)
                );
            }
            println!("phase=binding case={case} accepted={accepted}");
        }
        for (mode, expected, write, quartz) in [
            ("accepted", DeliveryState::Submitted, true, false),
            ("refused", DeliveryState::NotSent, true, false),
            ("unknown", DeliveryState::Uncertain, true, false),
            ("lost-reply", DeliveryState::Uncertain, true, false),
            ("mismatched-reply", DeliveryState::Uncertain, true, false),
            ("missing-capability", DeliveryState::NotSent, false, false),
            ("wrong-pid", DeliveryState::NotSent, false, false),
            ("unsupported", DeliveryState::Submitted, false, true),
        ] {
            for menu in [false, true] {
                let endpoint = Endpoint::new(mode, mode != "wrong-pid");
                let (fixture, mut delivery) = begin(menu, endpoint.cli());
                delivery.preview("预览");
                delivery.preview("预览稳定后仍然只留在面板");
                assert_eq!(fixture.readback().1, 0);
                finish(&mut delivery);
                let receipt = delivery.receipt();
                assert_eq!(receipt.state, expected, "{mode} menu={menu}");
                assert_eq!(
                    receipt.submitted_operations,
                    usize::from(expected == DeliveryState::Submitted)
                );
                assert_eq!(receipt.confirmed_operations, 0);
                assert_eq!(fixture.readback().1, usize::from(quartz));
                let calls = endpoint.calls();
                if write {
                    assert_eq!(
                        fs::read(endpoint.root().join("body")).unwrap(),
                        SAMPLE.as_bytes()
                    );
                    let (bind, request) = calls.trim_end().split_once('\n').unwrap();
                    assert_eq!(bind, "bind");
                    Uuid::parse_str(request.strip_prefix("write ").unwrap()).unwrap();
                } else {
                    assert!(calls.is_empty(), "{mode} {calls:?}");
                    assert!(!endpoint.root().join("body").exists());
                }
                let observation = delivery.trace_observation();
                if mode == "refused" {
                    let counts = crate::writeback::writeback_counts(
                        observation.receipt,
                        observation.progress,
                    );
                    assert!(counts.contains("已提交但无法确认 0 · 尚未提交 55"));
                }
                if mode == "lost-reply" {
                    assert_eq!(SAMPLE.encode_utf16().count(), 55);
                    assert_eq!(observation.check, Some(DeliveryCheck::Submission));
                    assert_eq!(observation.progress.unwrap().submitted_utf16, 0);
                    check_display(observation, SAMPLE);
                    let counts = crate::writeback::writeback_counts(
                        observation.receipt,
                        observation.progress,
                    );
                    assert_eq!(
                        counts,
                        "已确认 未知 · 已提交但无法确认 未知 · 尚未提交 未知（UTF-16 单元）"
                    );
                }
                println!(
                    "guarded draft {mode} menu={menu}: {expected:?}, writes={}, quartz={}",
                    usize::from(write),
                    usize::from(quartz)
                );
            }
        }
        for menu in [false, true] {
            for event in ["early-return", "switch-pane", "cancel"] {
                let endpoint = Endpoint::new("delayed-bind", true);
                let (fixture, mut delivery) = begin(menu, endpoint.cli());
                until(|| endpoint.calls() == "bind\n");
                match event {
                    "early-return" => STATE
                        .with_borrow_mut(|slot| slot.as_mut().unwrap().consume_terminal_return()),
                    "switch-pane" => {
                        fixture.other_window(true);
                        delivery.poll();
                        fixture.other_window(false);
                    }
                    _ => delivery.clear(),
                }
                fs::write(endpoint.root().join("release"), b"").unwrap();
                finish(&mut delivery);
                assert_eq!(delivery.receipt().state, DeliveryState::NotSent);
                assert_eq!(fixture.readback().1, 0);
                assert_eq!(endpoint.calls(), "bind\n");
                println!("guarded draft {event} during binding menu={menu}: zero writes");
            }
        }
        for menu in [false, true] {
            let endpoint = Endpoint::new("accepted", true);
            orca_draft::FIXTURE_CAPTURE_AGE.set(Duration::from_secs(299));
            let (fixture, mut delivery) = begin(menu, endpoint.cli());
            until(|| {
                delivery.poll();
                delivery.failure == Some(Failure::DraftExpired)
            });
            finish(&mut delivery);
            assert_eq!(delivery.receipt().state, DeliveryState::NotSent);
            assert_eq!(fixture.readback().1, 0);
            assert_eq!(endpoint.calls(), "bind\n");
            println!("guarded draft expired menu={menu}: one bind, zero writes");
        }
        let endpoint = Endpoint::new("cancel-write", true);
        let (fixture, mut delivery) = begin(false, endpoint.cli());
        delivery.deliver(SAMPLE, true);
        until(|| {
            delivery.poll();
            endpoint.root().join("body").exists()
        });
        assert_eq!(
            delivery.receipt().state,
            DeliveryState::AwaitingConfirmation
        );
        delivery.clear();
        fs::write(endpoint.root().join("release"), b"").unwrap();
        finish(&mut delivery);
        assert_eq!(delivery.receipt().state, DeliveryState::Uncertain);
        assert_eq!(fixture.readback().1, 0);
        assert_eq!(endpoint.calls().lines().count(), 2);
    }

    // The external harness owns the isolated RPC and PTY. It releases final
    // delivery after arranging input order at the peer's production boundary.
    pub(crate) fn guarded_draft_pty() {
        let path = |key| PathBuf::from(std::env::var_os(key).unwrap());
        let profile = path("VP486_PROFILE");
        let cli = orca_draft::Cli {
            program: path("VP486_NODE"),
            prefix: vec![path("VP486_CLI").into_os_string()],
            profile: profile.clone(),
            home: profile.clone(),
            desktop_pid: std::env::var("VP486_DESKTOP_PID").unwrap().parse().unwrap(),
        };
        let menu = std::env::var_os("VP486_MENU").is_some();
        let (fixture, mut delivery) = begin(menu, cli);
        until(|| {
            delivery.poll();
            path("VP486_FINAL_GATE").exists()
        });
        let text = fs::read_to_string(path("VP486_SYNTHETIC_FINAL")).unwrap();
        finish_text(&mut delivery, &text);
        println!(
            "vp486-receipt {}",
            serde_json::json!({
                "receipt": delivery.receipt(),
                "failure": format!("{:?}", delivery.failure),
                "quartzPosts": fixture.readback().1,
            })
        );
    }
}
