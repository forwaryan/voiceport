use crate::local_audio::RATE;

/// A file result can carry cues in addition to the ordinary plain transcript.
#[derive(Debug, PartialEq, Eq)]
pub struct FileTranscript {
    pub text: String,
    // None means the source did not supply subtitles. An empty list means
    // the source supported them but this file had missing or invalid cues.
    pub(crate) subtitles: Option<Vec<SubtitleCue>>,
}

impl FileTranscript {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            subtitles: None,
        }
    }

    pub(crate) fn has_subtitles(&self) -> bool {
        self.subtitles.as_ref().is_some_and(|cues| !cues.is_empty())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SubtitleCue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

impl SubtitleCue {
    pub(crate) fn from_chunk(
        start: f32,
        duration: f32,
        text: &str,
        offset: usize,
        samples: usize,
    ) -> Option<Self> {
        let start = f64::from(start);
        let duration = f64::from(duration);
        let end = start + duration;
        let limit = samples as f64 / RATE as f64;
        // Whisper timestamp tokens advance in 20 ms frames. Clip a final
        // rounded boundary by at most one frame to the available audio.
        if !start.is_finite()
            || !duration.is_finite()
            || start < 0.0
            || duration <= 0.0
            || start >= limit
            || end > limit + 0.020_001
        {
            return None;
        }
        let base = offset as f64 / RATE as f64;
        let start_ms = ((base + start) * 1000.0).round() as u64;
        let end_ms = ((base + end.min(limit)) * 1000.0).round() as u64;
        let text = text
            .split(['\r', '\n'])
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        (end_ms > start_ms && !text.is_empty()).then_some(Self {
            start_ms,
            end_ms,
            text,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cue_rejects_invalid_time_ranges_and_blank_text() {
        for (start, duration, text) in [
            (f32::NAN, 1.0, "speech"),
            (0.0, f32::INFINITY, "speech"),
            (-0.1, 0.2, "speech"),
            (0.1, 0.0, "speech"),
            (0.9, 0.3, "speech"),
            (1.0, 0.01, "speech"),
            (0.1, 0.2, " \n\r"),
        ] {
            assert!(SubtitleCue::from_chunk(start, duration, text, 0, RATE).is_none());
        }
        let cue = SubtitleCue::from_chunk(0.9, 0.12, "speech", 30 * RATE, RATE).unwrap();
        assert_eq!((cue.start_ms, cue.end_ms), (30_900, 31_000));
    }
}
