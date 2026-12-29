//! Compare whole graphemes and return ranges in AppKit's UTF-16 coordinates.
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Default)]
pub(crate) struct Changes {
    pub(crate) first: Vec<Range<usize>>,
    pub(crate) second: Vec<Range<usize>>,
}

fn mark(ranges: &mut Vec<Range<usize>>, offset: &mut usize, text: &str) {
    let start = *offset;
    *offset += text.encode_utf16().count();
    if let Some(last) = ranges.last_mut().filter(|last| last.end == start) {
        last.end = *offset;
    } else {
        ranges.push(start..*offset);
    }
}

pub(crate) fn changes(first: &str, second: &str) -> Changes {
    let mut changes = Changes::default();
    if first == second {
        return changes;
    }
    let mut a = first.graphemes(true).peekable();
    let mut b = second.graphemes(true).peekable();
    let mut left = 0;
    while a.peek().is_some() && a.peek() == b.peek() {
        left += a.next().unwrap().encode_utf16().count();
        b.next();
    }
    let mut right = left;
    // Preserve a distant common tail even for a large insertion. Look ahead only
    // a fixed distance in the middle, so unrelated long texts need no edit matrix.
    while a.clone().next_back().is_some() && a.clone().next_back() == b.clone().next_back() {
        a.next_back();
        b.next_back();
    }
    while let (Some(&old), Some(&new)) = (a.peek(), b.peek()) {
        if old == new {
            let len = old.encode_utf16().count();
            left += len;
            right += len;
            a.next();
            b.next();
            continue;
        }
        let remove = a
            .clone()
            .take(32)
            .position(|g| g == new)
            .unwrap_or(usize::MAX);
        let insert = b
            .clone()
            .take(32)
            .position(|g| g == old)
            .unwrap_or(usize::MAX);
        if remove <= insert {
            mark(&mut changes.first, &mut left, a.next().unwrap());
        }
        if insert <= remove {
            mark(&mut changes.second, &mut right, b.next().unwrap());
        }
    }
    for g in a {
        mark(&mut changes.first, &mut left, g);
    }
    for g in b {
        mark(&mut changes.second, &mut right, g);
    }
    changes
}

#[cfg(test)]
mod tests {
    #[test]
    fn chinese_edits_and_complex_graphemes_use_whole_utf16_ranges() {
        let first = "明天👩🏽‍💻去北京，e\u{301}。";
        let second = "明天👨‍💻去上海，é。";
        let diff = super::changes(first, second);
        assert_eq!(diff.first, [2..9, 10..12, 13..15]);
        assert_eq!(diff.second, [2..7, 8..10, 11..12]);
        let diff = super::changes("🇨🇳\r\n你好", "🇨🇳\r\n您好！");
        assert_eq!(diff.first.as_slice(), std::slice::from_ref(&(6..7)));
        assert_eq!(diff.second, [6..7, 8..9]);
    }

    #[test]
    fn long_insertions_and_replacements_keep_both_ends() {
        let first = "早".repeat(50_000) + "旧" + &"晚".repeat(50_000);
        let second = "早".repeat(50_000) + &"新".repeat(20_000) + &"晚".repeat(50_000);
        let diff = super::changes(&first, &second);
        assert_eq!(
            diff.first.as_slice(),
            std::slice::from_ref(&(50_000..50_001))
        );
        assert_eq!(
            diff.second.as_slice(),
            std::slice::from_ref(&(50_000..70_000))
        );
        assert!(super::changes(&first, &first).first.is_empty());
    }
}
