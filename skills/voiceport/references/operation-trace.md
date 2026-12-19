# Software update and dictation Trace IDs

This guide is available offline with `voiceport skills get trace` or in the installed Skill's `references/operation-trace.md`.

## Inspect an update on macOS

On 软件更新 select the UUID beside 检查 Trace ID, 下载 Trace ID or 安装 Trace ID and press ⌘C. The same ID appears in `app update status` under `data.trace.trace_id`, with `data.trace.operation` set to `check`, `download` or `install`. Save the download ID before confirming a manual installation. A busy rejection keeps the current ID. Older builds may omit `trace` or only record release checks.

```sh
voiceport --json app update status
voiceport --json app update trace TRACE_ID
```

Use the same `--socket ABSOLUTE_PATH` before `app` in both commands for a custom instance. The second command reads local records without contacting the App or GitHub. It works after exit. Read `data.events` in order and compare `elapsed_ms` within this ID. The `started` event records `origin` (`manual_check`, `automatic_check` or `cli_check`) and `current_version`. The `checked` event records `outcome` and the verified `latest_version`. `unsupported_installation`, `worker_unavailable` and `interrupted` identify local failures. When `outcome` is `lookup_failed`, `checked.reason` gives a fixed cause: `network` (connection or network failure, including TLS or proxy rejection), `timeout` (request or GitHub CLI timeout), `http_status` (non-success HTTP status or restricted/rate-limited response), `parse` (response, version or asset parse/validation failure; not a transport connection failure), `cli` (GitHub CLI unavailable, authentication or exit failure), or `unknown` (local condition or unclassified failure). Older rows without `reason` remain readable and mean the cause is unknown. Successful outcomes omit `reason`. A failed lookup has no new `latest_version` even if the live snapshot retains a stale one.

In the workbench, 系统 → 诊断记录 lists retained local dictation, update and operation traces with time, Trace ID, operation/stage, result or failure reason, and target/route. Use the filter for errors only, copy the selected Trace ID, or open the log directory. It shows at most the newest 200 rows and notes when older rows are truncated. `voiceport app open diagnostics` opens the same page when `data.app_open_workbench` includes `diagnostics`.

`download_started.check_id` identifies the check that supplied the candidate. Automatic retries and automatic installation keep the download ID. A manual retry gets a new ID with `retry_of` pointing back. Cancelling automatic installation leaves the download running.

**To find a manual installation after exit**, query the saved download ID. Run `voiceport --json app update trace INSTALL_ID` once for each UUID in `data.install_ids`, using the same socket. Each `install_started.download_id` links back to the download. The optional list follows the order of retained starts. Each `events` array contains only the requested ID. Check each attempt separately, including `install_deferred`, `install_blocked` and `failed`. A later attempt can be incomplete.

- Group `transfer` rows by `attempt` and `route`. A new `attempt_started` resets `received` to zero. `response_received` and `cli_started` precede the first observed bytes (`first_body`). `last_progress_ms` is relative to that attempt and `idle_ms` measures the gap at observation. Regular `progress` samples are at least six seconds apart. An observed two-second gap in a partial transfer of known size can produce `stalled`, followed by `resumed` on growth.
- At `body_complete` the UI may still show 99% while waiting for confirmation. Check `cli_exited` or `cli_exit_failed` for an observed process exit. Check `attempt_finished.outcome` for the actual transfer result. `verification_started` can show 100%. `digest_verified` records the hash check. Only `ready` indicates a staged package.
- For `invalid_asset`, check `failed.reason`. A confirmed size mismatch gives `length` before verification. Other response rejections give `transfer`. Partial progress, a timeout or a nonzero CLI exit alone cannot establish a size mismatch. An equal-size package with the wrong SHA-256 gives `received`, then `verification_started`, then `failed` with reason `verification`.
- `waiting_for_install` can persist until it is safe to quit. Check `handoff`, `helper_started`, `shutdown.acknowledged`, `old_process_exited` and `replaced` in order. `launch_requested` or `launch_uncertain` alone leaves the outcome open. Only `restart_confirmed` verifies the new process, version, installation, control instance and replacement identity. `rollback_restored` covers the old bundle only. `helper_elapsed_ms` measures the helper segment. `elapsed_ms` continues from the last recorded value and excludes the unknown handoff gap.

