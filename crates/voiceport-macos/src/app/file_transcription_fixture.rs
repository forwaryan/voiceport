//! Offscreen AppKit fixture for native actions, decoding, loopback and export.
use super::*;
use crate::{
    FileTranscript,
    file_transcript::SubtitleCue,
    local_models::CHATGPT,
    plugin_process::Custody,
    plugins::{HTTP, Source, Store},
};
use objc2_foundation::{NSIndexSet, NSPoint};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::{Duration, Instant},
};
use voiceport_core::CancellationToken;

const TEXT: &str = "合成音频结果\nSynthetic transcript";
static CALLS: AtomicUsize = AtomicUsize::new(0);
static RELEASE_CANCELLED: AtomicBool = AtomicBool::new(false);

fn transcribe(
    plan: &Plan,
    audio: &Path,
    _: &CancellationToken,
    _: &Custody,
) -> Result<FileTranscript, service::Error> {
    assert_eq!(plan.target.destination, service::Destination::ChatGpt);
    assert_eq!(plan.target.source, CHATGPT);
    assert_eq!(plan.target.language, "en");
    assert_eq!(audio.file_name().unwrap(), "upload.wav");
    assert_eq!(
        fs::metadata(audio).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(audio.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(fs::read(audio).unwrap(), crate::plugin_runtime::sample());
    CALLS.fetch_add(1, Ordering::SeqCst);
    Ok(FileTranscript::plain(TEXT))
}

fn known_failure(
    plan: &Plan,
    audio: &Path,
    cancel: &CancellationToken,
    custody: &Custody,
) -> Result<FileTranscript, service::Error> {
    transcribe(plan, audio, cancel, custody)?;
    Err(service::Error::new("transcription_error", "合成来源失败。"))
}

fn delayed_result(
    plan: &Plan,
    audio: &Path,
    cancel: &CancellationToken,
    custody: &Custody,
) -> Result<FileTranscript, service::Error> {
    let text = transcribe(plan, audio, cancel, custody)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !RELEASE_CANCELLED.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(4));
    }
    assert!(cancel.is_cancelled());
    Ok(text)
}

impl Delegate {
    pub(in crate::app) fn select_cli_file_fixture(&self, paths: &[&Path]) {
        use crate::local_models::{Entry, Model, ModelKind, SessionSource, WHISPER};
        let page = self.file_page_with_bounds(rect(0., 0., PAGE_WIDTH, PAGE_HEIGHT));
        page.fixture.borrow_mut().replace(FixtureChoices::default());
        self.with_controller(|c| {
            page.refresh(c);
            c.language = "en".into();
            if paths.len() == 1 {
                c.file_jobs.use_test_transcriber(known_failure);
            } else {
                c.source_id = WHISPER.into();
                c.catalog.entries.push(Entry {
                    id: WHISPER.into(),
                    title: "Synthetic local model".into(),
                    detail: String::new(),
                    source: Ok(SessionSource::Local(Model {
                        kind: ModelKind::Whisper,
                        managed: false,
                        directory: paths[0].parent().unwrap().to_owned(),
                        runtime: PathBuf::new(),
                        encoder: PathBuf::new(),
                        decoder: PathBuf::new(),
                        joiner: None,
                        tokens: PathBuf::new(),
                    })),
                });
                c.file_jobs.use_test_transcriber(|_, audio, cancel, _| {
                    match fs::read(audio).unwrap().last() {
                        Some(127) => {
                            return Err(service::Error::new(
                                "transcription_error",
                                "合成来源失败。",
                            ));
                        }
                        Some(126) => {
                            let deadline = Instant::now() + Duration::from_secs(5);
                            while !cancel.is_cancelled() {
                                assert!(Instant::now() < deadline);
                                std::thread::sleep(Duration::from_millis(4));
                            }
                        }
                        _ => {}
                    }
                    Ok(FileTranscript::plain(TEXT))
                });
                page.prepare_sources(c);
            }
            page.refresh(c);
        });
        let urls: Vec<_> = paths
            .iter()
            .map(|path| NSURL::fileURLWithPath(&NSString::from_str(path.to_str().unwrap())))
            .collect();
        page.finish_open(self, &NSArray::from_retained_slice(&urls));
        assert!(page.start.isEnabled());
    }

    pub(in crate::app) fn start_cli_file_fixture(&self) {
        self.ivars().file_page.get().unwrap().start(self);
    }

    pub(in crate::app) fn cancel_cli_batch_fixture(&self) {
        let page = self.ivars().file_page.get().unwrap();
        self.with_controller(|c| {
            page.batch
                .borrow_mut()
                .as_mut()
                .unwrap()
                .cancel(&mut c.file_jobs)
        });
    }

    pub(in crate::app) fn complete_cli_file_fixture(&self) {
        let page = self.ivars().file_page.get().unwrap();
        self.with_controller(|c| {
            if page.batch.borrow().is_some() {
                c.file_jobs.use_test_transcriber(|plan, audio, _, _| {
                    assert_eq!(plan.target.destination, service::Destination::OnDevice);
                    assert_eq!(plan.target.language, "en");
                    assert_eq!(fs::read(audio).unwrap().last(), Some(&127));
                    Ok(FileTranscript::plain(TEXT))
                });
            } else {
                c.file_jobs.use_test_transcriber(transcribe);
            }
        });
    }
}

fn drop_item(url: &NSURL) -> Retained<NSPasteboardItem> {
    let item = NSPasteboardItem::new();
    assert!(
        item.setString_forType(&url.absoluteString().unwrap(), unsafe {
            NSPasteboardTypeFileURL
        })
    );
    item
}

fn operation_id(page: &Page) -> String {
    page.operation.borrow().as_ref().unwrap().id.clone()
}

fn assert_no_request(listener: &TcpListener) {
    assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
}

fn destination_confirmation(mtm: MainThreadMarker) {
    let owner = Delegate::new(mtm);
    let mut controller = Controller::new();
    controller.language = "en".into();
    let prefix = "W".repeat(119);
    let long_origin = format!(
        "https://{}.{}.{}.example.invalid",
        "w".repeat(60),
        "w".repeat(60),
        "w".repeat(60)
    );
    let cases = [
        (format!("{prefix}A"), "https://example.invalid".to_owned()),
        (format!("{prefix}B"), "https://example.invalid".to_owned()),
        ("long-domain".into(), long_origin),
        ("short".into(), "https://example.invalid".to_owned()),
    ];
    let store = Store {
        sources: cases
            .iter()
            .map(|(id, origin)| Source {
                id: id.clone(),
                name: "Same name".into(),
                plugin_id: HTTP.into(),
                plugin_version: "1".into(),
                enabled: true,
                config: BTreeMap::from([
                    ("endpoint".into(), format!("{origin}/private?key=synthetic")),
                    ("model".into(), "synthetic".into()),
                ]),
                credential_refs: BTreeMap::new(),
            })
            .collect(),
        ..Store::default()
    };
    store.validate().unwrap();
    controller.catalog.add_configured(&store);
    controller.file_jobs.use_test_transcriber(|plan, _, _, _| {
        Ok(FileTranscript::plain(plan.target.source.clone()))
    });
    owner.ivars().controller.replace(Some(controller));
    let page = owner.file_page_with_bounds(rect(0., 0., PAGE_WIDTH, PAGE_HEIGHT));
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("fixture.wav");
    fs::write(&path, crate::plugin_runtime::sample()).unwrap();
    for (id, origin) in &cases {
        assert!(page.accept_selection(&owner, Ok(path.clone())));
        picker::select_id(&page.source, id);
        page.select_source(&owner);
        assert!(page.start.isEnabled());
        let expected = format!("来源标识：{id}\n音频去向：{origin} · English");
        assert_eq!(page.destination.stringValue().to_string(), expected);
        let previous = page.operation.borrow().as_ref().map(|job| job.id.clone());
        let clipped = id != "short";
        if clipped {
            let mut reviewed = false;
            page.start_with_confirmation(&owner, |detail| {
                reviewed = true;
                assert_eq!(detail, expected);
                let alert = Page::destination_alert(&owner, detail);
                let view = alert.accessoryView().unwrap();
                let scroll = view
                    .subviews()
                    .objectAtIndex(0)
                    .downcast::<NSScrollView>()
                    .unwrap();
                let text = scroll
                    .documentView()
                    .unwrap()
                    .downcast::<NSTextView>()
                    .unwrap();
                assert_eq!(text.string().to_string(), expected);
                assert!(!text.isEditable() && text.isSelectable());
                false
            });
            assert!(reviewed);
            assert_eq!(
                page.operation.borrow().as_ref().map(|job| job.id.clone()),
                previous
            );
            owner.with_controller(|c| assert!(!c.file_jobs.busy()));
        }
        page.start_with_confirmation(&owner, |detail| {
            assert!(clipped, "short detail needs no second confirmation");
            assert_eq!(detail, expected);
            true
        });
        wait_for_state(&owner, page, State::Ready);
        assert_ne!(Some(operation_id(page)), previous);
        assert_eq!(page.result.string().to_string(), *id);
    }
    assert!(page.accept_selection(&owner, Ok(path)));
    picker::select_id(&page.source, &cases[0].0);
    page.select_source(&owner);
    let previous = operation_id(page);
    page.start_with_confirmation(&owner, |_| {
        owner.with_controller(|c| {
            let entry = c
                .catalog
                .entries
                .iter_mut()
                .find(|entry| entry.id == cases[0].0)
                .unwrap();
            let Ok(crate::local_models::SessionSource::Plugin(plugin)) = &mut entry.source else {
                unreachable!();
            };
            plugin
                .source
                .config
                .insert("endpoint".into(), "https://example.invalid/changed".into());
        });
        true
    });
    assert_eq!(operation_id(page), previous);
    assert!(!page.start.isEnabled());
    owner.with_controller(|c| assert!(!c.file_jobs.busy()));
    println!(
        "PASS file destination: long ID tails, long origin, cancellation, one-step short consent, stale configuration"
    );
}

