# Local arm64 macOS Rust development package

Run the complete offline path from any working directory:

```sh
python3 -I /absolute/path/to/voiceport/scripts/verify.py --app-smoke
```

Requires Rust/Cargo 1.95, rustfmt, clippy, Python 3.11+ and macOS codesign/lipo/plutil. Dependencies must already be cached: verification sets `CARGO_NET_OFFLINE=true` and uses the committed lockfile. The default package and verification paths contain no Swift build or test commands. The obsolete Swift sources, manifest and tests have been removed from the current tree and remain available in Git history; compatibility test scripts run Rust checks.

No credentials are needed. Each verifier run creates a fresh synthetic `CODEX_HOME`, canonical `TMPDIR` and unused `VOICEPORT_APP_DIRECTORY` inside an owned temporary scope, then removes that scope afterward. It saves per-command stdout/stderr, argv/cwd/environment differences, expected/actual exits, timeouts, input inventories and artifact hashes under `.voiceport/evidence/` (the exact report path is printed). CLI negative cases deliberately return 1/2 and are distinguished from failed verification. The CLI invalid-auth case reads only the deliberately invalid synthetic fixture.

The entry runs Rust workspace tests/fmt/clippy, the normal locked Rust release package, Python loop/packaging checks, the separate Rust CLI's help/demo/doctor/argument and synthetic-auth cases, its ready/status/shutdown host protocol, and bundle/notice/signature correspondence. The app directly links `voiceport-core`. Its GUI executable is `Contents/MacOS/voiceport-app`, built from `voiceport-macos`; the public CLI is the separate signed `Contents/MacOS/voiceport`, built from `voiceport-cli`. These distinct names coexist on case-insensitive macOS filesystems. No helper daemon or Swift runtime is packaged. The local-model C bridge is compiled into this main using the exact sherpa-onnx 1.12.37 header and macOS Command Line Tools clang/ar; no Cargo dependency was added. Paraformer and Whisper load the separately installed arm64 Orca runtime from `/Applications/Orca.app/Contents/Resources/node_modules/sherpa-onnx-darwin-arm64` by absolute path, so a Finder launch requires no Node or shell PATH. Models remain read-only under `~/Library/Application Support/orca/speech-models`; neither model files nor runtime dylibs are copied into the app. An unavailable selected local model fails clearly instead of using cloud auth. See [local models](LOCAL_MODELS.md) for exact files, supported version, architecture, permissions and limitations. Validation preserves the standalone `release/voiceport-rs` compatibility interface and checks the public CLI. The exact repository `skills/voiceport/` tree is installed under `Contents/Resources/skills/voiceport/`; its core and references are also embedded directly in both CLI entry points for offline, version-matched `skills list/get`. See [CLI and Skill](CLI.md).

`--app-smoke` additionally executes only the bundle's `--smoke-test` and `--check-input-permission` diagnostics. Smoke constructs the native menu and exits before initializing the controller, preferences, permissions, storage, worker or hotkey. Its stdout is exactly `VoicePort Rust app launched: menu ready, no recording or network` followed by a newline. The permission diagnostic emits JSON with boolean `accessibilityTrusted`/`secureInput`, string `bundlePath`/`version`, and `implementation: "rust"`. It requests no permission and inspects no input target. Neither path reads credentials, records audio, accesses the network, delivers input or accesses application storage. Direct execution verifies the permission JSON shape only; an effective TCC identity claim requires a separate Launch Services launch. Verification never uses `--show-window` or an ordinary app launch. Real user audio, targets and active GUI exit remain separate.

## Packaging and product correspondence

```sh
VOICEPORT_APP_DIRECTORY=/unused/path/VoicePort.app bash scripts/package_app.sh
```

Without `VOICEPORT_APP_DIRECTORY`, the destination is `dist/VoicePort.app`. Packaging refuses **any existing destination**, including a symlink, before building or installing. Choose a new unused output path for each run; this protects an existing app that may be running. Packaging stages and validates the complete bundle before reserving the chosen destination and installing it. Tests and the verifier use owned temporary paths and never replace the default app.

