use super::invalid;
use std::path::PathBuf;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use voiceport_control::{FileFormat, Response};
use voiceport_core::audio::MAXIMUM_LOCAL_FILES;

pub(super) async fn execute(args: &[String]) -> Result<Response, Response> {
    let (mut model, mut language) = (None, None);
    let (mut output_dir, mut format) = (None, None);
    let mut paths = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let option = match arg.as_str() {
            "--model" if model.is_none() => &mut model,
            "--language" if language.is_none() => &mut language,
            "--output-dir" if output_dir.is_none() => &mut output_dir,
            "--format" if format.is_none() => &mut format,
            "--" => {
                paths.extend(args.map(PathBuf::from));
                break;
            }
            path if is_value(path) => {
                paths.push(PathBuf::from(path));
                continue;
            }
            _ => return Err(invalid()),
        };
        *option = Some(
            args.next()
                .filter(|value| is_value(value))
                .ok_or_else(invalid)?
                .clone(),
        );
    }
    if !(1..=MAXIMUM_LOCAL_FILES).contains(&paths.len())
        || paths.iter().any(|path| path.as_os_str().is_empty())
    {
        return Err(invalid());
    }
    let model = model.ok_or_else(invalid)?;
    let output_dir = output_dir.map(PathBuf::from);
    let output = match (output_dir.as_deref(), format.as_deref()) {
        (None, None) => None,
        (Some(dir), format) if dir.is_absolute() => Some((
            dir,
            format
                .unwrap_or("text")
                .parse::<FileFormat>()
                .map_err(|_| invalid())?,
        )),
        _ => return Err(invalid()),
    };
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        let language = language.unwrap_or_else(|| "auto".into());
        let mut data = serde_json::json!({
            "source": model,
            "language": language,
            "destination": {"kind": "on_device"},
            "delivery": "none",
        });
        let subtitles = output.is_some_and(|(_, format)| format == FileFormat::Srt);
        let (paths, mut results) = run_cancellable(move |cancel, interrupted| {
            let results = if let [path] = paths.as_slice() {
                let result = voiceport_macos::transcribe_local_file(
                    path, &model, &language, &cancel, subtitles,
                )?;
                vec![Ok(result)]
            } else {
                voiceport_macos::transcribe_local_batch(
                    &paths,
                    &model,
                    &language,
                    &cancel,
                    interrupted,
                    subtitles,
                )?
            };
            Ok((paths, results))
        })
        .await?;
        if paths.len() == 1 && output.is_none() {
            let result = results
                .remove(0)
                .expect("single-file recognition reports errors directly");
            data["text"] = result.text.into();
            return Ok(Response::ok(data));
        }
        batch_response(data, &paths, results, output)
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        let _ = (model, language, output);
        Err(Response::error(
            "unsupported",
            "Local file transcription requires an Apple Silicon macOS CLI.",
        ))
    }
}

