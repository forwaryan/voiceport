use super::*;
use crate::app::glass_probe::{capture, pump};
use std::path::Path;

pub(in crate::app) fn run(
    mtm: MainThreadMarker, workbench: &NSWindow, appearance: &NSAppearance, output: &Path, name: &str,
) {
    let origin = workbench.frame().origin;
    let frame = rect(origin.x + 348., origin.y + 205., WIDTH, HEIGHT);
    let mut panel = Panel::new(mtm);
    panel.window.setAppearance(Some(appearance));
    for (state, stage, level, expected) in [
        ("recording", Stage::Capture(CaptureStage::Recording), Some(3), "正在录音"),
        ("recording-static", Stage::Capture(CaptureStage::Recording), None, "正在录音"),
        ("recovering", Stage::Capture(CaptureStage::Recovering), None, "正在恢复麦克风"),
        ("disconnected", Stage::Capture(CaptureStage::Disconnected), None, "麦克风已断开"),
        ("transcribing", Stage::Transcribing, None, "正在转写"),
    ] {
        panel.show(frame, stage, level);
        pump();
        assert!(!panel.window.isKeyWindow() && !panel.window.isMainWindow());
        assert!(panel.window.ignoresMouseEvents());
        assert_eq!(panel.label.accessibilityLabel().unwrap().to_string(), expected);
        let visible = panel.bars.iter().filter(|bar| !bar.isHidden()).count();
        assert_eq!(visible, usize::from(level.unwrap_or(0)));
        println!("{name} {state} passive=true accessible={expected} bars={visible}");
        capture(&panel.window, output, &format!("{name}-overlay-{state}"));
    }
    panel.hide();
    assert!(!panel.window.isVisible());
}
