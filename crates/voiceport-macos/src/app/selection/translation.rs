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
    task: *mut std::ffi::c_void,
}

impl Job {
    pub(super) fn poll(&self) -> Option<ResultText> {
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
        Job { receiver, task }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe { voiceport_translation_cancel(self.task) }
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
