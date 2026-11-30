//! Recognizer timings for locally supplied speech fixtures.
use super::*;
use crate::{audio::diagnostics::StageTimer, local_audio::channel};
use serde_json::{Value, json};
use std::{thread, time::Instant};

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

#[cfg(target_arch = "aarch64")]
pub(crate) fn verify_performance_model(
    id: &str,
    directory: &Path,
    runtime: &Path,
) -> Result<(), String> {
    use std::io::Read;

    let definition = crate::model_library::MODELS
        .iter()
        .find(|item| item.id == id)
        .ok_or("expected a catalog model ID")?;
    if !definition.kind.streaming() || !definition.kind.supports_language("zh") {
        return Err("live samples require streaming Chinese and automatic language".into());
    }
    for asset in definition.assets {
        let file = crate::local_models::model_file(&directory.join(asset.name))
            .map_err(|error| error.to_string())?;
        let mut file = file.take(asset.bytes + 1);
        let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
        let mut chunk = [0_u8; 64 * 1024];
        let mut bytes = 0_u64;
        loop {
            let size = file.read(&mut chunk).map_err(|error| error.to_string())?;
            if size == 0 {
                break;
            }
            bytes += size as u64;
            hash.update(&chunk[..size]);
        }
        if bytes != asset.bytes || crate::model_library::hex(hash.finish().as_ref()) != asset.sha256
        {
            return Err(format!("{} does not match the pinned model", asset.name));
        }
    }
    drop(stage_verified_runtime(runtime)?);
    Ok(())
}

pub(crate) fn performance_model(args: [&str; 6], live: bool, peak_footprint: impl Fn() -> u64) {
    let [id, directory, runtime, sample, language, runs] = args;
    let (directory, runtime, sample) =
        (Path::new(directory), Path::new(runtime), Path::new(sample));
    let runs = runs.parse::<u32>().unwrap();
    assert!((1..=31).contains(&runs));
    assert!(directory.is_absolute() && runtime.is_absolute() && sample.is_absolute());
    let definition = crate::model_library::MODELS
        .iter()
        .find(|item| item.id == id)
        .expect("catalog model ID");
    let model = Model::discover(directory.to_path_buf(), runtime, definition.kind).unwrap();
    if live {
        assert!(
            model.kind.streaming(),
            "live benchmark requires a streaming model"
        );
        let mut clip = Packet {
            rate: 0.0,
            channels: 1,
            samples: vec![],
        };
        crate::audio::read_pcm(sample, |mut packet| {
            packet.validate()?;
            if packet.channels != 1 || (clip.rate != 0.0 && clip.rate != packet.rate) {
                return Err("expected fixed-rate mono PCM".into());
            }
            clip.rate = packet.rate;
            clip.samples.append(&mut packet.samples);
            Ok(())
        })
        .unwrap();
        for iteration in 1..=runs {
            let mut row = measure_live(&model, language, &clip);
            row["scene"] = json!("local_live_recognizer");
            row["iteration"] = json!(iteration);
            row["peak_phys_footprint_bytes"] = json!(peak_footprint());
            println!("{row}");
        }
        return;
    }
    let cancel = CancellationToken::new();
    for iteration in 1..=runs {
        let start = Instant::now();
        let mut session = Session::new(&model, language, &cancel).unwrap();
        let opened = start.elapsed();
        let mut first = None;
        let mut partial = |text: String| {
            if first.is_none() && !text.trim().is_empty() {
                first = Some(ms(start.elapsed()));
            }
        };
        crate::audio::read_pcm(sample, |packet| session.push(packet, &cancel, &mut partial))
            .unwrap();
        let audio_read = start.elapsed();
        let text = session.finish(&cancel, &mut partial).unwrap();
        let final_text = start.elapsed();
        println!(
            "{}",
            serde_json::json!({
                "scene": "local_file_recognizer", "iteration": iteration,
                "open_ms": ms(opened),
                "read_and_feed_ms": ms(audio_read - opened),
                "flush_and_final_ms": ms(final_text - audio_read),
                "first_nonempty_partial_ms": first,
                "final_ms": ms(final_text),
                "peak_phys_footprint_bytes": peak_footprint(),
                "text": text,
            })
        );
    }
}