`bash scripts/package_app.sh` runs `cargo build --workspace --release --locked`. `--skip-build` performs no compilation and requires existing executable `release/voiceport-macos` and `release/voiceport` products under Cargo metadata's actual `target_directory`. Both modes check supplied licence resources, install both executables, the exact Skill tree and source Info.plist/AppIcon.icns/notices, sign the CLI and bundle with the selected identity (ad-hoc only when no identity is configured), then validate them. `--distribution` additionally requires a Developer ID Application certificate for `VOICEPORT_TEAM_ID`, enables hardened runtime and secure timestamps, and validates exact app/CLI identities and entitlements; it may be combined with `--skip-build`. See [macOS signing, notarization and update identity](MACOS_UPDATES.md) for `release_macos.py`, the manual CI workflow, credentials and interrupted-submission recovery. The committed original microphone icon is installed without regeneration. Version 0.3.3 uses a compact native window with Dictation and Settings tabs, a contextual status notice, and result actions shown when applicable. It is a menu bar utility (LSUIElement=true, Accessory activation policy): its entry belongs in the upper-right menu bar and it does not occupy the Dock. Ordinary launch stays in the menu bar. Clicking its status icon or reopening the app presents only a compact source switcher, hiding any existing full window. The switcher has one open-window icon; Dictation and Settings are tabs inside that explicitly opened window; `--show-window` also explicitly requests the full window on launch. Closing the full window leaves the menu bar utility running. None of these actions starts recording. Unknown/extra arguments fail before Cargo runs. The script resolves the repository from its own path, so an external cwd is supported. `CARGO_TARGET_DIR` is honored through metadata.

Bundle checking takes two explicit paths:

```sh
python3 -I scripts/check_bundle.py APP RUST_MACOS_RELEASE
```

The Python API is `check_bundle.validate(app, rust_macos_release)`. The reviewed architecture is native arm64; no universal/Intel/Windows assertion is made. The checker rejects linked roots/descendants and special files, unexpected bundle files or helper directories, a missing/non-executable main, wrong architecture, altered Info.plist/icon/notices, licence corruption and invalid signatures. Info.plist must equal the source bytes and identify executable `voiceport-app` with mode 0755. The exact MacOS file set is `voiceport-app` and `voiceport`, each mode 0755; no legacy `VoicePort` alias is installed. The Skill directory and file bytes must equal the repository source. The source bundle ID is preserved.

A same-name bundle twin is made with the specified current Rust `voiceport-macos` product and its sibling `voiceport` CLI product, given the same executable modes and independently re-signed after normalizing certificate, timestamp, runtime flags, entitlements and identifiers in temporary copies. Original distribution signatures are verified separately and never modified by this comparison. Each executable must hash identically to its corresponding installed file. This accounts for bundle Info/identifier signature slots rather than equating original and signed bytes. No substituted main is executed. Tests replace the app main with the wrong Rust CLI, re-sign and successfully verify that signature, then require product-correspondence rejection.

Standalone packaging tests require an already built locked workspace release. They use an existing `VOICEPORT_APP_DIRECTORY` read-only when provided; otherwise they package existing products with `--skip-build` into a fresh temporary app:

```sh
python3 -I -m unittest discover -s Tests/PackagingTests -v
```

Negative cases cover unknown arguments, missing release products without implicit rebuilding, custom metadata/output paths from an external cwd, existing output protection, executable modes, wrong re-signed GUI and CLI products, tampered/extra Skill files, missing/tampered/unlisted licence material, unknown declarations/selections, omitted packages, root/descendant symlinks, extra helpers and inventory drift.

## Isolated macOS test ZIP

```sh
python3 -I scripts/macos_artifacts.py test-build dist/test-01
```

Use an unused output path with an existing parent. The command holds the shared host and checkout verification locks, builds offline with the locked workspace, and uses the normal bundle correspondence checks. `--skip-build` uses the existing App and CLI release products from the Cargo target directory selected by this checkout. The packager checks both staged executables for the test profile before archiving. `bash scripts/package_app.sh --test` also builds the ad-hoc bundle on its own. It defaults to `dist/VoicePort Test.app` and is incompatible with `--distribution`.