fn is_value(value: &str) -> bool {
    !value.is_empty() && !value.starts_with("--")
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn batch_response(
    mut data: serde_json::Value,
    paths: &[PathBuf],
    results: Vec<Result<voiceport_macos::FileTranscript, voiceport_control::Failure>>,
    output: Option<(&std::path::Path, FileFormat)>,
) -> Result<Response, Response> {
    let failed = results.iter().any(Result::is_err);
    let mut export_failed = false;
    if let Some((directory, format)) = output {
        use serde_json::json;
        use voiceport_macos::file_export::{ExportError, save_batch};
        let successes: Vec<_> = paths
            .iter()
            .zip(&results)
            .filter_map(|(path, result)| Some((path.as_path(), result.as_ref().ok()?)))
            .collect();
        let outcomes = save_batch(directory, format, successes.iter().copied());
        let written_count = outcomes.iter().filter(|result| result.is_ok()).count();
        let failed_count = outcomes.len() - written_count;
        export_failed = failed_count != 0;
        let receipts: Vec<_> = successes
            .into_iter()
            .zip(outcomes)
            .map(|((path, _), result)| match result {
                Ok(output) => json!({"path": path, "output": output}),
                Err(error) => json!({"path": path, "error": {
                    "code": error.code(),
                    "message": if matches!(error, ExportError::Write) {
                        "无法将结果保存到所选目录。"
                    } else {
                        error.message()
                    }
                }}),
            })
            .collect();
        data["export"] = json!({
            "format": format.extension(), "written": written_count, "failed": failed_count,
            "results": receipts,
        });
    }
    data["results"] = paths
        .iter()
        .zip(results)
        .map(|(path, result)| match result {
            Ok(result) => serde_json::json!({"path": path, "text": result.text}),
            Err(error) => serde_json::json!({"path": path, "error": error}),
        })
        .collect();
    let mut response = if failed {
        Response::error("batch_failed", "一个或多个文件未能完成转写。")
    } else if export_failed {
        Response::error("export_error", "一个或多个转写结果未能保存。")
    } else {
        return Ok(Response::ok(data));
    };
    response.data = data;
    Err(response)
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
struct InterruptRegistration(signal_hook_registry::SigId);

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl Drop for InterruptRegistration {
    fn drop(&mut self) {
        signal_hook_registry::unregister(self.0);
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
async fn run_cancellable<T: Send + 'static>(
    operation: impl FnOnce(voiceport_core::CancellationToken, &AtomicBool) -> Result<T, Response>
    + Send
    + 'static,
) -> Result<T, Response> {
    use tokio::signal::unix::{SignalKind, signal};
    let kind = SignalKind::interrupt();
    let setup_error =
        |_| Response::error("transcription_error", "无法处理本地文件转写的中断信号。");
    let cancelled = || Response::error("cancelled", "文件转写已取消。");
    let interrupted = Arc::new(AtomicBool::new(false));
    let latch = interrupted.clone();
    // Register before Tokio's wakeup hook. The blocking worker must see an
    // already delivered SIGINT without waiting for the reactor or async task.
    // SAFETY: The callback only stores to a lock-free atomic. Arc cloning,
    // token cancellation, and hook removal all occur outside signal context.
    let hook = unsafe {
        signal_hook_registry::register(kind.as_raw_value(), move || {
            latch.store(true, Ordering::SeqCst);
        })
    }
    .map_err(setup_error)?;
    let _registration = InterruptRegistration(hook);
    let mut interrupt = signal(kind).map_err(setup_error)?;
    let cancel = voiceport_core::CancellationToken::new();
    let worker_cancel = cancel.clone();
    let worker_interrupt = interrupted.clone();
    let mut worker =
        tokio::task::spawn_blocking(move || operation(worker_cancel, &worker_interrupt));
    let result = tokio::select! {
        biased;
        _ = interrupt.recv() => {
            cancel.cancel();
            // Keep the CLI alive until the native call and its private files are released.
            let _ = worker.await;
            return Err(cancelled());
        }
        result = &mut worker => result,
    };
    if interrupted.load(Ordering::SeqCst) {
        return Err(cancelled());
    }
    result.map_err(|_| Response::error("transcription_error", "本地文件转写未能完成。"))?
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn batch_reports_both_success_and_failure_in_one_response() {
        let paths = ["first.wav", "bad.wav", "first.wav"].map(PathBuf::from);
        let base = json!({"delivery": "none"});
        let mixed = batch_response(
            base.clone(),
            &paths,
            vec![
                Ok(voiceport_macos::FileTranscript::plain("one")),
                Err(voiceport_control::Failure {
                    code: "invalid_audio".into(),
                    message: "bad fixture".into(),
                }),
                Ok(voiceport_macos::FileTranscript::plain("one")),
            ],
            None,
        )
        .unwrap_err();
        assert_eq!(mixed.exit_code(), 1);
        assert_eq!(mixed.error.unwrap().code, "batch_failed");
        assert_eq!(
            mixed.data,
            json!({"delivery": "none", "results": [
                {"path": "first.wav", "text": "one"},
                {"path": "bad.wav", "error": {"code": "invalid_audio", "message": "bad fixture"}},
                {"path": "first.wav", "text": "one"},
            ]})
        );
        let success = batch_response(
            base,
            &paths,
            paths
                .iter()
                .map(|_| Ok(voiceport_macos::FileTranscript::plain("ok")))
                .collect(),
            None,
        )
        .unwrap();
        assert_eq!(success.exit_code(), 0);
        assert_eq!(
            success.data["results"].as_array().unwrap().len(),
            paths.len()
        );
    }

    #[test]
    fn explicit_export_reports_written_paths_and_save_failures() {
        use std::fs;
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path();
        fs::write(directory.join("episode.md"), b"existing").unwrap();
        let paths = ["one/episode.wav", "failed.wav", "two/episode.mp3"].map(PathBuf::from);
        let invalid_audio = || voiceport_control::Failure {
            code: "invalid_audio".into(),
            message: "bad fixture".into(),
        };
        let mixed = batch_response(
            json!({}),
            &paths,
            vec![
                Ok(voiceport_macos::FileTranscript::plain("[link](local)")),
                Err(invalid_audio()),
                Ok(voiceport_macos::FileTranscript::plain("last")),
            ],
            Some((directory, FileFormat::Markdown)),
        )
        .unwrap_err();
        assert_eq!(mixed.error.unwrap().code, "batch_failed");
        assert_eq!(mixed.data["results"][1]["error"]["code"], "invalid_audio");
        assert_eq!(
            mixed.data["export"],
            json!({
                "format": "md", "written": 2, "failed": 0,
                "results": [
                    {"path": paths[0], "output": directory.join("episode-2.md")},
                    {"path": paths[2], "output": directory.join("episode-3.md")},
                ],
            })
        );
        assert_eq!(fs::read(directory.join("episode.md")).unwrap(), b"existing");
        assert_eq!(
            fs::read_to_string(directory.join("episode-2.md")).unwrap(),
            "# 转写结果\n\n    [link](local)\n"
        );
        assert_eq!(
            fs::read_to_string(directory.join("episode-3.md")).unwrap(),
            "# 转写结果\n\n    last\n"
        );
        assert_eq!(fs::read_dir(directory).unwrap().count(), 3);

        let partial = batch_response(
            json!({}),
            &[PathBuf::from("invalid\0stem.wav"), paths[2].clone()],
            vec![
                Ok(voiceport_macos::FileTranscript::plain("cannot save")),
                Ok(voiceport_macos::FileTranscript::plain("saved")),
            ],
            Some((directory, FileFormat::Text)),
        )
        .unwrap_err();
        assert_eq!(partial.error.unwrap().code, "export_error");
        assert_eq!(partial.data["results"][0]["text"], "cannot save");
        assert_eq!(partial.data["export"]["written"], 1);
        assert_eq!(partial.data["export"]["failed"], 1);
        assert_eq!(
            partial.data["export"]["results"][0]["error"]["code"],
            "export_error"
        );
        assert_eq!(fs::read(directory.join("episode.txt")).unwrap(), b"saved");
        assert_eq!(fs::read_dir(directory).unwrap().count(), 4);

        let empty = batch_response(
            json!({}),
            &paths,
            paths.iter().map(|_| Err(invalid_audio())).collect(),
            Some((directory, FileFormat::Text)),
        )
        .unwrap_err();
        assert_eq!(empty.error.unwrap().code, "batch_failed");
        assert_eq!(
            empty.data["export"],
            json!({"format": "txt", "written": 0, "failed": 0, "results": []})
        );
        assert_eq!(fs::read_dir(directory).unwrap().count(), 4);
    }

    #[tokio::test]
    async fn sigint_is_visible_at_worker_boundary_even_before_async_receive() {
        use std::{sync::mpsc, time::Duration};
        use tokio::signal::unix::SignalKind;
        unsafe extern "C" {
            fn raise(signal: std::ffi::c_int) -> std::ffi::c_int;
        }
        const DEADLINE: Duration = Duration::from_secs(5);
        for delayed in [false, true] {
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let (cleaned_tx, cleaned_rx) = mpsc::channel();
            let operation = run_cancellable(move |cancel, interrupted| {
                started_tx.send(()).unwrap();
                if delayed {
                    release_rx.recv_timeout(DEADLINE).unwrap();
                } else {
                    tokio::runtime::Handle::current().block_on(async {
                        tokio::time::timeout(DEADLINE, cancel.cancelled())
                            .await
                            .unwrap();
                    });
                }
                cleaned_tx
                    .send((cancel.is_cancelled(), interrupted.load(Ordering::SeqCst)))
                    .unwrap();
                Ok(Response::ok(json!({"text": "must be discarded"})))
            });
            let interrupt = async {
                started_rx.await.unwrap();
                // SAFETY: The worker starts only after installing the SIGINT hooks.
                // POSIX raise returns after the handler ran on this thread.
                assert_eq!(unsafe { raise(SignalKind::interrupt().as_raw_value()) }, 0);
                if delayed {
                    release_tx.send(()).unwrap();
                    // Hold the current-thread reactor here until the worker reaches
                    // its boundary, so token cancellation cannot hide a lost latch.
                    Some(cleaned_rx.recv_timeout(DEADLINE).unwrap())
                } else {
                    None
                }
            };
            let (result, delayed_observation) = tokio::join!(operation, interrupt);
            let response = result.unwrap_err();
            assert_eq!(response.exit_code(), 130);
            assert!(response.data.is_null());
            let observed = delayed_observation.unwrap_or_else(|| cleaned_rx.try_recv().unwrap());
            assert_eq!(observed, (!delayed, true), "delayed receive: {delayed}");
        }
    }
}