Check `data.start_retained` and the live `data.trace.write_failed` flag. The private journal is stored under `~/Library/Application Support/VoicePort/diagnostics/<instance>/` (`default`, `test`, `acceptance`, or a sanitized custom-socket label and hash), with `update.jsonl` and `update.jsonl.previous` up to 64 KiB each, separate from dictation. Legacy `<socket>.update.jsonl` rows remain readable; new rows are written only to the app data directory. A retained install link can outlast every download event. Missing links or events leave outcomes unknown. `not_found` (6) means no matching retained rows, `busy` (4) allows a later read, and `trace_unavailable` means the journal could not be read safely. Do not run a new check just to read an old trace.

From a macOS source checkout with cached dependencies, run the synthetic update scenarios with the real CLI and an isolated control endpoint. `--updates` belongs only to the debug fixture. It is unavailable on the installed App and CLI.

```sh
cargo build --offline --locked -p voiceport-cli --bin voiceport
cargo run --offline --locked -p voiceport-macos --example control_product_fixture -- "$PWD/target/debug/voiceport" --updates
```

## Find and read the matching attempt

In the macOS workbench, expand 听写结果 → 投递详情 and select the Trace ID beside the result or attempt you are investigating. The latest GUI attempt is also in `voiceport --json status` under `data.input.trace.trace_id`. A preserved result may belong to an earlier attempt. Check `data.input.trace.generation` against `data.input.gui_receipt.generation` for the current attempt. Keep the same instance socket throughout and use the App PID and bundle path to identify live status. A new dictation gets a new Trace ID. An explicit retry of the same recording keeps the ID and advances the generation.

```bash
voiceport --json --socket /absolute/path/control.sock status
voiceport --json --socket /absolute/path/control.sock dictation trace TRACE_ID
voiceport --json --socket /absolute/path/control.sock trace TRACE_ID
```

With the normal instance, omit `--socket` in both commands. The second command reads local retained events even after the App exits. It returns `data.trace_id`, `data.trigger_retained` and `data.events` in journal order. Group events by `generation`. Compare `elapsed_ms` within an ID. `duration_ms` is nullable and the trigger's `unix_ms` supplies a wall-clock anchor when available. `trigger_retained:false`, a live `data.input.trace.write_failed:true`, or missing events limit what the trace can establish. `not_found` (6) means this instance has no retained matching record. `busy` (4) permits a later read. `trace_unavailable` means the journal could not be read safely. Export contains fixed fields and counts. Routine diagnosis uses neither a transcript nor target text, audio, credentials or clipboard contents.

`voiceport --json trace TRACE_ID` reads any operation trace without knowing its kind. On macOS it checks the operations journal first, then dictation, then update, and returns `data.kind` (`operations`, `dictation` or `update`), `data.start_retained` (dictation also retains `trigger_retained`) and `data.events`. On the Windows desktop it reads the default instance's operations journal. The existing `dictation trace` and `app update trace` commands keep their original response fields.