fn measure_live(model: &Model, language: &str, clip: &Packet) -> Value {
    let cancel = CancellationToken::new();
    let (input, incoming) = channel();
    let start = Instant::now();
    let start_timer = StageTimer::start(|| start);
    thread::scope(|scope| {
        let recognizer = scope.spawn(|| {
            let construct = StageTimer::start(Instant::now);
            let mut opened = None;
            let mut partial = None;
            let mut done = None;
            let result = Session::new(model, language, &cancel).and_then(|mut session| {
                opened = construct.finish(Instant::now);
                let result = receive_live(&mut session, incoming, &cancel, |text| {
                    if partial.is_none() && !text.trim().is_empty() {
                        partial = Some(Instant::now());
                    }
                });
                done = Some(Instant::now()); // Still inside the session's lifetime.
                result
            });
            (result, opened, partial, done)
        });
        let mut first_frame = None;
        let mut sent = 0;
        let mut input_result = Ok(());
        for samples in clip.samples.chunks((clip.rate / 50.0).round() as usize) {
            sent += samples.len();
            let due = start + Duration::from_secs_f64(sent as f64 / clip.rate);
            thread::sleep(due.saturating_duration_since(Instant::now()));
            let mut observed = None;
            input_result = input.send_observed(
                Packet {
                    rate: clip.rate,
                    channels: 1,
                    samples: samples.to_vec(),
                },
                || {
                    if first_frame.is_none() {
                        observed = Some(Instant::now());
                    }
                },
            );
            if input_result.is_err() {
                break;
            }
            first_frame = first_frame.or(observed);
        }
        let stop = if input_result.is_ok() {
            let now = Instant::now();
            input.finish();
            Some(now)
        } else {
            drop(input);
            None
        };
        let (text, opened, partial, done) = recognizer.join().unwrap();
        let result = text.and_then(|text| input_result.map(|()| text));
        json!({
            "capture_first_frame_ms": first_frame.and_then(|frame| start_timer.finish(|| frame)).map(ms),
            "first_nonempty_partial_ms": partial.filter(|time| stop.is_some_and(|stop| *time < stop))
                .and_then(|time| start_timer.finish(|| time)).map(ms),
            "stop_to_final_ms": stop.filter(|_| result.is_ok())
                .and_then(|stop| done?.checked_duration_since(stop)).map(ms),
            "open_ms": opened.map(ms),
            "final_ms": done.filter(|_| result.is_ok()).and_then(|done| start_timer.finish(|| done)).map(ms),
            "error": result.as_ref().err(),
            "text": result.ok(),
        })
    })
}

#[cfg(all(test, target_arch = "aarch64"))]
#[test]
fn paced_pcm_uses_native_stream_and_rejects_silence() {
    let root = tempfile::tempdir().unwrap();
    let (catalog, _) = super::fixture_catalog(root.path());
    let crate::local_models::SessionSource::Local(model) =
        catalog.snapshot(crate::local_models::PARAFORMER).unwrap()
    else {
        panic!("expected local fixture source");
    };
    let reason = verify_performance_model(
        crate::local_models::PARAFORMER,
        &model.directory,
        &model.runtime,
    )
    .unwrap_err();
    assert!(reason.contains("does not match the pinned model"));
    let mut clip = Packet {
        rate: RATE as f64,
        channels: 1,
        samples: vec![0.3; RATE / 5],
    };
    let row = measure_live(&model, "zh", &clip);
    assert_eq!(row["text"], "synthetic");
    assert!(row["error"].is_null());
    let first_frame = row["capture_first_frame_ms"].as_f64().unwrap();
    assert!(
        row["first_nonempty_partial_ms"]
            .as_f64()
            .is_none_or(|partial| partial >= first_frame)
    );
    assert!(row["stop_to_final_ms"].is_number());

    clip.samples.fill(0.0);
    let row = measure_live(&model, "zh", &clip);
    assert!(row["capture_first_frame_ms"].is_number());
    assert!(row["error"].is_string());
    assert!(row["stop_to_final_ms"].is_null());
    assert!(row["text"].is_null());
}
