# Dictation Trace ID

This guide is available offline with `voiceport skills get trace` or in the installed Skill's `references/operation-trace.md`.

## Find and read the matching attempt

In the macOS workbench, expand 听写结果 → 投递详情 and select the Trace ID beside the result or attempt you are investigating. The latest GUI attempt is also in `voiceport --json status` under `data.input.trace.trace_id`. A preserved result may belong to an earlier attempt. Check `data.input.trace.generation` against `data.input.gui_receipt.generation` for the current attempt. Keep the same instance socket throughout and use the App PID and bundle path to identify live status. A new dictation gets a new Trace ID. An explicit retry of the same recording keeps the ID and advances the generation.

```bash
voiceport --json --socket /absolute/path/control.sock status
voiceport --json --socket /absolute/path/control.sock dictation trace TRACE_ID
```

With the normal instance, omit `--socket` in both commands. The second command reads local retained events even after the App exits. It returns `data.trace_id`, `data.trigger_retained` and `data.events` in journal order. Group events by `generation`. Compare `elapsed_ms` within an ID. `duration_ms` is nullable and the trigger's `unix_ms` supplies a wall-clock anchor when available. `trigger_retained:false`, a live `data.input.trace.write_failed:true`, or missing events limit what the trace can establish. `not_found` (6) means this instance has no retained matching record. `busy` (4) permits a later read. `trace_unavailable` means the journal could not be read safely. Export contains fixed fields and counts. Routine diagnosis uses neither a transcript nor target text, audio, credentials or clipboard contents.

## Interpret the stages

- `triggered`, `stop_requested` and `cancel_requested` mark requests. `capture_started` marks startup. `failure.stage` distinguishes `opening`, `input_node`, `starting`, `first_frame` and other recorded audio phases. A later `released` observes the audio slot release for a logged fault. `capture_sealed` supplies its outcome and the summary actually available.
- A normal cancelled capture may show `capture_sealed.outcome:"cancelled"`, `summary.signal:"unknown"`, and `null` `summary.callbacks`, `summary.observed_frames` and `first_frame_ms`, even when frames had arrived. `cancel_requested` is the request and `transcription.state:"cancelled"` gives the disposition. The absence of `released` is expected for an ordinary cancellation. To confirm live cleanup before another operation starts, correlate ID and generation on the same socket and PID, and check `data.state:"idle"`, `data.pending:false` and `data.audio_input_busy:false`. An offline trace on its own cannot establish release for that cancellation.
- `transcription_started` records execution. `transcription.state:"completed"` and `result_ready` mean transcription finished and the result became available in the panel. `recovery_available` marks retained audio or a fragment. A subsequent `retry_requested` belongs to the new generation.
- Read the last settled `delivery` for that generation. Its `receipt` includes `state`, `stopped`, `submittedOperations` and `confirmedOperations`. `confirmed` records readback of submitted operations. `submitted` records submission. `partiallySent` or `uncertain` requires checking the target before any manual resend. `check:"readback"` with 2 submitted and 1 confirmed means the second submission lacks confirmation. `copied` records an explicit copy outcome for the same result generation, separately from target delivery.
- `check:"menu_focus_restore"` locates a refusal before final target delivery. `guard:"menu_restore_expired"` means the menu return deadline elapsed. `focus_application_changed` requires a different observed application, `focus_element_changed` a different observed element, `focus_read_cannot_complete` the specific AX error, and `focus_unknown` insufficient evidence for a narrower reason. Each reason describes the observation. The initiating cause remains unknown unless independently observed.

## Reproduce and compare

With authorization, use the original shortcut or quick-panel action and the same synthetic input in an isolated target. Save separate stable and failing IDs and their exports. Repeat the same conditions after the fix. Compare the first failed stage, check and guard, the final submitted/confirmed counts, and the explicit same-generation copy outcome. For a 2/1 readback stop, check for zero further writes after the target focus returns and after a late completion. For cancellation, check live idle and audio slot state and read the previous ID again to confirm its evidence still belongs to the earlier result.

The following are source-checkout commands for macOS, using already cached Cargo dependencies. They exercise the shipped code with private socket directories and synthetic inputs.

```bash
cargo test --offline --locked -p voiceport-control --lib trace::journal
cargo test --offline --locked -p voiceport-cli --test operation_trace
cargo test --offline --locked -p voiceport-macos --test dictation_page_native
cargo test --offline --locked -p voiceport-macos --lib trace_distinguishes_keyboard_readback_stops_with_the_same_counts
cargo test --offline --locked -p voiceport-macos --test stop_failure -- --case gui-delivery
cargo build --offline --locked -p voiceport-cli --bin voiceport
cargo run --offline --locked -p voiceport-macos --example control_product_fixture -- "$PWD/target/debug/voiceport" --audio-start
```

The workbench test checks selectable IDs and separation of adjacent results. The delivery tests use a synthetic focus and receiver, including the menu return deadline, changed or unavailable application, and stable delivery. The audio fixture runs the App's native event loop and actual CLI against a synthetic capture and ASR backend. It covers failure, retry, cancellation, logging failure and offline readback after exit. The full offscreen AppKit replay of a 2/1 write and a 24/24 control is maintainer evidence using a hidden text view and a private pasteboard. That replay uses test seams for the shortcut, audio, ASR and target operations. System menu activation and cross-process desktop delivery require separate authorized verification.
