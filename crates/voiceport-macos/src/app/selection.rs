//! One local preview, bound to the editor observed before presenting the panel.
mod translation;

use super::*;
use crate::delivery::{MenuInput, Selection};
use crate::selection_rewrite;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Replace,
    Rewrite,
    Translate,
}

enum Work {
    Recording,
    ChoosingLanguage,
    Translating(translation::Job),
    Rewriting(selection_rewrite::RewriteJob),
    Finished,
}
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(60);

pub(super) struct Panel {
    window: Retained<NSPanel>,
    generation: u64,
    started: Instant,
    selection: Selection,
    status: Retained<NSTextField>,
    preview: Retained<NSTextView>,
    stop: Retained<NSButton>,
    confirm: Retained<NSButton>,
    copy: Retained<NSButton>,
    cancel: Retained<NSButton>,
    mode: Mode,
    work: Work,
    to_english: Option<Retained<NSButton>>,
    writing: bool,
}

fn preview_rewrite(
    selection: &mut Selection,
    result: Result<String, selection_rewrite::RewriteError>,
) -> Result<(), &'static str> {
    let text = result.map_err(|error| error.message())?;
    selection
        .preview_text(text)
        .then_some(())
        .ok_or("改写结果无法预览，请关闭后重新开始。")
}

fn text_area(d: &Delegate, view: &NSView, title: &str, y: f64) -> Retained<NSTextView> {
    d.label(view, title, rect(20., y + 102., 460., 20.), 13.);
    let scroll = NSTextView::scrollableTextView(d.mtm());
    scroll.setFrame(rect(20., y, 460., 98.));
    scroll.setBorderType(NSBorderType::BezelBorder);
    let text = scroll
        .documentView()
        .unwrap()
        .downcast::<NSTextView>()
        .unwrap();
    text.setEditable(false);
    text.setSelectable(false);
    text.setRichText(false);
    text.setAccessibilityLabel(Some(&NSString::from_str(title)));
    view.addSubview(&scroll);
    text
}

impl Panel {
    fn new(
        d: &Delegate,
        selection: Selection,
        generation: u64,
        controls: MenuInput,
        mode: Mode,
    ) -> Self {
        let translating = mode == Mode::Translate;
        let window = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(d.mtm()),
            rect(0., 0., 500., 378.),
            NSWindowStyleMask::Titled | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(match mode {
            Mode::Translate => ns_string!("选区翻译"),
            Mode::Rewrite => ns_string!("选区语音改写"),
            Mode::Replace => ns_string!("选区语音替换"),
        });
        window.setHidesOnDeactivate(false);
        window.setExcludedFromWindowsMenu(true);
        window.setLevel(NSFloatingWindowLevel);
        window.center();
        controls.panel_window.set(window.windowNumber());
        let view = window.contentView().unwrap();
        let initial = if translating {
            "选择翻译方向。仅使用本机已安装的语言。"
        } else {
            "正在准备本机识别…"
        };
        let status = d.label(&view, initial, rect(20., 318., 460., 44.), 14.);
        let original = text_area(d, &view, "原文", 192.);
        original.setString(&NSString::from_str(selection.original()));
        let preview = text_area(d, &view, "替换预览", 62.);
        let button =
            |title, x, width| d.button(&view, title, sel!(selectionAction:), x, 15., width);
        let cancel = button("取消", 20., 82.);
        let stop = if translating {
            button("英语 → 简体中文", 110., 180.)
        } else {
            button("停止并识别", 110., 112.)
        };
        let to_english = translating.then(|| button("简体中文 → 英语", 300., 180.));
        let copy = button("复制结果", 230., 112.);
        let confirm = button("确认替换", 350., 130.);
        stop.setEnabled(translating);
        for control in [&copy, &confirm] {
            control.setEnabled(false);
            control.setHidden(translating);
        }
        Self {
            window,
            generation,
            started: Instant::now(),
            selection,
            status,
            preview,
            stop,
            confirm,
            copy,
            cancel,
            mode,
            work: if translating {
                Work::ChoosingLanguage
            } else {
                Work::Recording
            },
            to_english,
            writing: false,
        }
    }

    fn message(&self, text: &str) {
        if self.status.stringValue().to_string() != text {
            self.status.setStringValue(&NSString::from_str(text));
        }
    }

