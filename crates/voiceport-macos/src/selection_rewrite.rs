//! One local rewrite per explicit selection request. The panel owns the job and
//! passes successful text through the same preview and confirmation as literal edits.
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(30);
const MAX_ORIGINAL_BYTES: usize = 4096;
const MAX_INSTRUCTION_BYTES: usize = 1024;
const MAX_RESULT_BYTES: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RewriteError {
    Unsupported,
    Disabled,
    NotReady,
    InvalidInput,
    TooLong,
    Refused,
    Language,
    InvalidResult,
    Timeout,
    Failed,
}

impl RewriteError {
    pub(crate) fn message(&self) -> &'static str {
        match self {
            Self::Unsupported => {
                "选区改写需要 macOS 26 或更新版本及支持 Apple 智能的设备和应用版本。"
            }
            Self::Disabled => "请先在系统设置中启用 Apple 智能，再重新开始。",
            Self::NotReady => "系统语言模型尚未就绪，请稍后重试。",
            Self::InvalidInput => "请选择非空文字，并说出改写要求。",
            Self::TooLong => "选区或指令过长，请缩短后重试。",
            Self::Refused => "系统语言模型拒绝了这次改写。",
            Self::Language => "系统语言模型暂不支持这次改写的语言。",
            Self::InvalidResult => "改写结果为空、与原文相同、过长或包含换行及控制字符。",
            Self::Timeout => "本机改写超时，已取消。",
            Self::Failed => "本机改写失败，请关闭后重试。",
        }
    }
}

fn status(code: i32) -> Result<(), RewriteError> {
    match code {
        0 => Ok(()),
        2 => Err(RewriteError::Unsupported),
        3 => Err(RewriteError::Disabled),
        4 => Err(RewriteError::NotReady),
        5 => Err(RewriteError::Refused),
        6 => Err(RewriteError::Language),
        7 => Err(RewriteError::TooLong),
        _ => Err(RewriteError::Failed),
    }
}

pub(crate) fn availability() -> Result<(), RewriteError> {
    #[cfg(voiceport_swift)]
    let code = native::availability();
    #[cfg(not(voiceport_swift))]
    let code = 2;
    status(code)
}

fn checked_instruction<'a>(original: &str, instruction: &'a str) -> Result<&'a str, RewriteError> {
    let instruction = instruction.trim();
    if original.trim().is_empty() || instruction.is_empty() {
        return Err(RewriteError::InvalidInput);
    }
    if original.len() > MAX_ORIGINAL_BYTES || instruction.len() > MAX_INSTRUCTION_BYTES {
        return Err(RewriteError::TooLong);
    }
    Ok(instruction)
}

pub(crate) fn start(original: &str, instruction: &str) -> Result<RewriteJob, RewriteError> {
    let instruction = checked_instruction(original, instruction)?;
    #[cfg(voiceport_swift)]
    {
        let handle = native::Handle::start(original, instruction)?;
        Ok(RewriteJob::new(original, move || handle.poll()))
    }
    #[cfg(not(voiceport_swift))]
    {
        let _ = instruction;
        Err(RewriteError::Unsupported)
    }
}

type Poll = Box<dyn FnMut() -> Option<Result<String, RewriteError>>>;

pub(crate) struct RewriteJob {
    original: String,
    started: Instant,
    poll: Option<Poll>,
}

impl RewriteJob {
    #[cfg(any(voiceport_swift, test))]
    fn new(
        original: &str,
        poll: impl FnMut() -> Option<Result<String, RewriteError>> + 'static,
    ) -> Self {
        Self {
            original: original.to_owned(),
            started: Instant::now(),
            poll: Some(Box::new(poll)),
        }
    }

    pub(crate) fn poll(&mut self) -> Option<Result<String, RewriteError>> {
        let poll = self.poll.as_mut()?;
        let result = if self.started.elapsed() >= LIMIT {
            Err(RewriteError::Timeout)
        } else {
            let result = poll()?;
            if self.started.elapsed() >= LIMIT {
                Err(RewriteError::Timeout)
            } else {
                result
            }
        };
        // Dropping the closure releases the native task, including on timeout.
        self.poll = None;
        Some(result.and_then(|text| {
            if text.trim().is_empty()
                || text == self.original
                || text.len() > MAX_RESULT_BYTES
                || crate::delivery::model::automatic(&text) != text
            {
                Err(RewriteError::InvalidResult)
            } else {
                Ok(text)
            }
        }))
    }
}

#[cfg(voiceport_swift)]
mod native {
    use super::{MAX_RESULT_BYTES, RewriteError, status};
    use std::{ffi::c_void, ptr::NonNull};

    unsafe extern "C" {
        fn voiceport_rewrite_availability() -> i32;
        fn voiceport_rewrite_start(
            original: *const u8,
            original_len: usize,
            instruction: *const u8,
            instruction_len: usize,
            handle: *mut *mut c_void,
        ) -> i32;
        fn voiceport_rewrite_poll(
            handle: *mut c_void,
            context: *mut c_void,
            receive: unsafe extern "C" fn(*mut c_void, *const u8, usize),
        ) -> i32;
        fn voiceport_rewrite_release(handle: *mut c_void);
    }

    pub(super) fn availability() -> i32 {
        unsafe { voiceport_rewrite_availability() }
    }

    pub(super) struct Handle(NonNull<c_void>);

    impl Handle {
        pub(super) fn start(original: &str, instruction: &str) -> Result<Self, RewriteError> {
            let mut handle = std::ptr::null_mut();
            // Swift copies both slices before returning and retains exactly one job on success.
            status(unsafe {
                voiceport_rewrite_start(
                    original.as_ptr(),
                    original.len(),
                    instruction.as_ptr(),
                    instruction.len(),
                    &mut handle,
                )
            })?;
            NonNull::new(handle).map(Self).ok_or(RewriteError::Failed)
        }

