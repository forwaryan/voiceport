//! A single literal edit. Reject ambiguous instructions and overlapping matches.
pub(super) fn rewrite(original: &str, instruction: &str) -> Option<String> {
    let command = instruction.trim().strip_prefix('把')?;
    let command = command.strip_suffix(['。', '.']).unwrap_or(command);
    let (from, to) = command.split_once("改成")?;
    let (from, to) = (from.trim(), to.trim());
    if from.is_empty()
        || to.is_empty()
        || from == to
        || to.contains("改成")
        || command.contains(['，', ',', '。', '！', '？', '；', ';', '\n', '\r'])
    {
        return None;
    }
    let index = original.find(from)?;
    let next = index + original[index..].chars().next()?.len_utf8();
    if original[next..].contains(from) {
        return None;
    }
    let mut result = original.to_owned();
    result.replace_range(index..index + from.len(), to);
    Some(result)
}

use super::{
    MenuInput,
    model::{self, Failure, OwnedSpan, Target},
    native,
};

pub(crate) struct Selection {
    span: OwnedSpan<Box<dyn Target>>,
    result: Option<String>,
    received: bool,
    submitted: bool,
}

impl Selection {
    pub(crate) fn capture(controls: MenuInput) -> Result<Self, Failure> {
        Self::capture_target(native::capture_selection(controls)?)
    }

    pub(crate) fn capture_target(target: Box<dyn Target>) -> Result<Self, Failure> {
        let span = OwnedSpan::capture(target)?;
        if span.original().trim().is_empty()
            || span.original().encode_utf16().count() > model::MAX_TEXT
        {
            return Err(Failure::Selection);
        }
        Ok(Self {
            span,
            result: None,
            received: false,
            submitted: false,
        })
    }

    pub(crate) fn original(&self) -> &str {
        self.span.original()
    }

    pub(crate) fn preview(&mut self, instruction: &str) -> bool {
        self.preview_text(rewrite(self.original(), instruction).unwrap_or_default())
    }

    pub(crate) fn preview_text(&mut self, text: String) -> bool {
        if self.received || self.submitted {
            return false;
        }
        self.received = true;
        self.result = Some(text).filter(|text| {
            !text.trim().is_empty()
                && text.encode_utf16().count() <= model::MAX_TEXT
                && model::automatic(text) == *text
        });
        self.result.is_some()
    }

    pub(crate) fn result(&self) -> Option<&str> {
        self.result.as_deref()
    }

    pub(crate) fn copy(&self, write: impl FnOnce(&str) -> bool) -> bool {
        self.result().is_some_and(write)
    }

    pub(crate) fn confirm(&mut self) -> Result<(), Failure> {
        if std::mem::replace(&mut self.submitted, true) {
            return Err(Failure::Ended);
        }
        let text = self.result.as_deref().ok_or(Failure::Content)?;
        self.span.update(text, true)
    }

    pub(crate) fn can_close(&self) -> bool {
        !self.span.has_pending()
    }

    pub(crate) fn poll(&mut self) -> Result<bool, Failure> {
        self.span.poll()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_literal_match_in_the_selection() {
        assert_eq!(
            rewrite("周三开会🙂", "把周三改成周五。"),
            Some(String::from("周五开会🙂"))
        );
        for (source, instruction) in [
            ("周三周三", "把周三改成周五"),
            ("哈哈哈", "把哈哈改成好"),
            ("周三", "把周二改成周五"),
            ("周三", "把周三改成周三"),
            ("周三", "把周三改成"),
            ("周三", "把改成周五"),
            ("周三", "把周三改成周四改成周五"),
            ("周三", "把周三改成周五，再润色"),
            ("周三", "润色一下"),
            ("周三", ""),
        ] {
            assert_eq!(rewrite(source, instruction), None);
        }
    }
}
