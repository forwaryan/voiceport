//! Controlled timing probe for the production VoicePort delivery path against a
//! dedicated, empty Orca chat composer. Never sends/returns; run only against a
//! pre-verified test chat window.
#[cfg(target_os = "macos")]
fn main() {
    use objc2_app_kit::NSApplication;
    use objc2_foundation::{MainThreadMarker, NSDate, NSRunLoop};
    use std::time::Instant;
    use voiceport_macos::delivery::Delivery;
    use voiceport_macos::delivery::model::ApplicationTarget;

    let args: Vec<_> = std::env::args().skip(1).collect();
    let mut pid: Option<i32> = None;
    let mut description: Option<String> = None;
    let mut role = String::from("AXTextArea");
    let mut poll_ms: u64 = 15;
    let mut text: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pid" => {
                i += 1;
                pid = Some(args[i].parse().expect("pid"));
            }
            "--description" => {
                i += 1;
                description = Some(args[i].clone());
            }
            "--role" => {
                i += 1;
                role = args[i].clone();
            }
            "--poll-ms" => {
                i += 1;
                poll_ms = args[i].parse().expect("poll ms");
            }
            "--text" => {
                i += 1;
                text = Some(args[i].clone());
            }
            other => panic!("unknown arg {other}"),
        }
        i += 1;
    }
    let pid = pid.expect("--pid");
    let description = description.expect("--description");
    let text = text.expect("--text");
    let mtm = MainThreadMarker::new().expect("main thread");
    let _app = NSApplication::sharedApplication(mtm);
    let diagnosis = Delivery::diagnose_input_empty(&description);
    let guessed = diagnosis["mainThread"].as_bool() == Some(true)
        && diagnosis["accessibilityTrusted"].as_bool() == Some(true)
        && diagnosis["secureInput"].as_bool() == Some(false)
        && diagnosis["pid"].as_i64() == Some(pid as i64)
        && diagnosis["bundle"] == "com.stablyai.orca"
        && diagnosis["AXRole"].as_str() == Some(role.as_str())
        && diagnosis["AXDescription"].as_str() == Some(description.as_str())
        && diagnosis["empty"].as_bool() == Some(true);
    if !guessed {
        println!(
            "{}",
            serde_json::json!({"ok": false, "refused": "focused target is not the dedicated empty Orca composer", "diagnosis": diagnosis})
        );
        std::process::exit(2);
    }
    let mut delivery = Delivery::new();
    let target = ApplicationTarget {
        pid,
        bundle: "com.stablyai.orca".into(),
    };
    if let Err(error) = delivery.begin_in_application(Some(&target)) {
        println!(
            "{}",
            serde_json::json!({"ok": false, "begin": error, "diagnosis": diagnosis})
        );
        std::process::exit(2);
    }
    let mut events = Vec::new();
    let mut polls = 0u64;
    let mut poll_cost_ms_total = 0.0f64;
    let mut poll_cost_ms_max = 0.0f64;
    let started = Instant::now();
    let deliver_start = Instant::now();
    let deliver_result = delivery.deliver(&text, true);
    let deliver_call_ms = deliver_start.elapsed().as_secs_f64() * 1000.0;
    let mut last = delivery.receipt();
    let mut last_status = Some(deliver_result);
    let deadline = Instant::now() + std::time::Duration::from_secs(60);
    while delivery.has_pending() && Instant::now() < deadline {
        NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(
            poll_ms as f64 / 1000.0,
        ));
        let poll_start = Instant::now();
        let status = delivery.poll();
        let poll_ms_actual = poll_start.elapsed().as_secs_f64() * 1000.0;
        polls += 1;
        poll_cost_ms_total += poll_ms_actual;
        poll_cost_ms_max = poll_cost_ms_max.max(poll_ms_actual);
        let receipt = delivery.receipt();
        if receipt != last || status.is_some() {
            events.push(serde_json::json!({
                "t_ms": started.elapsed().as_secs_f64() * 1000.0,
                "polls": polls,
                "poll_cost_ms": poll_ms_actual,
                "state": format!("{:?}", receipt.state),
                "submitted": receipt.submitted_operations,
                "confirmed": receipt.confirmed_operations,
                "stopped": receipt.stopped,
                "status": status,
            }));
            last = receipt;
        }
        if status.is_some() {
            last_status = status;
        }
        if !delivery.has_pending() {
            break;
        }
    }
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    let receipt = delivery.receipt();
    let report = serde_json::json!({
        "ok": !delivery.has_pending() && delivery.failure_stage().is_none(),
        "pid": pid,
        "text_utf16": text.encode_utf16().count(),
        "text_chars": text.chars().count(),
        "method": delivery.method(),
        "deliver_call_ms": deliver_call_ms,
        "total_ms": total_ms,
        "polls": polls,
        "poll_cost_ms_total": poll_cost_ms_total,
        "poll_cost_ms_max": poll_cost_ms_max,
        "pending": delivery.has_pending(),
        "failureStage": delivery.failure_stage(),
        "receipt": serde_json::to_value(receipt).unwrap(),
        "lastStatus": last_status,
        "events": events,
    });
    println!("{}", serde_json::to_string(&report).unwrap());
    if delivery.has_pending() || delivery.failure_stage().is_some() {
        std::process::exit(1);
    }
}
#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("orca_chat_pacing_probe requires macOS");
}