    fn poll(&mut self, c: &mut Controller, now: Instant) -> bool {
        if !self.writing && !c.state.accepts(self.generation) {
            if matches!(self.work, Work::Finished) && !self.confirm.isEnabled() {
                return true;
            }
            self.finish_work();
            self.confirm.setEnabled(false);
            self.cancel.setTitle(ns_string!("关闭"));
            self.message("原会话已结束，无法继续替换。请检查原文。");
            return true;
        }
        if self.writing {
            match self.selection.poll() {
                Ok(true) => return false,
                Ok(false) => (),
                Err(_) => self.write_failed(),
            }
        }
        match &mut self.work {
            Work::Finished | Work::ChoosingLanguage => return true,
            Work::Rewriting(job) => {
                let Some(result) = job.poll() else {
                    return true;
                };
                match preview_rewrite(&mut self.selection, result) {
                    Ok(()) => self.show_preview(),
                    Err(message) => self.message(message),
                }
                self.finish_work();
                return true;
            }
            Work::Translating(job) => {
                let Some(result) = job.poll(now.duration_since(self.started) >= LIMIT) else {
                    return true;
                };
                match translation::preview(&mut self.selection, result) {
                    Ok(()) => self.show_preview(),
                    Err(message) => self.message(message),
                }
                self.finish_work();
                return true;
            }
            Work::Recording => (),
        }
        let Some(instruction) = c.first_run_trial() else {
            return false;
        };
        if now.duration_since(self.started) >= LIMIT {
            self.message("识别超时，已取消。请关闭后重新开始。");
        } else {
            match c.state.phase {
                Phase::Permissions => return true,
                Phase::Recording => {
                    self.stop.setEnabled(true);
                    self.message(if self.mode == Mode::Rewrite {
                        "请说「把这段话写得更简短」这样的指令，说完点「停止并识别」。"
                    } else {
                        "请说「把周三改成周五」这样的指令，说完点「停止并识别」。"
                    });
                    return true;
                }
                Phase::Transcribing => {
                    self.stop.setEnabled(false);
                    self.message("正在本机识别指令…");
                    return true;
                }
                Phase::Ready if self.mode == Mode::Rewrite => {
                    let instruction = instruction.to_owned();
                    c.close_first_run_trial();
                    self.stop.setEnabled(false);
                    match selection_rewrite::start(self.selection.original(), &instruction) {
                        Ok(job) => {
                            self.work = Work::Rewriting(job);
                            self.message("正在本机改写选区…");
                        }
                        Err(error) => {
                            self.message(error.message());
                            self.finish_work();
                        }
                    }
                    return true;
                }
                Phase::Ready if self.selection.preview(instruction) => {
                    self.show_preview();
                }
                Phase::Ready => self.message(
                    "仅支持单次字面替换。请说「把周三改成周五」，原词须在选区内唯一匹配。",
                ),
                _ => self.message("本机识别失败，未替换。请关闭后检查语音模型和麦克风。"),
            }
        }
        self.finish_work();
        c.close_first_run_trial();
        true
    }

    fn show_preview(&self) {
        self.preview
            .setString(&NSString::from_str(self.selection.result().unwrap()));
        self.copy.setEnabled(true);
        self.confirm.setEnabled(true);
        self.message("请核对预览。确认后仅替换原选区。");
    }

    fn finish_work(&mut self) {
        self.work = Work::Finished;
        self.stop.setEnabled(false);
        if let Some(button) = &self.to_english {
            button.setEnabled(false);
        }
        if !self.confirm.isEnabled() {
            self.cancel.setTitle(ns_string!("关闭"));
        }
    }

    fn write_failed(&mut self) {
        self.writing = false;
        self.cancel.setEnabled(true);
        self.message("无法确认原选区或替换结果。请检查原文，或复制预览。");
    }

    fn act(
        &mut self,
        sender: &NSButton,
        c: &mut Controller,
        copy: impl FnOnce(&str) -> bool,
    ) -> bool {
        if std::ptr::eq(sender, &*self.cancel) {
            return !self.selection.can_close();
        }
        if !sender.isEnabled()
            || (!c.state.accepts(self.generation) && !std::ptr::eq(sender, &*self.copy))
        {
            return true;
        }
        let primary = std::ptr::eq(sender, &*self.stop);
        if matches!(self.work, Work::ChoosingLanguage)
            && (primary
                || self
                    .to_english
                    .as_deref()
                    .is_some_and(|button| std::ptr::eq(sender, button)))
        {
            self.stop.setEnabled(false);
            self.stop.setHidden(true);
            if let Some(button) = &self.to_english {
                button.setEnabled(false);
                button.setHidden(true);
            }
            self.copy.setHidden(false);
            self.confirm.setHidden(false);
            self.message(if primary {
                "正在本机翻译为简体中文…"
            } else {
                "正在本机翻译为英语…"
            });
            self.started = Instant::now();
            self.work = Work::Translating(translation::start(self.selection.original(), primary));
        } else if primary && matches!(self.work, Work::Recording) && c.first_run_trial().is_some() {
            self.stop.setEnabled(false);
            c.stop();
        } else if std::ptr::eq(sender, &*self.copy) {
            self.message(if self.selection.copy(copy) {
                "已复制结果。"
            } else {
                "复制失败。"
            });
        } else if std::ptr::eq(sender, &*self.confirm) {
            self.confirm.setEnabled(false);
            self.cancel.setTitle(ns_string!("关闭"));
            self.cancel.setEnabled(false);
            self.writing = true;
            self.message("正在核对原选区及替换结果…");
            if self.selection.confirm().is_err() {
                self.write_failed();
            }
        }
        true
    }

