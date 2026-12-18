//! Offscreen input-device page fixture with synthetic audio observations.
use super::*;
use crate::app::quick_panel::fixture::capture_view;
use crate::audio::devices::fixture::Backend;
use crate::local_models::SessionSource;
use crate::storage::Storage;
use objc2::Message;
use std::{
    path::Path,
    time::{Duration, Instant},
};

fn wait(panel: &Panel, request: bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if panel.fixture_refresh(request) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "synthetic input snapshot did not arrive"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn find(view: &NSView, id: &NSString) -> Option<Retained<NSView>> {
    if NSAccessibility::accessibilityIdentifier(view).as_deref() == Some(id) {
        return Some(view.retain());
    }
    view.subviews().iter().find_map(|child| find(&child, id))
}

fn find_text(view: &NSView, text: &str) -> Option<Retained<NSTextField>> {
    if let Some(field) = view.downcast_ref::<NSTextField>()
        && field.stringValue().to_string() == text
    {
        return Some(field.retain());
    }
    view.subviews()
        .iter()
        .find_map(|child| find_text(&child, text))
}

fn controller<T>(owner: &Delegate, action: impl FnOnce(&mut Controller) -> T) -> T {
    let mut slot = owner.ivars().controller.borrow_mut();
    action(slot.as_mut().unwrap())
}

fn assert_tone(row: &Row, tone: Tone, placeholder: bool) {
    assert_eq!(row.style.get(), Some((tone, placeholder)));
    let expected = tone_color(tone);
    assert!(
        row.dot.fillColor().isEqual(Some(&*expected)),
        "dot color does not match {tone:?}"
    );
}

fn check(panel: &Panel) {
    let page = panel.view();
    let ui = panel.controls();
    assert_eq!(page.frame().size, NSSize::new(572., 408.));
    let device_card = find(&page, ns_string!("voiceport.microphone.device-card")).unwrap();
    let status_card = find(&page, ns_string!("voiceport.microphone.status-card")).unwrap();
    let test_card = find(&page, ns_string!("voiceport.microphone.test-card")).unwrap();
    for (card, expected) in [
        (&device_card, rect(16., 288., 540., 80.)),
        (&status_card, rect(16., 153., 540., 127.)),
        (&test_card, rect(16., 16., 540., 129.)),
    ] {
        assert_eq!(card.frame(), expected);
        assert!(card.isDescendantOf(&page));
        assert!(!card.isAccessibilityElement());
    }
    assert_eq!(
        device_card.frame().min().y - status_card.frame().max().y,
        8.
    );
    assert_eq!(status_card.frame().min().y - test_card.frame().max().y, 8.);

    let device_views: [&NSView; 3] = [&ui.selection, &ui.refresh, &ui.inventory];
    for view in device_views {
        assert!(view.isDescendantOf(&device_card));
    }
    let status_views: [&NSView; 12] = [
        &ui.system.label,
        &ui.system.dot,
        &ui.system.value,
        &ui.permission.label,
        &ui.permission.dot,
        &ui.permission.value,
        &ui.activity.label,
        &ui.activity.dot,
        &ui.activity.value,
        &ui.actual.label,
        &ui.actual.dot,
        &ui.actual.value,
    ];
    for view in status_views {
        assert!(view.isDescendantOf(&status_card));
    }
    assert!(ui.test.isDescendantOf(&test_card));
    assert!(ui.level.isDescendantOf(&test_card));

    assert_eq!(ui.selection.frame(), rect(16., 24., 388., 30.));
    assert_eq!(ui.refresh.frame(), rect(412., 23., 112., 32.));
    assert_eq!(ui.inventory.frame(), rect(16., 6., 508., 14.));
    assert_eq!(ui.refresh.frame().max().x, 524.);
    assert_eq!(
        ui.refresh.frame().min().x - ui.selection.frame().max().x,
        8.
    );
    assert_eq!(ui.test.frame(), rect(372., 91., 152., 32.));
    assert_eq!(ui.test.frame().max().x, 524.);
    assert_eq!(ui.level.frame(), rect(16., 7., 508., 80.));
    assert_eq!(ui.level.maximumNumberOfLines(), 5);
    let test_heading = find_text(&test_card, "电平测试").unwrap();
    assert_eq!(test_heading.frame(), rect(16., 99., 348., 16.));
    assert!(test_heading.frame().max().x <= ui.test.frame().min().x);

    let rows = [&ui.system, &ui.permission, &ui.activity, &ui.actual];
    for (row, y) in rows.iter().zip([77., 53., 29., 5.]) {
        assert_eq!(row.label.frame(), rect(16., y + 4., 132., 16.));
        assert_eq!(row.dot.frame(), rect(152., y + 8., 8., 8.));
        assert_eq!(row.value.frame(), rect(166., y + 3., 358., 18.));
        assert_eq!(row.dot.cornerRadius(), 4.);
        assert_eq!(row.dot.borderWidth(), 0.);
        assert!(!row.label.isAccessibilityElement());
        assert!(!row.dot.isAccessibilityElement());
        let label_width = row.label.cell().unwrap().cellSize().width;
        assert!(
            label_width <= row.label.frame().size.width,
            "label needs {label_width}pt, frame is {}pt",
            row.label.frame().size.width
        );
    }

    assert_eq!(
        ui.inventory.stringValue().to_string(),
        "设备列表来自最近一次检查。"
    );
    assert_eq!(ui.system.label.stringValue().to_string(), "系统默认输入");
    let system = ui.system.value.stringValue().to_string();
    assert!(system.starts_with("Synthetic input 1 · "), "{system}");
    assert_eq!(ui.permission.label.stringValue().to_string(), "麦克风授权");
    assert_eq!(ui.permission.value.stringValue().to_string(), "已允许");
    assert_eq!(ui.activity.label.stringValue().to_string(), "音频状态");
    assert_eq!(ui.activity.value.stringValue().to_string(), "空闲");
    assert_eq!(ui.actual.label.stringValue().to_string(), "实际录音输入");
    assert_eq!(ui.actual.value.stringValue().to_string(), "当前无录音输入");
    assert_eq!(
        ui.level.stringValue().to_string(),
        presentation::TEST_DESCRIPTION
    );
    assert_tone(&ui.system, Tone::Accent, false);
    assert_tone(&ui.permission, Tone::Good, false);
    assert_tone(&ui.activity, Tone::Neutral, true);
    assert_tone(&ui.actual, Tone::Neutral, true);
    for row in rows {
        let label = row.label.stringValue().to_string();
        let value = row.value.stringValue().to_string();
        let expected = format!("{label}：{value}");
        assert_eq!(row.value.toolTip().unwrap().to_string(), expected);
        assert_eq!(
            row.value.accessibilityLabel().unwrap().to_string(),
            expected
        );
    }
    assert_eq!(
        ui.level.toolTip().unwrap().to_string(),
        presentation::TEST_DESCRIPTION
    );
    assert_eq!(
        ui.level.accessibilityLabel().unwrap().to_string(),
        presentation::TEST_DESCRIPTION
    );

    assert_eq!(
        NSAccessibility::accessibilityLabel(&*ui.selection)
            .unwrap()
            .to_string(),
        "听写麦克风偏好"
    );
    assert_eq!(ui.selection.numberOfItems(), 3);
    let titles = ui.selection.itemTitles();
    assert_eq!(titles.objectAtIndex(0).to_string(), "跟随系统输入（默认）");
    assert!(
        titles
            .objectAtIndex(1)
            .to_string()
            .starts_with("Synthetic input 1 · ")
    );
    assert!(
        titles
            .objectAtIndex(2)
            .to_string()
            .starts_with("Synthetic input 2 · ")
    );
    assert_eq!(ui.selection.indexOfSelectedItem(), 0);
    assert_eq!(ui.refresh.title().to_string(), "刷新设备");
    assert_eq!(ui.test.title().to_string(), "测试电平 · 10 秒");
    assert_eq!(ui.selection.action(), Some(sel!(chooseMicrophone:)));
    assert_eq!(ui.refresh.action(), Some(sel!(refreshMicrophones:)));
    assert_eq!(ui.test.action(), Some(sel!(testMicrophoneLevel:)));
    assert!(ui.selection.isEnabled() && ui.refresh.isEnabled() && ui.test.isEnabled());

    let [selection, refresh, test] = panel.tab_views();
    let selection_view: &NSView = &ui.selection;
    let refresh_view: &NSView = &ui.refresh;
    let test_view: &NSView = &ui.test;
    assert!(std::ptr::eq(selection, selection_view));
    assert!(std::ptr::eq(refresh, refresh_view));
    assert!(std::ptr::eq(test, test_view));
    assert_eq!(unsafe { selection.nextKeyView() }.as_deref(), Some(refresh));
    assert_eq!(unsafe { refresh.nextKeyView() }.as_deref(), Some(test));
    assert!(unsafe { test.nextKeyView() }.is_some());
}

fn check_permission_denied(panel: &Panel, backend: &Backend) {
    backend.set_authorized(false);
    wait(panel, true);
    let ui = panel.controls();
    assert_eq!(
        ui.permission.value.stringValue().to_string(),
        "已拒绝，可在系统设置中更改"
    );
    assert_tone(&ui.permission, Tone::Bad, false);
    backend.set_authorized(true);
    wait(panel, true);
    assert_eq!(ui.permission.value.stringValue().to_string(), "已允许");
    assert_tone(&ui.permission, Tone::Good, false);
}

fn check_level_capacity(panel: &Panel) {
    let level = &panel.controls().level;
    assert_eq!(level.maximumNumberOfLines(), 5);
    let original = level.stringValue();
    let long = "测试麦克风：Synthetic input 2 · 042896DC · 指定设备不可用，临时使用系统输入 · 已恢复录音\n最后一次读数 · 峰值：-6 dBFS\n打开麦克风超时，测试未开始。\n待音频输入释放后刷新设备，重新选择麦克风再测。";
    level.setStringValue(&NSString::from_str(long));
    let needed = level
        .cell()
        .unwrap()
        .cellSizeForBounds(rect(0., 0., level.frame().size.width, 1000.))
        .height;
    assert!(
        needed <= level.frame().size.height,
        "level text needs {needed}pt, frame is {}pt",
        level.frame().size.height
    );
    level.setStringValue(&original);
}

fn check_stopping(owner: &Delegate, panel: &Panel, backend: &Backend) {
    let (resume, entered) = backend.block_next_release();
    controller(owner, |c| {
        c.microphone_uid = Some("fixture-1".into());
        assert!(
            c.start_pinned(SessionSource::ChatGpt, String::new(), false)
                .is_some()
        );
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        controller(owner, |c| c.poll_with_start_gate(|_| true));
        let recording = controller(owner, |c| {
            c.microphone_route().is_some()
                && presentation::Activity::read(c, false, true) == presentation::Activity::Recording
        });
        if recording {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "synthetic recording did not start"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    controller(owner, |c| c.stop());
    assert!(panel.fixture_refresh(false));
    let ui = panel.controls();
    assert_eq!(
        ui.actual.label.stringValue().to_string(),
        "停止前的录音输入"
    );
    let route = controller(owner, |c| c.microphone_route()).unwrap();
    assert_eq!(ui.actual.value.stringValue().to_string(), route);
    let needed = ui.actual.label.cell().unwrap().cellSize().width;
    assert!(
        needed <= ui.actual.label.frame().size.width,
        "stopping label needs {needed}pt, frame is {}pt",
        ui.actual.label.frame().size.width
    );
    assert_eq!(
        ui.activity.value.stringValue().to_string(),
        "正在停止录音并释放输入"
    );
    assert_tone(&ui.actual, Tone::Warning, false);
    assert_tone(&ui.activity, Tone::Warning, false);
    resume.send(true).unwrap();
    entered.recv_timeout(Duration::from_secs(3)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        controller(owner, |c| c.poll_with_start_gate(|_| true));
        let idle = controller(owner, |c| {
            !c.audio_input_busy()
                && !c.finalizing_capture()
                && presentation::Activity::read(c, false, false) == presentation::Activity::Idle
        });
        if idle {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "synthetic recording did not stop"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    controller(owner, |c| c.microphone_uid = None);
    assert!(panel.fixture_refresh(false));
    assert_eq!(ui.actual.label.stringValue().to_string(), "实际录音输入");
    assert_eq!(ui.actual.value.stringValue().to_string(), "当前无录音输入");
    assert_tone(&ui.actual, Tone::Neutral, true);
    assert_eq!(ui.selection.indexOfSelectedItem(), 0);
}

fn check_resized(panel: &Panel, window: &NSWindow) {
    window.setContentSize(window.contentMinSize());
    window.contentView().unwrap().layoutSubtreeIfNeeded();
    let page = panel.view();
    assert_eq!(page.frame().size, NSSize::new(572., 408.));
    let host = unsafe { page.superview() }.unwrap();
    assert!(page.frame().min().x >= 0. && page.frame().max().x <= host.bounds().size.width);
    assert!(page.frame().min().y >= 0. && page.frame().max().y <= host.bounds().size.height);
    for (id, expected) in [
        (
            ns_string!("voiceport.microphone.device-card"),
            rect(16., 288., 540., 80.),
        ),
        (
            ns_string!("voiceport.microphone.status-card"),
            rect(16., 153., 540., 127.),
        ),
        (
            ns_string!("voiceport.microphone.test-card"),
            rect(16., 16., 540., 129.),
        ),
    ] {
        assert_eq!(find(&page, id).unwrap().frame(), expected);
    }
}

fn prepare(
    mtm: MainThreadMarker,
) -> (
    Retained<Delegate>,
    Retained<NSWindow>,
    Backend,
    crate::controller::AudioFixtureAsr,
    tempfile::TempDir,
) {
    let app = NSApplication::sharedApplication(mtm);
    let target = NSApplicationActivationPolicy::Prohibited;
    app.setActivationPolicy(target);
    assert_eq!(app.activationPolicy(), target);
    let owner = Delegate::new(mtm);
    let mut controller = Controller::new();
    controller.microphone_uid = None;
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let root = temp.path().canonicalize().unwrap();
    let backend = Backend::new(Storage::at(root.join("audio")));
    let asr = controller.install_audio_fixture(backend.clone());
    owner.ivars().controller.replace(Some(controller));
    let window = owner
        .prepare_workbench(Some(workbench::Page::Device))
        .retain();
    assert!(!window.isVisible() && !window.isKeyWindow());
    let panel = owner.ivars().microphone_panel.get().unwrap();
    wait(panel, true);
    window.contentView().unwrap().layoutSubtreeIfNeeded();
    (owner, window, backend, asr, temp)
}

pub(in crate::app) fn native(mtm: MainThreadMarker) {
    let (owner, window, backend, _asr, _temp) = prepare(mtm);
    let panel = owner.ivars().microphone_panel.get().unwrap();
    check(panel);
    check_permission_denied(panel, &backend);
    check_level_capacity(panel);
    check_stopping(&owner, panel, &backend);
    check_resized(panel, &window);
    window.close();
}

pub(in crate::app) fn run(mtm: MainThreadMarker, output: &Path) {
    let (owner, window, backend, _asr, _temp) = prepare(mtm);
    let panel = owner.ivars().microphone_panel.get().unwrap();
    check(panel);
    check_permission_denied(panel, &backend);
    check_level_capacity(panel);
    check_stopping(&owner, panel, &backend);
    check(panel);
    let content = window.contentView().unwrap();
    let light = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua }).unwrap();
    window.setAppearance(Some(&light));
    content.layoutSubtreeIfNeeded();
    capture_view(
        &window,
        &content,
        &output.join("workbench-device-light.png"),
    );
    let dark = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }).unwrap();
    window.setAppearance(Some(&dark));
    content.layoutSubtreeIfNeeded();
    capture_view(&window, &content, &output.join("workbench-device-dark.png"));
    check_resized(panel, &window);
    capture_view(
        &window,
        &content,
        &output.join("workbench-device-small.png"),
    );
    window.close();
}