fn source_selection(app: &NSApplication, input: &Path) {
    let owner = Delegate::new(app.mtm());
    owner.ivars().controller.replace(Some(Controller::new()));
    owner.with_controller(|c| {
        c.language = "en".into();
        c.transcript = "untouched dictation result".into();
    });
    let wrong = TcpListener::bind("127.0.0.1:0").unwrap();
    let tail = TcpListener::bind("127.0.0.1:0").unwrap();
    wrong.set_nonblocking(true).unwrap();
    tail.set_nonblocking(true).unwrap();
    let wrong_origin = format!("http://{}", wrong.local_addr().unwrap());
    let tail_origin = format!("http://{}", tail.local_addr().unwrap());
    let store = Store {
        sources: [
            ("first", "ChatGPT · clash", &wrong_origin),
            ("second", "ChatGPT · clash (2)", &wrong_origin),
            ("clash", "ChatGPT", &wrong_origin),
            ("tail", "Tail", &tail_origin),
        ]
        .into_iter()
        .map(|(id, name, origin)| Source {
            id: id.into(),
            name: name.into(),
            plugin_id: HTTP.into(),
            plugin_version: "1".into(),
            enabled: true,
            config: BTreeMap::from([
                ("endpoint".into(), format!("{origin}/transcribe/{id}")),
                ("model".into(), format!("model-{id}")),
            ]),
            credential_refs: BTreeMap::new(),
        })
        .collect(),
        ..Store::default()
    };
    let config = input.with_file_name("synthetic-sources.json");
    store.save(&config).unwrap();
    owner.with_controller(|c| c.catalog.add_configured(&Store::load(&config).unwrap()));
    let owner = &*owner;
    let page = owner.file_page_with_bounds(rect(0., 0., PAGE_WIDTH, PAGE_HEIGHT));
    page.fixture.borrow_mut().replace(FixtureChoices::default());
    let choose = || {
        let input = NSURL::fileURLWithPath(&NSString::from_str(input.to_str().unwrap()));
        page.fixture.borrow_mut().as_mut().unwrap().open = Some(NSArray::from_slice(&[&*input]));
        assert!(unsafe {
            app.sendAction_to_from(
                page.choose.action().unwrap(),
                Some(owner),
                Some(&*page.choose),
            )
        });
    };
    let menu = || page.source.menu().unwrap();
    let select = |index| {
        let row = page.source.itemAtIndex(index).unwrap();
        page.source.selectItem(Some(&row));
        menu().performActionForItemAtIndex(index);
    };
    let start = || {
        assert!(unsafe {
            app.sendAction_to_from(
                page.start.action().unwrap(),
                Some(owner),
                Some(&*page.start),
            )
        });
    };
    choose();
    let index = page.source.indexOfItemWithTitle(ns_string!("Tail"));
    select(index);
    let actual = page.plan.borrow().as_ref().unwrap().target.clone();
    assert_no_request(&wrong);
    assert_no_request(&tail);
    assert!(page.operation.borrow().is_none());
    println!(
        "AppKit selection={:?} index={index} items={} prepared={} destination={:?} requests_before_confirm=0",
        page.source.titleOfSelectedItem().unwrap().to_string(),
        page.source.numberOfItems(),
        actual.source,
        page.destination
            .stringValue()
            .to_string()
            .replace(&tail_origin, "tail")
            .replace(&wrong_origin, "other"),
    );
    assert_eq!(
        actual.source, "tail",
        "the selected Tail row must prepare its own source"
    );
    for (index, (id, title)) in [
        (CHATGPT, "ChatGPT"),
        ("first", "ChatGPT · clash"),
        ("second", "ChatGPT · clash (2)"),
        ("clash", "ChatGPT · clash (3)"),
        ("tail", "Tail"),
    ]
    .into_iter()
    .enumerate()
    {
        select(index as isize);
        assert_eq!(
            page.source.titleOfSelectedItem().unwrap().to_string(),
            title
        );
        assert_eq!(picker::selected_id(&page.source).as_deref(), Some(id));
        assert_eq!(page.plan.borrow().as_ref().unwrap().target.source, id);
    }
    assert_eq!(page.source.numberOfItems(), 5);
    assert_eq!(page.start.title().to_string(), "同意发送并转写");
    assert_eq!(
        page.destination.stringValue().to_string(),
        format!("来源标识：tail\n音频去向：{tail_origin}（本机服务，可能转发） · English")
    );
    assert!(page.start.isEnabled());

    // A lost identity between selection and consent must discard the old plan.
    let row = page.source.selectedItem().unwrap();
    unsafe { row.setRepresentedObject(None) };
    start();
    assert!(page.plan.borrow().is_none() && page.operation.borrow().is_none());
    assert!(!page.start.isEnabled());
    unsafe { row.setRepresentedObject(Some(ns_string!("gone"))) };
    select(index);
    assert!(page.plan.borrow().is_none() && page.operation.borrow().is_none());
    assert!(!page.start.isEnabled());
    assert!(
        page.destination
            .stringValue()
            .to_string()
            .contains("不可用")
    );
    choose();
    select(index);
    let item = drop_item(&NSURL::fileURLWithPath(&NSString::from_str(
        input.to_str().unwrap(),
    )));
    assert!(
        !page
            .view
            .accept_drop(Some(&NSArray::from_slice(&[&*item, &*item])))
    );
    assert!(page.batch.borrow().is_none() && !page.start.isEnabled());
    choose();
    select(index);
    assert!(page.start.isEnabled());
    assert_no_request(&wrong);
    assert_no_request(&tail);

    start();
    let deadline = Instant::now() + Duration::from_secs(5);
    let connection = loop {
        assert_no_request(&wrong);
        match tail.accept() {
            Ok((connection, _)) => break connection,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    Instant::now() < deadline,
                    "no request reached the selected source"
                );
                std::thread::sleep(Duration::from_millis(4));
            }
            Err(error) => panic!("loopback accept: {error}"),
        }
    };
    connection.set_nonblocking(false).unwrap();
    connection
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut connection = BufReader::new(connection);
    let mut headers = String::new();
    loop {
        let offset = headers.len();
        assert_ne!(connection.read_line(&mut headers).unwrap(), 0);
        if &headers[offset..] == "\r\n" {
            break;
        }
    }
    assert!(headers.starts_with("POST /transcribe/tail HTTP/1.1\r\n"));
    let length = headers
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().unwrap())
        })
        .unwrap();
    let mut body = vec![0; length];
    connection.read_exact(&mut body).unwrap();
    assert!(
        body.windows(b"model-tail".len())
            .any(|part| part == b"model-tail")
    );
    let result = serde_json::json!({"text": TEXT}).to_string();
    write!(
        connection.get_mut(),
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{result}",
        result.len()
    )
    .unwrap();
    wait_for_state(owner, page, State::Ready);
    assert_no_request(&wrong);
    assert_no_request(&tail);
    owner.with_controller(|c| {
        let (status, text) = c.file_jobs.result(&operation_id(page)).unwrap();
        assert_eq!(status.target, actual);
        assert_eq!(status.delivery, "none");
        assert_eq!(text, Some(TEXT));
        assert_eq!(c.state.generation(), 0);
        assert_eq!(c.state.phase, Phase::Idle);
        assert_eq!(c.input_method(), None);
        assert!(c.gui_dictation_receipt().is_none());
        assert_eq!(c.transcript, "untouched dictation result");
        assert_eq!(c.source_id, CHATGPT);
    });
    assert_eq!(page.result.string().to_string(), TEXT);
    assert!(page.view.window().is_none());
    assert_eq!(fs::read(input).unwrap(), crate::plugin_runtime::sample());
    println!(
        "PASS AppKit source identities and unique titles; missing/stale ID clears plan; 0 requests before consent, 1 to tail and 0 to other sources; delivery:none; input unchanged"
    );
    local_batch(app, owner, input.parent().unwrap());
    assert_no_request(&wrong);
    assert_no_request(&tail);
}

fn wait_for_state(owner: &Delegate, page: &Page, state: State) {
    let operation = operation_id(page);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut current = None;
        owner.with_controller(|c| {
            c.file_jobs.poll();
            current = Some(c.file_jobs.status(&operation).unwrap().state);
        });
        owner.refresh_file_page();
        if current == Some(state) {
            break;
        }
        assert!(Instant::now() < deadline, "{}", page.notice.stringValue());
        std::thread::sleep(Duration::from_millis(4));
    }
}