    fn close(self, c: &mut Controller) {
        if matches!(self.work, Work::Recording) && c.state.accepts(self.generation) {
            c.close_first_run_trial();
        }
        self.window.orderOut(None);
    }
}

impl Delegate {
    pub(super) fn start_selection(&self) {
        self.begin_selection(Mode::Replace);
    }

    pub(super) fn start_rewrite(&self) {
        self.begin_selection(Mode::Rewrite);
    }

    pub(super) fn start_translation(&self) {
        self.begin_selection(Mode::Translate);
    }

    fn begin_selection(&self, mode: Mode) {
        let existing = self
            .ivars()
            .selection
            .borrow()
            .as_ref()
            .map(|panel| panel.window.clone());
        if let Some(window) = existing {
            window.orderFrontRegardless();
            return;
        }
        let unlocked = self.trial_unlocked()
            && !self
                .ivars()
                .quick_panel
                .get()
                .is_some_and(|panel| panel.dictation_handoff_pending());
        let mut error = None;
        self.with_controller(|c| {
            if mode == Mode::Rewrite
                && let Err(reason) = selection_rewrite::availability()
            {
                error = Some(reason.message());
                return;
            }
            let source = if mode == Mode::Translate {
                if !translation::available() {
                    error = Some(translation::UNAVAILABLE);
                    return;
                }
                if !unlocked || c.busy() || c.audio_input_busy() || c.first_run_trial().is_some() {
                    error = Some("请先结束当前任务，再开始选区翻译。");
                    return;
                }
                None
            } else {
                match first_run::selection_source(c, unlocked) {
                    Ok(source) => Some(source),
                    Err(message) => {
                        error = Some(message);
                        return;
                    }
                }
            };
            let controls = MenuInput::default();
            let Ok(selection) = Selection::capture(controls.clone()) else {
                error = Some("请在支持直接编辑的输入框中选中文字，并检查辅助功能授权。");
                return;
            };
            if let Some(source) = source {
                c.start_first_run_trial(source);
                if c.first_run_trial().is_none() {
                    error = Some("本机录音未开始。");
                    return;
                }
            }
            let panel = Panel::new(self, selection, c.state.generation(), controls, mode);
            self.ivars().selection.replace(Some(panel));
        });
        let window = self
            .ivars()
            .selection
            .borrow()
            .as_ref()
            .map(|panel| panel.window.clone());
        if let Some(window) = window {
            window.orderFrontRegardless();
        }
        if let Some(message) = error {
            let alert = NSAlert::new(self.mtm());
            alert.setMessageText(match mode {
                Mode::Translate => ns_string!("无法开始选区翻译"),
                Mode::Rewrite => ns_string!("无法开始选区语音改写"),
                Mode::Replace => ns_string!("无法开始选区语音替换"),
            });
            alert.setInformativeText(&NSString::from_str(message));
            alert.addButtonWithTitle(ns_string!("关闭"));
            alert.runModal();
        }
    }

    pub(super) fn handle_selection(&self, sender: &NSButton) {
        self.with_controller(|c| {
            let mut slot = self.ivars().selection.borrow_mut();
            if let Some(panel) = slot.as_mut()
                && !panel.act(sender, c, Delivery::copy)
            {
                slot.take().unwrap().close(c);
            }
        });
    }

    pub(super) fn poll_selection(&self, c: &mut Controller) {
        let mut slot = self.ivars().selection.borrow_mut();
        if let Some(panel) = slot.as_mut()
            && !panel.poll(c, Instant::now())
        {
            slot.take().unwrap().close(c);
        }
    }

    pub(super) fn selection_write_pending(&self) -> bool {
        self.ivars()
            .selection
            .borrow()
            .as_ref()
            .is_some_and(|panel| !panel.selection.can_close())
    }

    pub(super) fn close_selection(&self) -> bool {
        if self.selection_write_pending() {
            return true;
        }
        let Some(panel) = self.ivars().selection.borrow_mut().take() else {
            return false;
        };
        self.with_controller(|c| panel.close(c));
        true
    }
}

#[cfg(test)]
mod rewrite_tests {
    use super::*;
    use crate::{
        controller::recent_dictations::fixture::{ReceiverState, SyntheticTarget},
        delivery::model::{Snapshot, TextRange},
    };
    use std::rc::Rc;

