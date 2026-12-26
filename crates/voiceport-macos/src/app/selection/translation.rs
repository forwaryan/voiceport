use std::sync::mpsc::{Receiver, TryRecvError};

pub(super) const UNAVAILABLE: &str =
    "本机翻译需要 macOS 26 或更高版本及支持翻译的 VoicePort 构建。";
#[cfg(voiceport_swift)]
const MISSING: &str = "此语言对尚未安装或不可用。请在系统设置中检查翻译语言。";
const FAILED: &str = "本机翻译失败，未替换。请关闭后重试。";

type ResultText = Result<String, &'static str>;

pub(super) fn preview(
    selection: &mut super::Selection,
    result: ResultText,
) -> Result<(), &'static str> {
    let text = result?;
    if text == selection.original() || !selection.preview_text(text) {
        return Err("译文为空、未改变或含有不支持的内容。未替换。");
    }
    Ok(())
}

pub(super) struct Job {
    receiver: Receiver<ResultText>,
    #[cfg(voiceport_swift)]
    _task: Option<native::Task>,
}

impl Job {
    pub(super) fn poll(&self, expired: bool) -> Option<ResultText> {
        if expired {
            return Some(Err("翻译超时，已取消。请关闭后重新开始。"));
        }
        match self.receiver.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(FAILED)),
        }
    }
}

#[cfg(voiceport_swift)]
mod native {
    use super::*;
    use std::{ffi::c_void, sync::mpsc};

    unsafe extern "C" {
        fn voiceport_translation_available() -> bool;
        fn voiceport_translation_start(
            bytes: *const u8,
            length: usize,
            to_chinese: bool,
            context: usize,
            finish: unsafe extern "C" fn(usize, i32, *const u8, usize),
        ) -> *mut c_void;
        fn voiceport_translation_cancel(task: *mut c_void);
    }

    pub(in super::super) fn available() -> bool {
        unsafe { voiceport_translation_available() }
    }

    unsafe extern "C" fn finish(context: usize, status: i32, bytes: *const u8, length: usize) {
        // Swift calls this once, keeping the UTF-8 buffer live for this call only.
        let sender = unsafe { Box::from_raw(context as *mut mpsc::Sender<ResultText>) };
        let result = match status {
            0 if !bytes.is_null() && length <= 400_000 => {
                let text = unsafe { std::slice::from_raw_parts(bytes, length) };
                std::str::from_utf8(text)
                    .map(str::to_owned)
                    .map_err(|_| FAILED)
            }
            1 => Err(MISSING),
            _ => Err(FAILED),
        };
        let _ = sender.send(result);
    }

    pub(in super::super) fn start(original: &str, to_chinese: bool) -> Job {
        let (sender, receiver) = mpsc::channel();
        // Swift copies the input synchronously and takes ownership of the sender.
        let task = unsafe {
            voiceport_translation_start(
                original.as_ptr(),
                original.len(),
                to_chinese,
                Box::into_raw(Box::new(sender)) as usize,
                finish,
            )
        };
        Job {
            receiver,
            _task: Some(Task(task)),
        }
    }

    #[test]
    fn selection_translation_callback_distinguishes_missing_languages_and_failure() {
        for (status, expected) in [(1, MISSING), (2, FAILED), (0, FAILED)] {
            let (sender, receiver) = mpsc::channel::<ResultText>();
            let context = Box::into_raw(Box::new(sender)) as usize;
            unsafe { finish(context, status, std::ptr::null(), 0) };
            assert_eq!(receiver.try_recv().unwrap(), Err(expected));
        }
    }

    pub(super) struct Task(*mut c_void);

    impl Drop for Task {
        fn drop(&mut self) {
            unsafe { voiceport_translation_cancel(self.0) }
        }
    }
}

#[cfg(voiceport_swift)]
pub(super) use native::{available, start};

#[cfg(not(voiceport_swift))]
pub(super) fn available() -> bool {
    false
}