fn gguf_selection(app: &NSApplication) {
    static REQUESTS: AtomicUsize = AtomicUsize::new(0);
    let fixture = crate::local_runtime::gguf::fixture::Fixture::new();
    let id = fixture.entry().id;
    let owner = Delegate::new(app.mtm());
    owner.ivars().controller.replace(Some(Controller::new()));
    owner.with_controller(|c| {
        c.language = "en".into();
        c.catalog.entries.push(fixture.entry());
        c.file_jobs.use_test_transcriber(|_, _, _, _| {
            REQUESTS.fetch_add(1, Ordering::SeqCst);
            panic!("unexpected file dispatch")
        });
    });
    let owner = &*owner;
    let page = owner.file_page_with_bounds(rect(0., 0., PAGE_WIDTH, PAGE_HEIGHT));
    page.fixture.borrow_mut().replace(FixtureChoices::default());
    let urls = ["first.wav", "second.wav"].map(|name| {
        let path = fixture.root.path().join(name);
        fs::write(&path, crate::plugin_runtime::sample()).unwrap();
        NSURL::fileURLWithPath(&NSString::from_str(path.to_str().unwrap()))
    });
    let act = |control: &NSControl| {
        assert!(unsafe {
            app.sendAction_to_from(control.action().unwrap(), Some(owner), Some(control))
        })
    };
    let choose = |items: &[&NSURL]| {
        page.fixture.borrow_mut().as_mut().unwrap().open = Some(NSArray::from_slice(items));
        act(&page.choose);
    };
    let select = || {
        assert!(picker::select_id(&page.source, &id));
        act(&page.source);
        assert_eq!(page.local_plan().unwrap().target.source, id);
    };
    let blocked = || {
        let selection = page.selection.borrow();
        let file = selection.as_ref().unwrap();
        assert_eq!(file.name, "first.wav");
        assert!(!file.attempted);
        assert!(matches!(
            *page.source_choice.borrow(),
            FileSourceChoice::Reselect
        ));
        assert!(picker::selected_id(&page.source).is_none());
        assert!(page.plan.borrow().is_none() && !page.start.isEnabled());
        assert!(
            page.destination
                .stringValue()
                .to_string()
                .contains("重新选择")
        );
        assert!(page.operation.borrow().is_none());
    };
    owner.present_file_page();
    assert_eq!(picker::selected_id(&page.source).as_deref(), Some(CHATGPT));
    assert_eq!(page.plan.borrow().as_ref().unwrap().target.source, CHATGPT);
    select();
    fs::remove_file(&fixture.model.encoder).unwrap();
    choose(&[&urls[0]]);
    blocked();
    owner.refresh_file_page();
    blocked();
    act(&page.start);
    blocked();
    assert_eq!(page.source.numberOfItems(), 1);
    fixture.replace();
    fixture.refresh(true).unwrap();
    // Finish discovery before the next file-page tick. The entries themselves
    // are unchanged and the page never sees the intermediate discovering state.
    let complete_refresh = || {
        owner.with_controller(|c| {
            let reply = c.fixture_catalog_refresh();
            reply.send(c.catalog.clone()).unwrap();
            c.poll_with_start_gate(|_| false);
            assert!(!c.discovering() && !c.busy());
            assert_eq!(c.source_id, CHATGPT);
            assert_eq!(c.language, "en");
        });
        owner.refresh_file_page();
    };
    complete_refresh();
    blocked();
    assert_eq!(page.source.numberOfItems(), 2);
    let menu = page.source.menu().unwrap();
    owner.refresh_file_page();
    blocked();
    assert!(std::ptr::eq(&*menu, &*page.source.menu().unwrap()));
    assert_eq!(REQUESTS.load(Ordering::SeqCst), 0);
    select();
    assert!(page.start.isEnabled());
    complete_refresh();
    assert_eq!(page.local_plan().unwrap().target.source, id);
    assert_eq!(page.selection.borrow().as_ref().unwrap().name, "first.wav");
    assert!(page.start.isEnabled());
    choose(&[&urls[0], &urls[1]]);
    assert!(page.batch.borrow().is_some() && page.start.isEnabled());
    assert!(page.view.window().is_none() && page.operation.borrow().is_none());
    owner.with_controller(|c| {
        assert_eq!(c.source_id, CHATGPT);
        assert_eq!(c.language, "en");
        assert!(!c.busy());
    });
    assert_eq!(REQUESTS.load(Ordering::SeqCst), 0);
    println!(
        "PASS GGUF chooser: same-tick discovery, original WAV retained, explicit reselect, local batch preserved, requests=0"
    );
}

fn batch_hint_before_chooser(mtm: MainThreadMarker) {
    let owner = Delegate::new(mtm);
    let window = owner.prepare_workbench(Some(workbench::Page::Files));
    window.setContentSize(window.contentMinSize());
    let root = window.contentView().unwrap();
    root.layoutSubtreeIfNeeded();
    let page = owner.ivars().file_page.get().unwrap();
    let hint = page
        .view
        .subviews()
        .iter()
        .filter_map(|view| view.downcast::<NSTextField>().ok())
        .find(|field| {
            NSAccessibility::accessibilityIdentifier(&**field).as_deref()
                == Some(ns_string!("voiceport.file.batch-requirement"))
        })
        .expect("batch prerequisite next to the chooser");
    assert!(!window.isVisible() && window.attachedSheet().is_none());
    assert!(page.selection.borrow().is_none() && page.batch.borrow().is_none());
    assert!(!page.choose.isHiddenOrHasHiddenAncestor());
    assert!(!hint.isHiddenOrHasHiddenAncestor() && hint.isAccessibilityElement());
    assert!(
        hint.stringValue()
            .to_string()
            .contains("VoicePort 本机模型")
    );
    let text = hint.cell().unwrap().cellSize();
    let frame = hint.frame();
    assert!(text.width <= frame.size.width && text.height <= frame.size.height);
    assert!(frame.min().x > page.choose.frame().max().x);
    assert!(frame.min().y > page.file_label.frame().max().y);
    for (frame, bounds) in [
        (frame, page.view.bounds()),
        (
            root.convertRect_fromView(hint.bounds(), Some(&hint)),
            root.bounds(),
        ),
    ] {
        assert!(frame.min().x >= bounds.min().x && frame.min().y >= bounds.min().y);
        assert!(frame.max().x <= bounds.max().x && frame.max().y <= bounds.max().y);
    }
    window.close();
    println!(
        "PASS batch prerequisite is fully readable before the chooser at minimum workbench size"
    );
}