        pub(super) fn poll(&self) -> Option<Result<String, RewriteError>> {
            let mut text = Err(RewriteError::InvalidResult);
            // The callback runs synchronously on this stack. No Rust reference escapes to Swift.
            let code = unsafe {
                voiceport_rewrite_poll(
                    self.0.as_ptr(),
                    std::ptr::from_mut(&mut text).cast(),
                    receive,
                )
            };
            if code == 1 {
                return None;
            }
            Some(status(code).and(text))
        }
    }

    unsafe extern "C" fn receive(context: *mut c_void, bytes: *const u8, len: usize) {
        if bytes.is_null() || len == 0 || len > MAX_RESULT_BYTES {
            return;
        }
        // The bridge lends the buffer for this call only.
        let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
        if let Ok(text) = std::str::from_utf8(bytes) {
            unsafe { *context.cast::<Result<String, RewriteError>>() = Ok(text.to_owned()) };
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { voiceport_rewrite_release(self.0.as_ptr()) };
        }
    }

    #[test]
    fn callback_copies_only_bounded_valid_utf8() {
        for (bytes, expected) in [
            ("周五🙂".as_bytes(), Some("周五🙂")),
            (&[0xff][..], None),
            (&[][..], None),
            (&[b'a'; MAX_RESULT_BYTES + 1][..], None),
        ] {
            let mut text: Result<String, RewriteError> = Err(RewriteError::InvalidResult);
            unsafe {
                receive(
                    std::ptr::from_mut(&mut text).cast(),
                    bytes.as_ptr(),
                    bytes.len(),
                )
            };
            assert_eq!(text.as_deref().ok(), expected);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn rejects_bad_input_before_model_lookup() {
        for (original, instruction) in [("", "简短"), (" \t", "简短"), ("原文", " \n")] {
            assert_eq!(
                start(original, instruction).err(),
                Some(RewriteError::InvalidInput)
            );
        }
        for (original, instruction) in [
            ("中".repeat(MAX_ORIGINAL_BYTES / 3 + 1), "简短".into()),
            ("原文".into(), "a".repeat(MAX_INSTRUCTION_BYTES + 1)),
        ] {
            assert_eq!(
                start(&original, &instruction).err(),
                Some(RewriteError::TooLong)
            );
        }
    }

    #[test]
    fn instruction_limit_counts_utf8_bytes_after_trimming() {
        let exact = format!("{}a", "中".repeat(341));
        assert_eq!(exact.len(), MAX_INSTRUCTION_BYTES);
        let padded = format!("\u{3000}{exact} \n");
        assert_eq!(checked_instruction("原文", &padded), Ok(exact.as_str()));
        assert_eq!(
            checked_instruction("原文", &(exact + "a")),
            Err(RewriteError::TooLong)
        );
    }

    #[test]
    fn unavailable_and_unknown_statuses_never_produce_preview() {
        for (code, expected) in [
            (2, RewriteError::Unsupported),
            (3, RewriteError::Disabled),
            (4, RewriteError::NotReady),
            (5, RewriteError::Refused),
            (6, RewriteError::Language),
            (7, RewriteError::TooLong),
            (8, RewriteError::Failed),
            (99, RewriteError::Failed),
        ] {
            assert_eq!(status(code), Err(expected));
            assert!(!expected.message().is_empty());
            let mut job =
                RewriteJob::new("原文", move || Some(status(code).map(|_| String::new())));
            assert_eq!(job.poll(), Some(Err(expected)));
            assert_eq!(job.poll(), None);
        }
    }

    #[cfg(not(voiceport_swift))]
    #[test]
    fn missing_bridge_blocks_even_valid_requests() {
        assert_eq!(availability(), Err(RewriteError::Unsupported));
        assert_eq!(start("原文", "简短").err(), Some(RewriteError::Unsupported));
    }

    #[test]
    fn only_one_complete_result_can_reach_preview() {
        let mut results =
            [None, Some(Ok("周五开会🙂".into())), Some(Ok("迟到".into()))].into_iter();
        let mut job = RewriteJob::new("我们周五开会", move || results.next().unwrap());
        assert_eq!(job.poll(), None);
        assert_eq!(job.poll(), Some(Ok("周五开会🙂".into())));
        assert_eq!(job.poll(), None);
    }

    #[test]
    fn rejects_unsafe_or_unchanged_text_without_rewriting_it() {
        for output in [
            "",
            "  ",
            "原文",
            "两\n行",
            "a\0b",
            "a\u{202e}b",
            "a\u{2028}b",
            &"a".repeat(MAX_RESULT_BYTES + 1),
        ] {
            let output = output.to_owned();
            let mut job = RewriteJob::new("原文", move || Some(Ok(output.clone())));
            assert_eq!(job.poll(), Some(Err(RewriteError::InvalidResult)));
        }
    }

    #[test]
    fn cancellation_and_timeout_release_the_task_without_accepting_late_output() {
        for timeout in [false, true] {
            let token = Rc::new(());
            let weak = Rc::downgrade(&token);
            let mut job = RewriteJob::new("原文", move || {
                let _keep_alive = &token;
                panic!("late result was polled")
            });
            if timeout {
                job.started -= LIMIT;
                assert_eq!(job.poll(), Some(Err(RewriteError::Timeout)));
                assert_eq!(job.poll(), None);
                assert!(weak.upgrade().is_none());
            }
            drop(job);
            assert!(weak.upgrade().is_none());
        }
    }
}