The ZIP uses `ditto --sequesterRsrc --keepParent` and preserves the single `VoicePort Test.app` root. The command validates the ZIP and manifest in a private staging directory, then publishes `VoicePort-Test-macos-arm64.zip` and `artifact-manifest.json` together in one new directory. An existing destination is preserved. On success, stdout contains a JSON receipt with `manifest_sha256`, version and build for [independent verification](MACOS_UPDATES.md#核验最终-zip-和附件).

Extract into a new location. Finder and the workbench show **VoicePort Test** with bundle ID `io.github.forwaryan.voiceport.test`. If launch is authorized, open that exact bundle and use its CLI:

```sh
test_app='/absolute/extracted/VoicePort Test.app'
"$test_app/Contents/MacOS/voiceport-test" --json status --expect-bundle "$test_app"
"$test_app/Contents/MacOS/voiceport-test" --json app update status
```

Check `data.readiness.instance`, `data.bundle_path`, socket and PID before mutations. Test App and CLI use `/private/tmp/voiceport-test-control-UID/control.sock`. The App ignores inherited `VOICEPORT_CONTROL_SOCKET` and the CLI rejects other explicit `--socket` values. The test profile follows the shipped internal executable names if the outer bundle is moved or renamed.

The bundle ID gives the App its own preference domain. Sources, recent dictations, models and default Codex auth live under `~/Library/Application Support/VoicePort Test/`. Source and model path environment overrides and `CODEX_HOME` are ignored for these defaults. Recordings use `~/Library/Caches/io.voiceport.test-rust-recordings-v1` and plugin credentials use the `VoicePortTest.TranscriptionSources.v1` Keychain service. The test profile skips the regular Orca model and runtime fallback. A fresh Test instance starts with automatic input and the global dictation shortcut off. You can choose a dictation shortcut in Test settings. The fixed global repaste shortcut stays off in Test, including after editing the dictation shortcut. Hardware and permissions remain managed by macOS.

The test workbench shows software updates as disabled. `app update status` reports `state:"disabled"` and `app update check` returns `unsupported`. The App disables automatic checks, downloads and installation, including direct use of its install helper.

## Local certificate-signed preview

Run on native arm64 macOS with a preinstalled Rust toolchain, a cached Cargo registry and an already authorized signing certificate. Supply the previous public ZIP and its SHA-256 from a trusted release record. Use the matching previous source commit or tag. The existing updater fixture covers the next patch version with a higher build number.

```sh
python3 -I scripts/preview_macos.py dist/preview-run \
  --source "$MAIN_SHA" --previous-source "$PREVIOUS_COMMIT" \
  --previous-zip "$PREVIOUS_ZIP" --previous-sha256 "$PREVIOUS_SHA256" \
  --identity "$CERTIFICATE_SHA1" --signing-home "$HOME" \
  --rust-bin "$(dirname "$(rustup which rustc)")"
```

Use an unused run directory with an existing parent. The command holds the host and checkout verification locks and exports both committed source trees under a private directory in `/private/tmp`. Cargo uses its own HOME, registry copy and separate targets. The command rejects Cargo configuration in staging ancestors and records any configuration shipped at either frozen source root. Use `--cargo-registry` if the cache is outside the caller's Cargo home. Only the native certificate lookup and the selected fingerprint's native signature calls use the explicit login HOME. `preview.json` and private logs record the actual signature probe and strict verification before any cold build. Inspect the original probe receipt if it fails or times out. Keychain authorization stays with macOS and the operator.

For publication, set `MAIN_SHA` to the confirmed full commit on remote `main` and check that `preview.json` reports the same `source.commit`. Use the [release acceptance checks](LOOP_EXECUTION.md#发布包隐私扫描与重新验签) for the PR, draft and public download.

The frozen verifier checks both ZIPs and retains the verified candidate App in the private staging directory for executable correspondence and the CLI version check. The command also scans the candidate attachments for host paths and runs the exact updater test from the previous ZIP's source. That fixture checks private staging, signed replacement, busy IPC refusal and rollback after a synthetic process exit.

Use `preview.json` with `status: ready` as the local acceptance receipt. Match a fresh readback of `attachments/` to its `attachments` records for the versioned arm64 ZIP, `INSTALL.zh-CN.md` and `SHA256SUMS.txt`. The receipt links the checked files to the source commits, signer and upgrade test result. Preserve the run directory after a failure and use a new directory for a retry. See [preview signing and trust](MACOS_UPDATES.md#本机签名预览).

## Private same-bundle macOS acceptance

`--acceptance-v1 RUN_ID` is an explicit, single-run arm64 App launch argument. It keeps the normal App bundle identity and uses the ordinary AppKit event loop, Carbon Control+Option+Space Toggle, recorder and local final transcription. `RUN_ID` is a fresh, nonzero 32-character lowercase hexadecimal identifier. The flag is reserved, must appear first, and cannot be combined with diagnostic or update-helper arguments. Test executables reject it. Ordinary launches and the separately packaged Test behavior use their existing paths.

The acceptance App reads only the `configurationV1` string in `~/Library/Preferences/io.github.forwaryan.voiceport.acceptance.v1.plist`, resolved from the effective user's account home. Prepare it as an owned binary property list with mode `0600`, a single key, and a JSON string with these fields:

- `run_id` must match the launch argument.
- `microphone_uid` pins the physical input. The capture lane checks its UID and built-in transport when it opens or reopens the device and when it revalidates the same engine after a configuration notice.
- `orca_pid`, `orca_window_title` and `orca_composer_description` supply the designated Orca process and the expected labels. A trusted setup must independently create the dedicated window and composer and arrange for Orca to expose each object's unique `AXIdentifier`, `voiceport-acceptance-RUN_ID-window` and `voiceport-acceptance-RUN_ID-composer`. The markers must be unique to those objects for the lifetime of the run. A title or a snapshot-local tool ID cannot supply this identity. The installed Orca build's ability to expose the required markers must be verified before a physical run.

Before reading the field, VoicePort requires the bound process, explicitly focused AX window, focused text area and the text area's owning window to match. Start requires integer `AXNumberOfCharacters` equal to zero, an empty `AXValue`, and `AXSelectedTextRange` equal to `(0, 0)`. A returned placeholder string is ambiguous in this mode. Missing, ambiguous or mismatched attributes refuse recording. After transcription and before each keyboard post, VoicePort rechecks the process and AX objects, and verifies the last known text and selection. The first post still requires the empty baseline. Keyboard events are addressed by PID and delivered asynchronously. The final AX check observes focus before the post. Testing requires the independently controlled composer to retain focus and independent readback after input. A change after the final check can affect event delivery, and posted events cannot be rolled back.

Prepare a mode `0700` directory at `~/Library/Application Support/VoicePort Acceptance`. Supply only the pinned Whisper Tiny model files in `speech-models/whisper-tiny` and the two pinned sherpa-onnx 2.0.1 libraries in `speech-models/runtime-2.0.1`. Each input must be an owned mode `0400` regular file with no hard or symbolic links. The App creates one fresh run directory named by `RUN_ID`. It streams the assets into that run and checks their exact sizes and hashes against the model catalog and runtime pins before opening the recognizer. Missing, replaced, or mismatched inputs fail without discovery or download. The source and language are fixed to Whisper Tiny and English. Automatic input uses the normal Orca scalar keyboard delivery for the designated composer. The App skips its menus, windows, history, clipboard compatibility routes, repaste shortcut, catalogue discovery and update machinery. It consumes existing microphone and Accessibility grants and does not request them. Speech is unnecessary for Whisper Tiny.

The only CLI entry in this mode is a read-only query with a matching run ID, bundle path and live PID. Use the CLI in the exact candidate bundle:

```sh
"$candidate/Contents/MacOS/voiceport" --acceptance-v1 "$run_id" --json status --expect-bundle "$candidate" --expect-pid "$pid"
```

The App and CLI use `/private/tmp/voiceport-accept-control-UID/control.sock`. The listener rejects ordinary requests, writes, wrong IDs and wrong PIDs before main-thread dispatch. The CLI does not accept a socket override in this mode. `data.acceptance` identifies the run, preference domain, cache, local destination and effective shortcut. Ordinary and Test listeners reject the acceptance-only request. Use the matched App's normal OS termination path and verify its exact PID and socket release. Reserve a new run ID after any run directory was created. An interrupted directory is retained for inspection, and the App does not sweep prior runs.

This mode isolates product-owned state. Before any approved same-host test, verify the final signed artifact against the existing approved identity, the launch mechanism's delivery of the arguments and PID, actual App permissions, AppKit saved state and Launch Services behavior, and the absence of a competing normal launch or global shortcut owner. A launch that loses every acceptance argument is indistinguishable from an ordinary launch. Verify the target AX element and normal termination of the exact process without disturbing the daily App. Use real capture callbacks with positive signal from the pinned built-in route, the second Carbon Toggle, and independent composer and clipboard readback for physical end-to-end evidence. System input inventory and synthetic fixtures alone cannot establish the tap or delivery result.

## Product inputs and licence materials

Complete product manifests include `.gitignore`, Cargo manifests and lockfile, README/THIRD_PARTY_NOTICES, and all regular inputs under Tests/crates/scripts/resources/automation/docs/skills, including new/untracked files. Entries have path/bytes/SHA256/mode and a directory set. New/deleted/content/mode changes fail start/end equality; symlink/special inputs fail closed. target/.build/dist, private evidence/coordination, root planning and generated pycache are excluded. This is a run-integrity check, not the coordinator's independent acceptance freeze.

`resources/third-party/manifest.json` records the locked native target/feature graph, crate public source/version/SPDX, scope and choice, source-relative material paths, byte counts/hashes and Cargo input hashes. The installed copy is `Contents/Resources/third-party/`. Runtime reachability does not mean every object is linked. Build tools/proc macros, dev overlap and excluded-platform lock records are separately labelled. Dev/build materials are included conservatively; lock-only excluded platforms are recorded without pretending they ship in this native executable.

Full supplied licence alternatives are retained. The recorded selection prefers MIT in OR expressions, else Apache-2.0; AND terms are retained together. Embedded components keep their own notices regardless of the crate-level choice. Source copyright/attribution files are copied in full as supplementary materials, including ring/BoringSSL/fiat/once_cell headers and licence files. The MPL-2.0 package includes its complete cached package source rather than only a link. CDLA certificate-data and Unicode terms are included. Existing GPT Voice MIT attribution remains in the top-level notice and bundle.

The native inventory currently contains 153 packages and 954 material files. For objc2-family archives that omit their repository licensing declaration and full standard terms, `resources/license-sources/` retains declarations from each exact upstream commit and full applicable SPDX 3.26.0 MIT/Apache-2.0/Zlib texts. The generator pins their hashes, checks the crate's version/commit/declaration, records source URLs, and installs those texts with the original Cargo metadata and commit evidence. The standard templates and upstream SDK derivation caveat are retained unchanged; copyright holders are not invented. Missing, altered or linked supplemental sources fail offline validation.

To refresh after a deliberate dependency/feature change, run `python3 -I scripts/license_materials.py --generate`, review actual source materials/choices and the manifest diff, then verify. Packaging only checks; it never silently regenerates or uses a cache path as a substitute for shipped texts. Missing/unknown declarations, missing/tampered/unlisted resources and Cargo input drift fail. Only the native aarch64-apple-darwin graph is reviewed. This is local development material completeness, not legal approval, project licence selection, notarization or permission for external release.

## Trust boundaries

The public inventory uses schema 2: file rows preserve sorted(Path) order, directory names are sorted strings, and directory_modes maps every actual directory path to its POSIX mode. Canonical JSON (sort_keys, compact separators) of schema/missing/files/directories/directory_modes is hashed before adding sha256. Every required root and descendant is lstat checked before enumeration; missing roots, wrong types, symlinks and special files fail. Old three-field freeze digests and schema-1 public digests are different formats.

Licence checking reconstructs the expected native Cargo metadata package/feature/scope graph and reviewed choices from locked inputs and read-only cached upstream source. It recomputes the expected complete material set, bytes and hashes without writing or regenerating resources. The source manifest must match this authority, then the installed manifest must equal that validated source. Missing/extra/duplicate packages, unknown declaration or choice, omitted build inputs, changed feature/scope/source identity and self-consistent material omission fail. The cache is used as a pinned source reference, not as a substitute for installed texts. Native metadata features include conservative workspace/dev unification; the separately recorded normal/build Cargo tree distinguishes release reachability from that superset.