pub fn isolated_file_transcription_regression(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    destination_confirmation(mtm);
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--destination-only")
    {
        return;
    }
    batch_hint_before_chooser(mtm);
    gguf_selection(&app);
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--gguf-selection-only")
    {
        return;
    }
    let owner = Delegate::new(mtm);
    owner
        .ivars()
        .controller
        .borrow_mut()
        .replace(Controller::new());
    owner.with_controller(|c| {
        c.language = "en".into();
        c.transcript = "untouched dictation result".into();
        c.file_jobs.use_test_transcriber(transcribe);
    });
    let bounds = rect(0., 0., 540., 392.);
    let page = owner.file_page_with_bounds(bounds);
    let view = page.content_view();
    assert_eq!(view.frame(), bounds);
    // The view is retained on the main thread and has not been mounted yet.
    assert!(unsafe { view.superview() }.is_none() && view.window().is_none());
    let host = NSView::initWithFrame(NSView::alloc(mtm), bounds);
    host.addSubview(&view);
    let [
        choose,
        source,
        start_control,
        cancel,
        files,
        name,
        result,
        text,
        markdown,
        srt,
        batch_export,
    ] = page.key_views();
    assert!(choose.isDescendantOf(&view) && source.isDescendantOf(&view));
    assert!(name.isDescendantOf(&view) && name.isHidden());
    assert!(files.isDescendantOf(&view) && files.isHiddenOrHasHiddenAncestor());
    assert!(batch_export.isDescendantOf(&view) && batch_export.isHidden());
    assert!(!page.save_batch.isEnabled());
    assert!(start_control.isDescendantOf(&view) && cancel.isDescendantOf(&view));
    assert!(
        result.isDescendantOf(&view)
            && text.isDescendantOf(&view)
            && markdown.isDescendantOf(&view)
            && srt.isDescendantOf(&view)
            && !page.save_srt.isEnabled()
    );
    assert!(
        page.result
            .enclosingScrollView()
            .unwrap()
            .frame()
            .size
            .height
            > 100.
    );
    page.fixture.borrow_mut().replace(FixtureChoices::default());
    let folder = tempfile::tempdir().unwrap();
    let input = folder.path().join("synthetic input.wav");
    let audio = crate::plugin_runtime::sample();
    fs::write(&input, &audio).unwrap();
    let url = |path: &Path| NSURL::fileURLWithPath(&NSString::from_str(path.to_str().unwrap()));
    let input_url = url(&input);
    let area = DropArea::new(&owner, rect(0., 0., 572., 408.));
    let dictation = dictation_page::Page::build(mtm, &owner, &area);
    let choose = dictation.open_file.action().unwrap();
    assert_eq!(choose, sel!(chooseFileTranscription:));
    assert_eq!(page.choose.action(), Some(choose));
    page.fixture.borrow_mut().as_mut().unwrap().open =
        Some(NSArray::from_slice(&[&*input_url, &*input_url]));
    assert!(unsafe { app.sendAction_to_from(choose, Some(&owner), Some(&*page.choose)) });
    assert!(page.notice.stringValue().to_string().contains("一个"));
    assert!(!page.start.isEnabled());
    page.fixture.borrow_mut().as_mut().unwrap().open = Some(NSArray::from_slice(&[&*input_url]));
    assert!(unsafe { app.sendAction_to_from(choose, Some(&owner), Some(&*dictation.open_file)) });
    assert!(page.start.isEnabled());
    assert_eq!(page.start.title().to_string(), "同意发送并转写");
    assert!(
        page.destination
            .stringValue()
            .to_string()
            .contains("chatgpt.com")
    );
    assert!(
        page.destination
            .stringValue()
            .to_string()
            .contains("English")
    );
    assert_eq!(CALLS.load(Ordering::SeqCst), 0);
    assert!(page.operation.borrow().is_none());
    assert!(page.result.isSelectable() && !page.result.isEditable());
    assert!(!page.save_text.isEnabled());
    let trigger = |button: &NSButton| {
        assert!(unsafe {
            app.sendAction_to_from(button.action().unwrap(), Some(&owner), Some(button))
        });
    };
    let launch = || {
        trigger(&page.start);
        assert!(!page.start.isEnabled());
        assert!(!page.choose.isEnabled());
        assert!(page.cancel.isEnabled());
        assert!(!page.save_text.isEnabled() && !page.save_markdown.isEnabled());
        assert_eq!(page.activity.stringValue().to_string(), "正在转写…");
    };
    let start = || {
        launch();
        wait_for_state(&owner, page, State::Ready);
        assert!(page.save_text.isEnabled() && page.save_markdown.isEnabled());
        assert_eq!(page.result.string().to_string(), TEXT);
        owner.with_controller(|c| {
            let (status, text) = c.file_jobs.result(&operation_id(page)).unwrap();
            assert_eq!(status.delivery, "none");
            assert_eq!(text, Some(TEXT));
            assert_eq!(c.state.generation(), 0);
            assert_eq!(c.state.phase, Phase::Idle);
            assert_eq!(c.input_method(), None);
            assert!(c.gui_dictation_receipt().is_none());
            assert_eq!(c.transcript, "untouched dictation result");
            assert_eq!(c.source_id, CHATGPT);
        });
    };
    let txt = folder.path().join("result.txt");
    let md = folder.path().join("result.md");
    start();
    let first_operation = operation_id(page);
    assert_eq!(CALLS.load(Ordering::SeqCst), 1);
    assert!(!txt.exists() && !md.exists());
    assert_eq!(
        page.result_caption.string().to_string(),
        "synthetic input.wav"
    );
    assert_eq!(page.result_heading.stringValue().to_string(), "转写结果");
    assert_eq!(page.result_status.stringValue().to_string(), "仅在此页显示");
    let save = |path: &Path, button: &NSButton| {
        page.fixture.borrow_mut().as_mut().unwrap().save = Some(url(path));
        assert!(unsafe {
            app.sendAction_to_from(button.action().unwrap(), Some(&owner), Some(button))
        });
    };
    let assert_pending = || {
        owner.with_controller(|c| {
            let (status, text) = c.file_jobs.result(&first_operation).unwrap();
            assert_eq!(text, Some(TEXT));
            assert_eq!(c.file_jobs.newest_unexported(), Some(status.generation));
        });
    };
    assert_pending();
    trigger(&page.save_text); // Cancel the save chooser.
    assert!(!txt.exists());
    assert_pending();
    save(&folder.path().join("missing/result.txt"), &page.save_text);
    assert_pending();
    save(&txt, &page.save_text);
    assert_eq!(fs::read_to_string(&txt).unwrap(), TEXT);
    owner.with_controller(|c| {
        assert_eq!(c.file_jobs.newest_unexported(), None);
        assert_eq!(c.file_jobs.result(&first_operation).unwrap().1, Some(TEXT));
    });
    save(&md, &page.save_markdown);
    assert_eq!(
        fs::read_to_string(&md).unwrap(),
        "# 转写结果\n\n    合成音频结果\n    Synthetic transcript\n"
    );
    fs::write(&txt, "existing TXT").unwrap();
    save(&txt, &page.save_text);
    assert_eq!(fs::read_to_string(&txt).unwrap(), "existing TXT");
    assert_eq!(page.result.string().to_string(), TEXT);
    assert!(page.notice.stringValue().to_string().contains("无法保存"));

    let next_name = format!("{}-next.wav", "shared-prefix-".repeat(8));
    let next_input = folder.path().join(&next_name);
    fs::write(&next_input, &audio).unwrap();
    let item = drop_item(&url(&next_input));
    assert!(area.accept_drop(Some(&NSArray::from_slice(&[&*item]))));
    assert!(page.start.isEnabled());
    assert_eq!(page.file_label.stringValue().to_string(), next_name);
    assert_eq!(page.activity.stringValue().to_string(), "待转写");
    assert_eq!(page.result_heading.stringValue().to_string(), "上次结果");
    assert_eq!(page.result_status.stringValue().to_string(), "仅在此页显示");
    assert_eq!(page.result.string().to_string(), TEXT);
    assert_eq!(
        page.export_operation().as_deref(),
        Some(first_operation.as_str())
    );
    let previous = folder.path().join("previous.txt");
    save(&previous, &page.save_text);
    assert_eq!(fs::read_to_string(previous).unwrap(), TEXT);
    assert_eq!(
        page.result_caption.string().to_string(),
        "synthetic input.wav"
    );
    assert!(
        !page
            .view
            .accept_drop(Some(&NSArray::from_slice(&[&*item, &*item])))
    );
    assert!(page.notice.stringValue().to_string().contains("一个"));
    assert!(!page.start.isEnabled());
    assert_eq!(page.result.string().to_string(), TEXT);
    assert!(area.accept_drop(Some(&NSArray::from_slice(&[&*item]))));
    assert_eq!(CALLS.load(Ordering::SeqCst), 1);
    start();
    assert_ne!(first_operation, operation_id(page));
    assert_eq!(CALLS.load(Ordering::SeqCst), 2);
    assert_eq!(page.result_heading.stringValue().to_string(), "转写结果");
    assert_eq!(page.result_caption.string().to_string(), next_name);

    assert!(page.result_status.frame().max().x < page.result_caption.frame().min().x);
    assert!(page.result_caption.frame().max().x <= view.bounds().max().x);
    assert!(
        page.result_status.cell().unwrap().cellSize().width
            <= page.result_status.frame().size.width
    );
    assert_eq!(
        page.result_caption.toolTip().as_deref(),
        Some(&*page.result_caption.string())
    );

    let choose_url = |input: &NSURL| {
        page.fixture.borrow_mut().as_mut().unwrap().open = Some(NSArray::from_slice(&[input]));
        trigger(&page.choose);
    };
    choose_url(&input_url);
    owner.with_controller(|c| c.file_jobs.use_test_transcriber(known_failure));
    launch();
    let failed = operation_id(page);
    wait_for_state(&owner, page, State::Failed);
    assert_eq!(page.activity.stringValue().to_string(), "转写失败");
    assert_eq!(page.notice.stringValue().to_string(), "合成来源失败。");
    assert_eq!(page.start.title().to_string(), "同意发送并重试");
    assert!(page.start.isEnabled());
    assert!(!page.save_text.isEnabled() && page.result.string().is_empty());
    assert!(page.result_caption.isHidden() && !page.result_caption.isAccessibilityElement());
    assert!(page.result_caption.toolTip().is_none());
    assert_eq!(page.result_status.stringValue().to_string(), RESULT_HINT);
    assert_eq!(CALLS.load(Ordering::SeqCst), 3);

    owner.with_controller(|c| c.file_jobs.use_test_transcriber(transcribe));
    start();
    assert_ne!(failed, operation_id(page));
    assert_eq!(CALLS.load(Ordering::SeqCst), 4);
    assert_eq!(
        page.result_caption.string().to_string(),
        "synthetic input.wav"
    );
    assert!(page.notice.stringValue().is_empty());

    choose_url(&input_url);
    owner.with_controller(|c| c.file_jobs.use_test_transcriber(delayed_result));
    launch();
    let deadline = Instant::now() + Duration::from_secs(5);
    while CALLS.load(Ordering::SeqCst) < 5 {
        assert!(
            Instant::now() < deadline,
            "transcriber did not enter before cancel"
        );
        std::thread::sleep(Duration::from_millis(4));
    }
    trigger(&page.cancel);
    assert_eq!(page.activity.stringValue().to_string(), "正在取消…");
    assert!(!page.choose.isEnabled() && !page.start.isEnabled() && !page.cancel.isEnabled());
    RELEASE_CANCELLED.store(true, Ordering::SeqCst);
    wait_for_state(&owner, page, State::Cancelled);
    assert_eq!(CALLS.load(Ordering::SeqCst), 5);
    assert_eq!(page.start.title().to_string(), "同意发送并重试");
    assert!(page.start.isEnabled());
    assert!(page.notice.stringValue().to_string().contains("无法撤回"));
    assert!(!page.save_text.isEnabled() && page.result.string().is_empty());
    assert!(page.result_caption.isHidden() && !page.result_caption.isAccessibilityElement());
    assert!(page.result_caption.toolTip().is_none());
    assert_eq!(page.result_status.stringValue().to_string(), RESULT_HINT);

    owner.with_controller(|c| c.file_jobs.use_test_transcriber(transcribe));
    let corrupt_input = folder.path().join("corrupt.wav");
    fs::write(&corrupt_input, b"not WAV audio").unwrap();
    choose_url(&url(&corrupt_input));
    launch();
    wait_for_state(&owner, page, State::Failed);
    assert!(!page.start.isEnabled());
    assert!(page.notice.stringValue().to_string().contains("完整解码"));
    assert_eq!(CALLS.load(Ordering::SeqCst), 5);

    choose_url(&url(&next_input));
    fs::write(&next_input, b"changed after selection").unwrap();
    launch();
    wait_for_state(&owner, page, State::Failed);
    assert!(!page.start.isEnabled());
    assert!(
        page.notice
            .stringValue()
            .to_string()
            .contains("文件在转写前发生变化")
    );
    assert_eq!(CALLS.load(Ordering::SeqCst), 5);
    assert!(page.view.window().is_none());
    println!(
        "PASS file workbench draft/result separation, explicit retry with original descriptor, cancellation discards late text, corrupt/changed audio requires reselection"
    );
    assert_eq!(fs::read(&input).unwrap(), audio);
    println!(
        "PASS AppKit chooser/drop -> decoded file -> authorized fixture -> selectable result -> explicit TXT/Markdown; no-clobber; input unchanged; delivery:none; dictation generation unchanged"
    );
    source_selection(&app, &input);
    external_source(&app, &input);
}