    #[test]
    fn selection_rewrite_preview_requires_confirmation_and_rechecks_original() {
        for changed in [false, true] {
            let state = Rc::new(RefCell::new(ReceiverState {
                snapshot: Snapshot {
                    text: "左🙂周三开会右".into(),
                    selection: TextRange {
                        location: 3,
                        length: 4,
                    },
                },
                writes: 0,
                confirm: true,
                failure: None,
            }));
            let mut selection =
                Selection::capture_target(Box::new(SyntheticTarget(state.clone()))).unwrap();
            assert!(preview_rewrite(&mut selection, Ok("周三见".into())).is_ok());
            assert!(selection.copy(|text| text == "周三见"));
            assert_eq!(state.borrow().writes, 0);
            assert!(preview_rewrite(&mut selection, Ok("迟到".into())).is_err());
            if changed {
                state.borrow_mut().snapshot.selection.location = 0;
                assert!(selection.confirm().is_err());
                assert!(selection.copy(|text| text == "周三见"));
                assert_eq!(state.borrow().writes, 0);
            } else {
                selection.confirm().unwrap();
                assert!(selection.poll().unwrap());
                assert_eq!(state.borrow().snapshot.text, "左🙂周三见右");
                assert_eq!(state.borrow().writes, 1);
            }
            assert!(selection.confirm().is_err());
        }
    }
}

#[cfg(debug_assertions)]
pub(super) fn fixture(
    delegate: &Delegate,
    asr: &crate::controller::AudioFixtureAsr,
    until: &impl Fn(Phase, &dyn Fn(&Controller) -> bool),
) {
    use crate::{
        controller::recent_dictations::fixture::{ReceiverState, SyntheticTarget},
        delivery::model::{Snapshot, TextRange},
    };
    let editor = std::rc::Rc::new(RefCell::new(ReceiverState {
        snapshot: Snapshot {
            text: "左周三开会右".into(),
            selection: TextRange {
                location: 1,
                length: 4,
            },
        },
        writes: 0,
        confirm: true,
        failure: None,
    }));
    for instruction in ["把周三改成周五。", "润色一下", "把周三改成周五"] {
        let controls = MenuInput::default();
        let selection =
            Selection::capture_target(Box::new(SyntheticTarget(editor.clone()))).unwrap();
        let mut generation = 0;
        delegate.with_controller(|c| {
            c.start_first_run_trial(first_run::selection_source(c, true).unwrap());
            generation = c.state.generation();
        });
        let mut panel = Panel::new(delegate, selection, generation, controls, Mode::Replace);
        assert!(!panel.window.isVisible());
        assert!(!panel.confirm.isEnabled() && !panel.copy.isEnabled());
        until(Phase::Recording, &|c| c.capture_level().is_some());
        delegate.with_controller(|c| {
            assert!(panel.poll(c, Instant::now()));
            assert!(panel.stop.isEnabled());
            let stop = panel.stop.clone();
            assert!(panel.act(&stop, c, |_| unreachable!()));
        });
        until(Phase::Transcribing, &|c| !c.finalizing_capture());
        asr.take_live_local(generation, true);
        asr.send_result(generation, Ok(instruction));
        until(Phase::Ready, &|c| !c.audio_input_busy());
        delegate.with_controller(|c| {
            assert!(panel.poll(c, Instant::now()));
            assert!(c.first_run_trial().is_none());
            assert_eq!(c.transcript, "Previous dictation");
            assert!(!c.has_recent_dictations() && c.gui_dictation_receipt().is_none());
            assert_eq!(editor.borrow().writes, 0);
            if instruction == "润色一下" {
                assert!(!panel.copy.isEnabled() && !panel.confirm.isEnabled());
            } else {
                assert_eq!(panel.preview.string().to_string(), "周五开会");
                let copy = panel.copy.clone();
                let mut copied = String::new();
                assert!(panel.act(&copy, c, |text| {
                    copied.push_str(text);
                    true
                }));
                assert_eq!(copied, "周五开会");
                assert_eq!(editor.borrow().writes, 0);
            }
            if instruction.ends_with('。') {
                let cancel = panel.cancel.clone();
                assert!(!panel.act(&cancel, c, |_| unreachable!()));
            } else if panel.confirm.isEnabled() {
                let confirm = panel.confirm.clone();
                assert!(panel.act(&confirm, c, |_| unreachable!()));
                assert!(!panel.poll(c, Instant::now()));
            }
            panel.close(c);
        });
    }
    assert_eq!(editor.borrow().snapshot.text, "左周五开会右");
    assert_eq!(editor.borrow().writes, 1);
}