#[cfg(not(voiceport_swift))]
pub(super) fn start(_: &str, _: bool) -> Job {
    let (sender, receiver) = std::sync::mpsc::channel();
    let _ = sender.send(Err(UNAVAILABLE));
    Job { receiver }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        controller::recent_dictations::fixture::{ReceiverState, SyntheticTarget},
        delivery::{
            Selection,
            model::{Snapshot, TextRange},
        },
    };
    use std::{cell::RefCell, rc::Rc, sync::mpsc};

    fn editor() -> (Selection, Rc<RefCell<ReceiverState>>) {
        let state = Rc::new(RefCell::new(ReceiverState {
            snapshot: Snapshot {
                text: "左🙂开会右".into(),
                selection: TextRange {
                    location: 3,
                    length: 2,
                },
            },
            writes: 0,
            confirm: true,
            failure: None,
        }));
        let selection =
            Selection::capture_target(Box::new(SyntheticTarget(state.clone()))).unwrap();
        (selection, state)
    }

    #[test]
    fn selection_translation_requires_a_valid_preview_and_explicit_confirmation() {
        let (mut selection, state) = editor();
        assert_eq!(selection.original(), "开会");
        preview(&mut selection, Ok("Meeting".into())).unwrap();
        assert_eq!(state.borrow().writes, 0);
        assert!(selection.copy(|text| text == "Meeting"));
        assert_eq!(state.borrow().writes, 0);
        assert!(preview(&mut selection, Ok("Late".into())).is_err());
        selection.confirm().unwrap();
        assert!(selection.poll().unwrap());
        assert!(selection.confirm().is_err());
        assert_eq!(state.borrow().snapshot.text, "左🙂Meeting右");
        assert_eq!(state.borrow().writes, 1);
    }

    #[test]
    fn selection_translation_rejects_changed_target_and_keeps_copy() {
        let (mut selection, state) = editor();
        preview(&mut selection, Ok("Meeting".into())).unwrap();
        state.borrow_mut().snapshot.selection.location = 0;
        assert!(selection.confirm().is_err());
        assert_eq!(state.borrow().writes, 0);
        assert!(selection.copy(|text| text == "Meeting"));
    }

    #[test]
    fn selection_translation_failure_and_invalid_output_cannot_write_or_copy() {
        for result in [
            Err(UNAVAILABLE),
            Err(FAILED),
            Ok(" ".into()),
            Ok("开会".into()),
            Ok("a\nb".into()),
            Ok("x".repeat(100_001)),
        ] {
            let (mut selection, state) = editor();
            assert!(preview(&mut selection, result).is_err());
            assert!(!selection.copy(|_| unreachable!()));
            assert!(selection.confirm().is_err());
            assert_eq!(state.borrow().writes, 0);
        }
    }

    fn job() -> (Job, mpsc::Sender<ResultText>) {
        let (sender, receiver) = mpsc::channel();
        (
            Job {
                receiver,
                #[cfg(voiceport_swift)]
                _task: None,
            },
            sender,
        )
    }

    #[test]
    fn selection_translation_cancel_and_expiry_isolate_late_results() {
        let (old, late) = job();
        let (current, sender) = job();
        assert!(old.poll(false).is_none());
        drop(old);
        assert!(late.send(Ok("Cancelled".into())).is_err());
        assert!(current.poll(false).is_none());
        sender.send(Ok("Expired".into())).unwrap();
        let (mut selection, state) = editor();
        assert!(preview(&mut selection, current.poll(true).unwrap()).is_err());
        assert!(selection.result().is_none());
        assert_eq!(state.borrow().writes, 0);
    }

    #[cfg(not(voiceport_swift))]
    #[test]
    fn selection_translation_old_sdk_is_unavailable() {
        assert!(!available());
        assert_eq!(start("text", true).poll(false), Some(Err(UNAVAILABLE)));
    }
}