fn external_source(app: &NSApplication, input: &Path) {
    let marker = input.with_file_name("external-started");
    let store: Store = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "plugins": [{
            "schema_version": 1, "protocol_version": 1, "id": "fixture.program", "version": "1",
            "name": "Synthetic program", "origin": "Local AppKit fixture", "adapter": "jsonl",
            "capabilities": {"batch": true, "streaming": false, "system_preview": false}, "fields": [],
            "program": {"executable": "/bin/sh", "args": ["-c",
                r#"/bin/cat >/dev/null && /usr/bin/touch "$1" && printf '%s\n' '{"protocol_version":1,"event":"final","text":"program fixture"}'"#,
                "fixture", marker]},
        }],
        "sources": [{"id": "program", "name": "Synthetic program", "plugin_id": "fixture.program",
            "plugin_version": "1", "enabled": true, "config": {}, "credential_refs": {}}],
    })).unwrap();
    let owner = Delegate::new(app.mtm());
    owner.ivars().controller.replace(Some(Controller::new()));
    owner.with_controller(|c| {
        c.catalog.add_configured(&store);
        c.source_id = "program".into();
    });
    let page = owner.file_page_with_bounds(rect(0., 0., PAGE_WIDTH, PAGE_HEIGHT));
    page.fixture.replace(Some(FixtureChoices::default()));
    let item = drop_item(&NSURL::fileURLWithPath(&NSString::from_str(
        input.to_str().unwrap(),
    )));
    assert!(
        !page
            .view
            .accept_drop(Some(&NSArray::from_slice(&[&*item, &*item])))
    );
    assert!(!marker.exists() && !page.start.isEnabled());
    assert!(page.view.accept_drop(Some(&NSArray::from_slice(&[&*item]))));
    assert!(page.batch.borrow().is_none() && page.start.isEnabled());
    assert_eq!(page.start.title().to_string(), "同意发送并转写");
    assert!(!marker.exists());
    owner.start_file_transcription();
    wait_for_state(&owner, page, State::Ready);
    assert!(marker.is_file());
    assert_eq!(page.result.string().to_string(), "program fixture");
    println!("PASS external program starts only after single-file confirmation");
}