Dictation, update and operation records persist in `~/Library/Application Support/VoicePort/diagnostics/<instance>/` as `audio-capture.jsonl`, `update.jsonl` and `operations.jsonl` with `.previous` copies, each up to 64 KiB. On Unix the directory is owned by the current user with mode 0700 and files are single-link 0600; the Windows desktop relies on the default ACL of `%LOCALAPPDATA%` plus regular-file and reparse-point checks rather than Unix modes. Legacy `<socket>.audio-capture.jsonl`, `<socket>.update.jsonl` and `<socket>.operations.jsonl` rows remain readable on Unix and are merged into the diagnostics page with persistent rows; the Windows desktop uses `%LOCALAPPDATA%\VoicePort\diagnostics\default/operations.jsonl` and does not read legacy sidecars. The workbench 系统 → 诊断记录 page lists dictation, update and operation traces from the same directory. Operation records use separate random Trace IDs and fixed operation, stage, outcome, reason, route, copy route, counts and related Trace IDs only. `file status` adds `data.trace_id`, `sources probe-result` adds `data.trace_id`, and `microphone status` adds `data.test.trace_id` and `observed_trace_id` for that operation. Coverage includes macOS GUI dictation, audio capture/failure/release, transcription, result, delivery milestones and stop guards, explicit copy, software update check/download/install, file transcription (prepare, work, cleanup pending, ready, cancel, finish and export with fixed reasons), source tests (per-source route and probe result, cleanup pending, batch counts), microphone level tests (opening, admitting, checking input, revalidated and end reason), manual selection copy from the dictation page, recent dictations, file transcription, quick history and quick recovery, and Windows dictation/stop/recover/retry/manual copy. Records never contain transcript or selected text, clipboard contents, input-field text, file names, source IDs or labels, device names or UIDs, endpoints or free-form errors. CLI dictation still uses its operation ID and `audio_capture.attempt`.

## Interpret the stages

- `triggered`, `stop_requested` and `cancel_requested` mark requests. `capture_started` marks startup. `failure.stage` distinguishes `opening`, `input_node`, `starting`, `first_frame` and other recorded audio phases. A later `released` observes the audio slot release for a logged fault. `capture_sealed` supplies its outcome and the summary actually available.
- A normal cancelled capture may show `capture_sealed.outcome:"cancelled"`, `summary.signal:"unknown"`, and `null` `summary.callbacks`, `summary.observed_frames` and `first_frame_ms`, even when frames had arrived. `cancel_requested` is the request and `transcription.state:"cancelled"` gives the disposition. The absence of `released` is expected for an ordinary cancellation. To confirm live cleanup before another operation starts, correlate ID and generation on the same socket and PID, and check `data.state:"idle"`, `data.pending:false` and `data.audio_input_busy:false`. An offline trace on its own cannot establish release for that cancellation.
- `transcription_started` records execution. `transcription.state:"completed"` and `result_ready` mean transcription finished and the result became available in the panel. `recovery_available` marks retained audio or a fragment. A subsequent `retry_requested` belongs to the new generation.
- Read the last settled `delivery` for that generation. Its `receipt` includes `state`, `stopped`, `submittedOperations` and `confirmedOperations`. `confirmed` records readback of submitted operations. `submitted` records submission. `partiallySent` or `uncertain` requires checking the target before any manual resend. `check:"readback"` with 2 submitted and 1 confirmed means the second submission lacks confirmation. `copied` records an explicit copy outcome for the same result generation, separately from target delivery.
- `check:"menu_focus_restore"` locates a refusal before final target delivery. `guard:"menu_restore_expired"` means the menu return deadline elapsed. `focus_application_changed` requires a different observed application, `focus_element_changed` a different observed element, `focus_read_cannot_complete` the specific AX error, and `focus_unknown` insufficient evidence for a narrower reason. Each reason describes the observation. The initiating cause remains unknown unless independently observed.

## Locate an interrupted write

For the same ID and generation, inspect the last settled `delivery`. An earlier milestone establishes progress only up to that point. `method` is the selected transport. The GUI and `receipt` count operations. The optional `route` and `progress` below describe keyboard and terminal delivery. Treat absent or `null` values as unknown, including on older logs and other transports.

