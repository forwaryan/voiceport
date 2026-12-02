//! Offscreen AppKit fixture for native actions, decoding, loopback and export.
use super::*;
use crate::{
    FileTranscript,
    file_transcript::SubtitleCue,
    local_models::CHATGPT,
    plugin_process::Custody,
    plugins::{HTTP, Source, Store},
};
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

fn operation_id(page: &Page) -> String {
    page.operation.borrow().as_ref().unwrap().id.clone()
}

fn assert_no_request(listener: &TcpListener) {
    assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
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
        format!("音频去向：{tail_origin}（本机服务，可能转发） · English")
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

pub fn isolated_file_transcription_regression(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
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
        files,
        source,
        start_control,
        cancel,
        result,
        text,
        markdown,
        srt,
        batch_export,
    ] = page.key_views();
    assert!(choose.isDescendantOf(&view) && source.isDescendantOf(&view));
    assert!(files.isDescendantOf(&view) && files.isHidden());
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
        page.result_caption.stringValue().to_string(),
        "synthetic input.wav · 仅在此页显示"
    );
    let save = |path: &Path, button: &NSButton| {
        page.fixture.borrow_mut().as_mut().unwrap().save = Some(url(path));
        assert!(unsafe {
            app.sendAction_to_from(button.action().unwrap(), Some(&owner), Some(button))
        });
    };
    save(&txt, &page.save_text);
    assert_eq!(fs::read_to_string(&txt).unwrap(), TEXT);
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

    let next_input = folder.path().join("next synthetic.wav");
    fs::write(&next_input, &audio).unwrap();
    let item = NSPasteboardItem::new();
    assert!(
        item.setString_forType(&url(&next_input).absoluteString().unwrap(), unsafe {
            NSPasteboardTypeFileURL
        })
    );
    assert!(area.accept_drop(Some(&NSArray::from_slice(&[&*item]))));
    assert!(page.start.isEnabled());
    assert_eq!(
        page.file_label.stringValue().to_string(),
        "next synthetic.wav"
    );
    assert_eq!(page.activity.stringValue().to_string(), "待转写");
    assert_eq!(
        page.result_caption.stringValue().to_string(),
        "synthetic input.wav · 仅在此页显示"
    );
    assert!(!area.accept_drop(Some(&NSArray::from_slice(&[&*item, &*item]))));
    assert!(page.notice.stringValue().to_string().contains("一个"));
    assert!(!page.start.isEnabled());
    assert_eq!(page.result.string().to_string(), TEXT);
    assert!(area.accept_drop(Some(&NSArray::from_slice(&[&*item]))));
    assert_eq!(CALLS.load(Ordering::SeqCst), 1);
    start();
    assert_ne!(first_operation, operation_id(page));
    assert_eq!(CALLS.load(Ordering::SeqCst), 2);
    assert_eq!(
        page.result_caption.stringValue().to_string(),
        "next synthetic.wav · 仅在此页显示"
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
    assert_eq!(CALLS.load(Ordering::SeqCst), 3);

    owner.with_controller(|c| c.file_jobs.use_test_transcriber(transcribe));
    start();
    assert_ne!(failed, operation_id(page));
    assert_eq!(CALLS.load(Ordering::SeqCst), 4);
    assert_eq!(
        page.result_caption.stringValue().to_string(),
        "synthetic input.wav · 仅在此页显示"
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
}

fn batch_export_layout(app: &NSApplication, page: &Page, output: &Path) {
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
        let bitmap = root.bitmapImageRepForCachingDisplayInRect(bounds).unwrap();
        expected_appearance.performAsCurrentDrawingAppearance(&RcBlock::new(|| {
            background.setFillColor(&NSColor::windowBackgroundColor().colorWithAlphaComponent(1.));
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
        fs::File::create_new(output.join(format!("files-batch-export-{name}.png")))
            .unwrap()
            .write_all(&png.to_vec())
            .unwrap();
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
        page.prepare_sources(c, None);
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
    CALLS.lock().unwrap().clear();
    choose(&[&urls[0], &urls[1], &urls[2]]);
    assert!(
        page.batch.borrow().is_some(),
        "local multiselect after single-file success"
    );
    assert!(page.start.isEnabled() && !page.source.isEnabled());
    assert!(!page.save_batch.isHidden() && !page.save_batch.isEnabled());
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
        page.batch_files.selectItemAtIndex(index);
        act(&page.batch_files);
    };
    let title = |index| {
        page.batch_files
            .itemAtIndex(index)
            .unwrap()
            .title()
            .to_string()
    };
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
    assert!(
        title(0).starts_with("已完成")
            && title(1).starts_with("失败")
            && title(2).starts_with("已完成")
    );
    select(1);
    assert!(page.notice.stringValue().to_string().contains("完整解码"));
    assert!(!page.save_text.isEnabled() && page.save_batch.isEnabled());
    assert_eq!(*CALLS.lock().unwrap(), [1, 3]);
    let exports = folder.join("batch-exports");
    fs::create_dir(&exports).unwrap();
    let previous = exports.join("batch-same.txt");
    fs::write(&previous, b"existing result").unwrap();
    act(&page.save_batch); // Cancelled picker.
    assert_eq!(fs::read_dir(&exports).unwrap().count(), 1);
    assert!(page.notice.stringValue().to_string().contains("完整解码"));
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
    select(2);
    assert!(page.save_text.isEnabled() && !page.save_srt.isEnabled());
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
    write(1, 2);
    act(&page.start);
    settle();
    select(1);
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
    if let Some(directory) = std::env::var_os("VOICEPORT_FILE_FIXTURE_SCREENSHOTS") {
        batch_export_layout(app, page, Path::new(&directory));
    }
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
        assert_eq!(page.notice.stringValue().to_string(), message);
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
    settle();
    BLOCK.store(false, Ordering::SeqCst);
    assert!((0..3).all(|index| title(index).starts_with("已取消")));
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
}