fn batch_queue_layout(
    app: &NSApplication,
    page: &Page,
    output: Option<&Path>,
    rows: [(isize, &str); 2],
) {
    use objc2_foundation::NSDictionary;
    let policy = NSApplicationActivationPolicy::Prohibited;
    app.setActivationPolicy(policy);
    let assert_offscreen = || {
        assert_eq!(app.activationPolicy(), policy);
        assert!(!app.isActive() && app.keyWindow().is_none() && app.mainWindow().is_none());
    };
    assert_offscreen();
    let view = page.content_view();
    let original = view.frame();
    assert!(unsafe { view.superview() }.is_none());
    let (window, workbench) = workbench::Workbench::build(app.mtm(), workbench::Language::Chinese);
    workbench.mount(workbench::Page::Files, &view, &page.key_views());
    workbench.select(workbench::Page::Files);
    window.setContentSize(window.contentMinSize());
    let root = window.contentView().unwrap();
    let queue: &NSView = &page.queue;
    let queue_responder: &NSResponder = queue;
    let result: &NSResponder = &page.result;
    assert_eq!(page.queue.selectedRow(), rows[1].0);
    assert!(window.makeFirstResponder(Some(queue_responder)));
    for ((key, code), (row, text)) in [(ns_string!("\u{f700}"), 126), (ns_string!("\u{f701}"), 125)]
        .into_iter()
        .zip(rows)
    {
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown, NSPoint::ZERO, NSEventModifierFlags::Function | NSEventModifierFlags::NumericPad,
            0., window.windowNumber(), None, key, key, false, code,
        ).unwrap();
        page.queue.keyDown(&event);
        assert_eq!(page.queue.selectedRow(), row);
        assert!(page.result.string().to_string().contains(text));
        let field = &*page.result_caption;
        let cell = page
            .queue
            .viewAtColumn_row_makeIfNecessary(0, row, true)
            .unwrap();
        let cell = cell.downcast::<NSTableCellView>().unwrap();
        let expected = unsafe { cell.textField() }.unwrap().stringValue();
        assert_eq!(field.string(), expected);
        assert_eq!(field.toolTip().as_deref(), Some(&*expected));
        let container = unsafe { field.textContainer() }.unwrap();
        assert_eq!(
            container.lineBreakMode(),
            NSLineBreakMode::ByTruncatingMiddle
        );
        assert_eq!(container.maximumNumberOfLines(), 1);
        assert!(field.isSelectable() && !field.isEditable());
        assert_eq!(
            field.accessibilityRole().as_deref(),
            Some(unsafe { NSAccessibilityStaticTextRole })
        );
        assert_eq!(
            field.accessibilityLabel().as_deref(),
            Some(ns_string!("结果文件名"))
        );
        let value = NSAccessibility::accessibilityValue(field).unwrap();
        assert_eq!(value.downcast::<NSString>().unwrap(), expected);
        let view: &objc2::runtime::AnyObject = field;
        assert!(
            unsafe { NSAccessibilityUnignoredChildrenForOnlyChild(view) }
                .iter()
                .any(|child| std::ptr::eq(&*child, view))
        );
        if expected.to_string().starts_with("shared-prefix-") {
            let layout = unsafe { field.layoutManager() }.unwrap();
            layout.ensureLayoutForTextContainer(&container);
            let point = |index| layout.locationForGlyphAtIndex(index);
            let last = layout.numberOfGlyphs() - 1;
            assert_eq!(point(20).x, point(55).x, "middle glyphs are elided");
            assert!(point(0).x < point(20).x && point(55).x < point(last - 4).x);
            assert!(point(last).x < field.bounds().size.width);
            assert_eq!(point(0).y, point(last).y);
        }
        assert_eq!(window.firstResponder().as_deref(), Some(queue_responder));
    }
    window.selectNextKeyView(None);
    assert_eq!(
        window.firstResponder().as_deref(),
        Some(&*page.result_caption as &NSResponder)
    );
    let value = NSAccessibility::accessibilityValue(&*page.result_caption).unwrap();
    assert_eq!(
        value.downcast::<NSString>().unwrap(),
        page.result_caption.string()
    );
    window.selectNextKeyView(None);
    assert_eq!(window.firstResponder().as_deref(), Some(result));
    for pair in page.key_views().windows(2) {
        assert_eq!(unsafe { pair[0].nextKeyView() }.as_deref(), Some(pair[1]));
    }
    let full_keyboard = app.isFullKeyboardAccessEnabled();
    if full_keyboard {
        window.selectNextKeyView(None);
        let next = if page.save_text.isEnabled() {
            &page.save_text
        } else {
            &page.save_batch
        };
        assert_eq!(
            window.firstResponder().as_deref(),
            Some(&**next as &NSResponder)
        );
    }
    println!("PASS queue arrows and Tab to result; full keyboard access={full_keyboard}");
    let background = NSBox::initWithFrame(NSBox::alloc(app.mtm()), root.bounds());
    background.setBoxType(NSBoxType::Custom);
    background.setTitlePosition(NSTitlePosition::NoTitle);
    background.setBorderWidth(0.);
    background.setFillColor(&NSColor::windowBackgroundColor().colorWithAlphaComponent(1.));
    root.addSubview_positioned_relativeTo(&background, NSWindowOrderingMode::Below, None);
    for (name, appearance) in [
        ("light", unsafe { NSAppearanceNameAqua }),
        ("dark", unsafe { NSAppearanceNameDarkAqua }),
    ] {
        let expected_appearance = NSAppearance::appearanceNamed(appearance).unwrap();
        window.setAppearance(Some(&expected_appearance));
        root.layoutSubtreeIfNeeded();
        let button = &*page.save_batch;
        assert_eq!(&*button.effectiveAppearance().name(), appearance);
        assert!(!button.isHiddenOrHasHiddenAncestor() && button.isAccessibilityEnabled());
        assert_eq!(
            button.accessibilityRole().as_deref(),
            Some(unsafe { NSAccessibilityButtonRole })
        );
        assert_eq!(
            NSAccessibility::accessibilityLabel(button).as_deref(),
            Some(ns_string!("导出成功项"))
        );
        assert_eq!(
            NSAccessibility::accessibilityIdentifier(button).as_deref(),
            Some(ns_string!("voiceport.file.export-successes"))
        );
        let frame = root.convertRect_fromView(button.bounds(), Some(button));
        let bounds = root.bounds();
        assert!(frame.origin.x >= 0. && frame.origin.y >= 0.);
        assert!(frame.max().x <= bounds.max().x && frame.max().y <= bounds.max().y);
        assert!(page.save_text.frame().max().x < page.save_markdown.frame().origin.x);
        assert!(page.save_markdown.frame().max().x < page.save_srt.frame().origin.x);
        assert!(page.save_srt.frame().max().x < button.frame().origin.x);
        assert!(page.queue_scroll.frame().max().x < page.result_scroll.frame().origin.x);
        let field = page.result_caption.frame();
        assert!(page.result_status.isHidden());
        assert!(page.result_heading.frame().max().x < field.min().x);
        assert!(page.result_scroll.frame().max().y < field.min().y);
        assert!(field.max().x <= page.view.bounds().max().x);
        assert!(field.max().y <= page.view.bounds().max().y);
        assert!(field.size.width >= 188.);
        let in_window =
            root.convertRect_fromView(page.result_caption.bounds(), Some(&page.result_caption));
        assert!(in_window.min().x >= 0. && in_window.min().y >= 0.);
        assert!(in_window.max().x <= bounds.max().x && in_window.max().y <= bounds.max().y);
        assert!(page.queue_scroll.frame().size.height > 120.);
        let status_column = page.queue.rectOfColumn(1);
        let clip_width = page.queue_scroll.contentSize().width;
        assert!(
            status_column.max().x <= clip_width,
            "status column {status_column:?}, clip width {clip_width}"
        );
        assert_eq!(
            page.queue_scroll.frame().size.height,
            page.result_scroll.frame().size.height
        );
        assert_eq!(
            queue.accessibilityLabel().as_deref(),
            Some(ns_string!("转写队列"))
        );
        assert!(page.start.isEnabled() && !page.queue.isHiddenOrHasHiddenAncestor());
        assert_eq!(page.start.title().to_string(), "只重试失败");
        assert!(button.window().is_some_and(|owner| owner == window) && !window.isVisible());
        let batch_button: &NSView = button;
        let subtitle_button: &NSView = &page.save_srt;
        assert_eq!(
            unsafe { page.save_markdown.nextKeyView() }.as_deref(),
            Some(subtitle_button)
        );
        assert_eq!(
            unsafe { page.save_srt.nextKeyView() }.as_deref(),
            Some(batch_button)
        );
        if let Some(output) = output {
            let bitmap = root.bitmapImageRepForCachingDisplayInRect(bounds).unwrap();
            expected_appearance.performAsCurrentDrawingAppearance(&RcBlock::new(|| {
                background
                    .setFillColor(&NSColor::windowBackgroundColor().colorWithAlphaComponent(1.));
                root.setNeedsDisplay(true);
                root.display();
                root.cacheDisplayInRect_toBitmapImageRep(bounds, &bitmap);
            }));
            let png = unsafe {
                bitmap.representationUsingType_properties(
                    NSBitmapImageFileType::PNG,
                    &NSDictionary::new(),
                )
            }
            .unwrap();
            fs::File::create_new(output.join(format!("files-queue-{name}.png")))
                .unwrap()
                .write_all(&png.to_vec())
                .unwrap();
        }
        assert_offscreen();
        println!(
            "PASS {name} minimum workbench {}x{}: export AXButton labeled 导出成功项, enabled, visible, no overlap",
            bounds.size.width, bounds.size.height
        );
    }
    view.removeFromSuperview();
    view.setFrame(original);
    window.close();
}