- `route.target` is the classification at capture. `route.basis` records the matching branch. An identified `terminal` uses `terminal_label` or `terminal_label_web_field_class`. When a localized web field lacks class information, an empty `ambiguous_web_field` uses `unmarked_empty_final_only` with `method:"terminal"` and no preview writes. A nonempty `web_editor` uses `unmarked_nonempty` with `keyboard_final` and readback. Other keyboard routes include `web_editor` with `web_ancestor` and `app_editor` with `app_rule`.
- `progress.expected_utf16`, `submitted_utf16` and `confirmed_utf16` count sanitized payload units, excluding surrounding text and the original selection. An emoji such as 🙂 uses two UTF-16 units. The final total may be unknown during preview. Count a stable terminal prefix once. Terminal submissions have no content acknowledgement, so `confirmed_utf16` is `null` even when `confirmedOperations` is 0.
- `check` locates the stop. `pre_write` checks the target and `submission` includes the write boundary. `check:"readback"` locates a confirmation check. `guard:"readback"` indicates timeout. `progress.comparison` can show `unchanged` or `text_matched_selection_differs` at that deadline. `matched` records exact confirmation. `selection_changed`, `text_changed` and `text_and_selection_changed` describe differences from the prior snapshot. These differences cannot establish a received prefix. A failed focus check can leave comparison unknown. Use the final outcome if a transient mismatch resolves.

An ambiguous field may allow all five submissions without any echo. If the guard instead sees a shorter, nonempty prefix before the third write, expect `pre_write`, `ownership`, `shorter_prefix` and `partiallySent`. For example, with `100 / 40 / null` and `progress.observed_prefix_utf16:20`, 40 units were submitted and 20 were visible in that snapshot. The guard stopped the remaining 60. The visible prefix gives no acknowledgement. `prefix_mismatch` indicates other divergent text and `echo_lost` means a previously observed echo became empty. A `null` comparison alone cannot establish the absence of echo.

For a synthetic 100-unit web input, 1 submission and 0 confirmations with progress `100 / 20 / 0` and `unchanged` establish that the remaining 80 units were never submitted. Even identical observations can accompany different receiver contents. A terminal with 5 submissions, 0 confirmations and `100 / 100 / null` has submitted all units. Reception remains unverified. Check the target before any manual resend.

## Reproduce and compare

With authorization, use the original shortcut or quick-panel action and the same synthetic input in an isolated target. Save separate stable and failing IDs and their exports. Repeat the same conditions after the fix. Compare the first failed stage, check and guard, the final submitted/confirmed counts, and the explicit same-generation copy outcome. For a 2/1 readback stop, check for zero further writes after the target focus returns and after a late completion. For cancellation, check live idle and audio slot state and read the previous ID again to confirm its evidence still belongs to the earlier result.

The following are source-checkout commands for macOS, using already cached Cargo dependencies. They exercise the shipped code with private socket directories and synthetic inputs.

```bash
cargo test --offline --locked -p voiceport-control --lib trace::journal
cargo test --offline --locked -p voiceport-control --lib trace::operations
cargo test --offline --locked -p voiceport-cli --test operation_trace
cargo test --offline --locked -p voiceport-macos --test dictation_page_native
cargo test --offline --locked -p voiceport-macos --lib -- delivery::compatibility_matrix controller::operation_trace
cargo test --offline --locked -p voiceport-macos --test stop_failure -- --case orca-input-routes
cargo test --offline --locked -p voiceport-macos --test stop_failure -- --case gui-delivery
cargo build --offline --locked -p voiceport-cli --bin voiceport
cargo run --offline --locked -p voiceport-macos --example control_product_fixture -- "$PWD/target/debug/voiceport" --audio-start
```

The workbench test checks selectable IDs and separation of adjacent results. The delivery tests use a synthetic focus and receiver, including the menu return deadline, changed or unavailable application, and stable delivery. The audio fixture runs the App's native event loop and actual CLI against a synthetic capture and ASR backend. It covers failure, retry, cancellation, logging failure and offline readback after exit. The full offscreen AppKit replay of a 2/1 write and a 24/24 control is maintainer evidence using a hidden text view and a private pasteboard. That replay uses test seams for the shortcut, audio, ASR and target operations. System menu activation and cross-process desktop delivery require separate authorized verification.