fn local_batch(app: &NSApplication, owner: &Delegate, folder: &Path) {
    use crate::{
        lifecycle::Phase,
        local_models::{Entry, Model, ModelKind, SessionSource, WHISPER},
    };
    static CALLS: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());
    static BLOCK: AtomicBool = AtomicBool::new(false);
    let page = owner.file_page();
    owner.with_controller(|c| {
        c.catalog.entries.push(Entry {
            id: WHISPER.into(),
            title: "Synthetic local model".into(),
            detail: String::new(),
            source: Ok(SessionSource::Local(Model {
                kind: ModelKind::Whisper,
                managed: false,
                directory: folder.to_owned(),
                runtime: PathBuf::new(),
                encoder: PathBuf::new(),
                decoder: PathBuf::new(),
                joiner: None,
                tokens: PathBuf::new(),
            })),
        });
        c.file_jobs.use_test_transcriber(|plan, path, cancel, _| {
            assert_eq!(plan.target.source, WHISPER);
            assert_eq!(plan.target.language, "en");
            assert_eq!(plan.target.destination, service::Destination::OnDevice);
            let sample = *fs::read(path).unwrap().last().unwrap();
            CALLS.lock().unwrap().push(sample);
            let deadline = Instant::now() + Duration::from_secs(5);
            while BLOCK.load(Ordering::SeqCst) && !cancel.is_cancelled() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(4));
            }
            use crate::local_runtime::FileError;
            match sample {
                0 => Err(service::local_batch_error(FileError::NoSpeech)),
                4 => Err(service::local_batch_error(FileError::NoText)),
                1 => Ok(FileTranscript {
                    text: "row 1".into(),
                    subtitles: Some(vec![SubtitleCue {
                        start_ms: 20,
                        end_ms: 50,
                        text: "row 1 中英".into(),
                    }]),
                }),
                _ => Ok(FileTranscript {
                    text: format!("row {sample}"),
                    subtitles: Some(vec![]),
                }),
            }
        });
        page.prepare_sources(c);
    });
    let act = |control: &NSControl| {
        assert!(unsafe {
            app.sendAction_to_from(control.action().unwrap(), Some(owner), Some(control))
        })
    };
    page.source.selectItemAtIndex(
        page.source
            .indexOfItemWithTitle(ns_string!("Synthetic local model")),
    );
    act(&page.source);
    fs::create_dir(folder.join("second-source")).unwrap();
    let paths = [
        "batch-same.wav",
        "batch-bad.wav",
        "second-source/batch-same.wav",
    ]
    .map(|name| folder.join(name));
    let url = |path: &Path| NSURL::fileURLWithPath(&NSString::from_str(path.to_str().unwrap()));
    let urls = paths.each_ref().map(|path| url(path));
    let choose = |urls: &[&NSURL]| {
        page.fixture.borrow_mut().as_mut().unwrap().open = Some(NSArray::from_slice(urls));
        act(&page.choose);
    };
    choose(&[&*urls[0]; MAXIMUM_LOCAL_FILES + 1]);
    assert!(page.batch.borrow().is_none());
    assert!(page.notice.stringValue().to_string().contains("16"));
    let write = |index: usize, value: u8| {
        let mut audio = crate::plugin_runtime::sample();
        *audio.last_mut().unwrap() = value;
        fs::write(&paths[index], audio).unwrap();
    };
    write(0, 1);
    choose(&[&urls[0]]);
    act(&page.start);
    wait_for_state(owner, page, State::Ready);
    assert_eq!(page.result.string().to_string(), "row 1");
    assert!(page.save_srt.isEnabled());
    let single_subtitles = folder.join("row-1.srt");
    page.fixture.borrow_mut().as_mut().unwrap().save = Some(url(&single_subtitles));
    act(&page.save_srt);
    let expected_srt = "1\n00:00:00,020 --> 00:00:00,050\nrow 1 中英\n\n";
    assert_eq!(fs::read_to_string(&single_subtitles).unwrap(), expected_srt);
    let mut earlier_unexported = None;
    owner.with_controller(|c| earlier_unexported = c.file_jobs.newest_unexported());
    CALLS.lock().unwrap().clear();
    choose(&[&urls[0], &urls[1], &urls[2]]);
    assert!(
        page.batch.borrow().is_some(),
        "local multiselect after single-file success"
    );
    assert!(page.start.isEnabled() && !page.source.isEnabled());
    assert_eq!(
        page.file_label.stringValue().to_string(),
        "已完成 0 · 失败 0 · 剩余 3"
    );
    assert!(!page.save_batch.isHidden() && !page.save_batch.isEnabled());
    assert!(!page.save_srt.isEnabled());
    assert!(CALLS.lock().unwrap().is_empty());
    fs::write(&paths[1], b"corrupt").unwrap();
    write(2, 3);
    let settle = || {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !page.choose.isEnabled() {
            owner.with_controller(|c| c.file_jobs.poll());
            owner.refresh_file_page();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(4));
        }
    };
    let select = |index| {
        page.queue
            .selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(index), false);
        assert_eq!(page.queue.selectedRow(), index as isize);
    };
    let cell = |row, column| {
        let view = page
            .queue
            .viewAtColumn_row_makeIfNecessary(column, row, true)
            .unwrap();
        let view = view.downcast::<NSTableCellView>().unwrap();
        unsafe { view.textField() }
            .unwrap()
            .stringValue()
            .to_string()
    };
    let title = |row| cell(row, 1);
    let storage = crate::storage::Storage::at(folder.join(crate::storage::NAMESPACE));
    let backend = crate::audio::devices::fixture::Backend::new(storage);
    let start_trial = |c: &mut Controller| {
        c.start_first_run_trial(c.catalog.snapshot(WHISPER).unwrap());
    };
    owner.with_controller(|c| {
        let _asr = c.install_audio_fixture(backend.clone());
        start_trial(c);
        assert_eq!(c.state.phase, Phase::Permissions);
    });
    act(&page.start);
    assert!(page.export_operation().is_none() && CALLS.lock().unwrap().is_empty());
    owner.with_controller(Controller::close_first_run_trial);
    owner.refresh_file_page();
    assert!(page.start.isEnabled());
    act(&page.start);
    let first = page.export_operation().unwrap();
    assert!(!page.save_batch.isEnabled());
    assert_eq!(title(0), "转写中");
    select(2);
    assert_eq!(page.result.string().to_string(), "待转写");
    owner.with_controller(|c| {
        c.language = "zh".into();
        c.source_id = "first".into();
        let deadline = Instant::now() + Duration::from_secs(5);
        // Isolate the real tick gap after file polling and before the page starts the next row.
        while c.file_jobs.status(&first).unwrap().state != State::Ready {
            c.file_jobs.poll();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(4));
        }
        assert!(!c.file_jobs.has_active() && c.busy());
        let before = backend.counts();
        let generation = c.state.generation();
        c.start_from_shortcut(None);
        start_trial(c);
        assert_eq!(backend.counts(), before);
        assert_eq!(c.state.generation(), generation);
        assert!(c.first_run_trial().is_none());
        let plan = Plan::resolve(&c.catalog, WHISPER, "en").unwrap();
        let input = Input::open(&paths[0]).unwrap();
        assert_eq!(
            c.start_prepared_file(input, plan, true).unwrap_err().code,
            "busy"
        );
        assert_eq!(*CALLS.lock().unwrap(), [1]);
    });
    settle();
    assert_eq!(page.queue.selectedRow(), 2);
    assert_eq!(page.result.string().to_string(), "row 3");
    assert_eq!(
        page.file_label.stringValue().to_string(),
        "已完成 2 · 失败 1 · 剩余 0"
    );
    assert_eq!([title(0), title(1), title(2)], ["已完成", "失败", "已完成"]);
    assert_eq!(cell(1, 0), "batch-bad.wav");
    select(1);
    assert!(page.result.string().to_string().contains("完整解码"));
    assert!(
        !page.save_text.isEnabled() && !page.save_srt.isEnabled() && page.save_batch.isEnabled()
    );
    assert_eq!(*CALLS.lock().unwrap(), [1, 3]);
    let screenshots = std::env::var_os("VOICEPORT_FILE_FIXTURE_SCREENSHOTS");
    batch_queue_layout(
        app,
        page,
        screenshots.as_deref().map(Path::new),
        [(0, "row 1"), (1, "完整解码")],
    );
    let exports = folder.join("batch-exports");
    fs::create_dir(&exports).unwrap();
    let previous = exports.join("batch-same.txt");
    fs::write(&previous, b"existing result").unwrap();
    select(2);
    let newest = page.export_operation().unwrap();
    let assert_pending = || {
        owner.with_controller(|c| {
            let (status, text) = c.file_jobs.result(&newest).unwrap();
            assert_eq!(text, Some("row 3"));
            assert_eq!(c.file_jobs.newest_unexported(), Some(status.generation));
        })
    };
    assert_pending();
    select(1);
    act(&page.save_batch); // Cancelled picker.
    assert_eq!(fs::read_dir(&exports).unwrap().count(), 1);
    assert_pending();
    assert!(page.result.string().to_string().contains("完整解码"));
    let export = |folder: &Path, format| {
        page.fixture.borrow_mut().as_mut().unwrap().batch_save = Some((url(folder), format));
        act(&page.save_batch);
    };
    let original_audio = paths.each_ref().map(|path| fs::read(path).unwrap());
    let subtitle_exports = folder.join("batch-srt");
    fs::create_dir(&subtitle_exports).unwrap();
    assert!(
        page.batch_export_formats(owner)
            .iter()
            .any(|(format, _)| *format == ExportFormat::Srt)
    );
    export(&subtitle_exports, ExportFormat::Srt);
    assert_eq!(
        page.notice.stringValue().to_string(),
        "已导出 1 项，1 项缺少有效时码。"
    );
    assert_eq!(fs::read_dir(&subtitle_exports).unwrap().count(), 1);
    assert_eq!(
        fs::read_to_string(subtitle_exports.join("batch-same.srt")).unwrap(),
        expected_srt
    );
    assert_pending();
    select(2);
    let last_unsaved = folder.join("last-unsaved.txt");
    page.fixture.borrow_mut().as_mut().unwrap().save = Some(url(&last_unsaved));
    act(&page.save_text);
    assert_eq!(fs::read_to_string(last_unsaved).unwrap(), "row 3");
    owner.with_controller(|c| assert_eq!(c.file_jobs.newest_unexported(), earlier_unexported));
    select(0);
    assert!(page.save_srt.isEnabled());
    let selected_subtitles = folder.join("selected-batch.srt");
    page.fixture.borrow_mut().as_mut().unwrap().save = Some(url(&selected_subtitles));
    act(&page.save_srt);
    assert_eq!(
        fs::read_to_string(selected_subtitles).unwrap(),
        expected_srt
    );
    select(2);
    assert!(page.save_text.isEnabled() && !page.save_srt.isEnabled());
    println!(
        "PASS SRT follows the selected batch row; timed row and mixed batch export correct bytes"
    );
    export(&exports, ExportFormat::Text);
    assert_eq!(page.notice.stringValue().to_string(), "已导出 2 项。");
    assert_eq!(fs::read_dir(&exports).unwrap().count(), 3);
    assert_eq!(fs::read(&previous).unwrap(), b"existing result");
    let alias = exports.join("batch-same.md");
    std::os::unix::fs::symlink(&paths[0], &alias).unwrap();
    export(&exports, ExportFormat::Markdown);
    assert_eq!(page.notice.stringValue().to_string(), "已导出 2 项。");
    assert_eq!(fs::read_dir(&exports).unwrap().count(), 6);
    assert_eq!(fs::read_link(&alias).unwrap(), paths[0]);
    for (index, value, suffix) in [(0, 1, 2), (2, 3, 3)] {
        select(index);
        let output = folder.join(format!("row-{value}.txt"));
        page.fixture.borrow_mut().as_mut().unwrap().save = Some(url(&output));
        act(&page.save_text);
        let single = fs::read(output).unwrap();
        assert_eq!(single, format!("row {value}").as_bytes());
        assert_eq!(
            fs::read(exports.join(format!("batch-same-{suffix}.txt"))).unwrap(),
            single
        );
        let output = folder.join(format!("row-{value}.md"));
        page.fixture.borrow_mut().as_mut().unwrap().save = Some(url(&output));
        act(&page.save_markdown);
        assert_eq!(
            fs::read(exports.join(format!("batch-same-{suffix}.md"))).unwrap(),
            fs::read(output).unwrap(),
        );
    }
    assert_eq!(
        paths.each_ref().map(|path| fs::read(path).unwrap()),
        original_audio
    );
    page.source
        .selectItemAtIndex(page.source.indexOfItemWithTitle(ns_string!("Tail")));
    act(&page.source);
    let item = drop_item(&urls[0]);
    assert!(
        !page
            .view
            .accept_drop(Some(&NSArray::from_slice(&[&*item, &*item])))
    );
    assert_eq!(page.queue.numberOfRows(), 3);
    assert!(!page.start.isEnabled() && page.save_batch.isEnabled());
    page.source.selectItemAtIndex(
        page.source
            .indexOfItemWithTitle(ns_string!("Synthetic local model")),
    );
    act(&page.source);
    select(1);
    write(1, 2);
    act(&page.start);
    assert_eq!(
        page.file_label.stringValue().to_string(),
        "已完成 2 · 失败 0 · 剩余 1"
    );
    settle();
    assert_eq!(page.queue.selectedRow(), 1);
    assert_eq!(page.result.string().to_string(), "row 2");
    assert_eq!(*CALLS.lock().unwrap(), [1, 3, 2]);
    let blocked = folder.join("blocked-exports");
    fs::create_dir(&blocked).unwrap();
    for number in 1..=file_export::MAX_NAMES {
        let name = if number == 1 {
            "batch-same.txt".into()
        } else {
            format!("batch-same-{number}.txt")
        };
        fs::write(blocked.join(name), b"previous export").unwrap();
    }
    export(&blocked, ExportFormat::Text);
    assert!(
        page.notice
            .stringValue()
            .to_string()
            .contains("已导出 1 项，2 项保存失败")
    );
    assert_eq!(
        fs::read_dir(&blocked).unwrap().count(),
        file_export::MAX_NAMES + 1
    );
    assert_eq!(fs::read(blocked.join("batch-bad.txt")).unwrap(), b"row 2");
    assert_eq!(
        fs::read(blocked.join("batch-same.txt")).unwrap(),
        b"previous export"
    );
    select(2);
    assert_eq!(page.result.string().to_string(), "row 3");
    assert!(page.save_text.isEnabled() && page.save_batch.isEnabled());
    println!(
        "PASS batch export: explicit action, cancelled picker, input-order TXT and Markdown bytes, regular and symlink collisions, partial failure and original results"
    );
    let mut generation_after_trial = 0;
    owner.with_controller(|c| {
        assert!(!c.busy());
        start_trial(c);
        assert_eq!(c.state.phase, Phase::Permissions);
        c.close_first_run_trial();
        assert!(!c.busy());
        generation_after_trial = c.state.generation();
    });
    assert_eq!(backend.counts(), (0, 0, 0, 0));
    println!("PASS file batch and first-run trial block each other and release admission");

    write(1, 0);
    write(2, 4);
    choose(&[&urls[1], &urls[2]]);
    act(&page.start);
    settle();
    for (index, code, message) in [
        (0, "no_speech", "未检测到可转写的声音。"),
        (1, "empty_transcript", "未识别到文字。"),
    ] {
        select(index);
        assert_eq!(page.result.string().to_string(), message);
        assert!(!page.save_text.isEnabled());
        owner.with_controller(|c| {
            let id = page.export_operation().unwrap();
            let status = c.file_jobs.status(&id).unwrap();
            assert_eq!(status.state, State::Failed);
            assert_eq!(status.error.as_ref().unwrap().code, code);
        });
    }
    assert!(!page.save_batch.isEnabled());
    let before = fs::read_dir(&exports).unwrap().count();
    export(&exports, ExportFormat::Text);
    assert_eq!(before, fs::read_dir(&exports).unwrap().count());
    page.fixture
        .borrow_mut()
        .as_mut()
        .unwrap()
        .batch_save
        .take();
    assert_eq!(*CALLS.lock().unwrap(), [1, 3, 2, 0, 4]);
    CALLS.lock().unwrap().clear();

    choose(&[&urls[0], &urls[1], &urls[2]]);
    BLOCK.store(true, Ordering::SeqCst);
    act(&page.start);
    let deadline = Instant::now() + Duration::from_secs(5);
    while CALLS.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(4));
    }
    act(&page.cancel);
    assert_eq!(title(0), "取消中");
    assert_eq!(
        page.file_label.stringValue().to_string(),
        "已完成 0 · 失败 0 · 剩余 1 · 已取消 2"
    );
    settle();
    BLOCK.store(false, Ordering::SeqCst);
    assert!((0..3).all(|index| title(index) == "已取消"));
    assert_eq!(
        page.file_label.stringValue().to_string(),
        "已完成 0 · 失败 0 · 剩余 0 · 已取消 3"
    );
    assert!(!page.start.isEnabled() && !page.save_text.isEnabled());
    assert_eq!(*CALLS.lock().unwrap(), [1]);
    for index in [1, 2] {
        select(index);
        assert!(
            page.export_operation().is_none(),
            "cancelled queued row was never started"
        );
    }
    owner.with_controller(|c| {
        assert!(!c.busy());
        assert_eq!(c.state.generation(), generation_after_trial);
        assert!(c.gui_dictation_receipt().is_none());
        assert_eq!(c.input_method(), None);
    });
    println!(
        "PASS local file batch: single-to-multi selection, input cap, ordered mixed results, frozen local plan, Busy between files, silence and empty-text diagnostics, independent export, failed-only retry, cancellation, zero loopback/delivery"
    );

    CALLS.lock().unwrap().clear();
    let long_name = |marker| format!("{}-{marker}.wav", "shared-prefix-".repeat(8));
    let mut full_queue: Vec<_> = (5..18)
        .map(|marker| {
            let name = if marker <= 6 {
                long_name(marker)
            } else {
                format!("recording-{marker}.wav")
            };
            let path = folder.join(name);
            let mut audio = crate::plugin_runtime::sample();
            *audio.last_mut().unwrap() = marker;
            fs::write(&path, audio).unwrap();
            url(&path)
        })
        .collect();
    let unsupported = folder.join("unsupported.txt");
    fs::write(&unsupported, crate::plugin_runtime::sample()).unwrap();
    let oversized = folder.join("oversized.wav");
    fs::File::create(&oversized)
        .unwrap()
        .set_len(voiceport_core::audio::MAXIMUM_AUDIO_BYTES + 1)
        .unwrap();
    let long = folder.join("181-seconds.wav");
    let mut header = crate::plugin_runtime::sample();
    let bytes = 181u32 * 32_000;
    header[4..8].copy_from_slice(&(bytes + 36).to_le_bytes());
    header[40..44].copy_from_slice(&bytes.to_le_bytes());
    let mut wave = fs::File::create(&long).unwrap();
    wave.write_all(&header[..44]).unwrap();
    wave.set_len(44 + u64::from(bytes)).unwrap();
    full_queue.extend([url(&unsupported), url(&oversized), url(&long)]);
    choose(&full_queue.iter().map(|url| &**url).collect::<Vec<_>>());
    assert_eq!(page.queue.numberOfRows(), MAXIMUM_LOCAL_FILES as isize);
    let items: Vec<_> = full_queue.iter().rev().map(|url| drop_item(url)).collect();
    let mut refs: Vec<_> = items.iter().map(|item| &**item).collect();
    let drop =
        |items: &[&NSPasteboardItem]| page.view.accept_drop(Some(&NSArray::from_slice(items)));
    let result_area = DropArea::new(owner, NSRect::ZERO);
    assert!(!result_area.accept_drop(Some(&NSArray::from_slice(&refs[..2]))));
    assert!(drop(&refs));
    assert!(CALLS.lock().unwrap().is_empty());
    assert_eq!(
        page.file_label.stringValue().to_string(),
        "已完成 0 · 失败 0 · 剩余 16"
    );
    select(15);
    page.queue.scrollRowToVisible(15);
    let viewport = page.queue_scroll.documentVisibleRect();
    assert!(viewport.origin.y > 0.);
    let invalid =
        drop_item(&NSURL::URLWithString(ns_string!("https://example.invalid/audio.wav")).unwrap());
    assert!(!drop(&[refs[0], &invalid]));
    refs.push(&items[0]);
    assert!(!drop(&refs));
    assert!(page.notice.stringValue().to_string().contains("16"));
    assert_eq!(page.queue.selectedRow(), 15);
    assert_eq!(cell(0, 0), "181-seconds.wav");
    assert_eq!(cell(15, 0), long_name(5));
    assert_eq!(cell(14, 0), long_name(6));
    act(&page.start);
    settle();
    assert_eq!(*CALLS.lock().unwrap(), (5..18).rev().collect::<Vec<_>>());
    assert_eq!(page.queue.selectedRow(), 15);
    assert_eq!(page.queue_scroll.documentVisibleRect(), viewport);
    assert_eq!(page.result.string().to_string(), "row 5");
    assert_eq!(
        page.file_label.stringValue().to_string(),
        "已完成 13 · 失败 3 · 剩余 0"
    );
    batch_queue_layout(app, page, None, [(14, "row 6"), (15, "row 5")]);
    for (row, marker) in [(15, 5), (14, 6)] {
        select(row);
        assert_eq!(page.result_caption.string().to_string(), long_name(marker));
        let path = folder.join(format!("selected-{marker}.txt"));
        page.fixture.borrow_mut().as_mut().unwrap().save = Some(url(&path));
        act(&page.save_text);
        assert_eq!(fs::read_to_string(path).unwrap(), format!("row {marker}"));
    }
    for (row, error) in [(0, "180 秒"), (1, "20 MB"), (2, "完整解码")] {
        select(row);
        assert_eq!(title(row as isize), "失败");
        assert!(page.result.string().to_string().contains(error));
    }
    println!(
        "PASS chooser and drop at 16 rows, 17 rejected, order and selection preserved, type/size/duration failures remain local"
    );
}
