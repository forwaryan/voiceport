//! Save finished transcripts without replacing existing directory entries.
use crate::FileTranscript;
use std::{
    ffi::OsStr,
    io::{self, Write},
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub(crate) const DEFAULT_NAME: &str = "转写结果";
pub(crate) const MAX_NAMES: usize = 1000;

pub use voiceport_control::FileFormat as ExportFormat;

#[derive(Debug)]
pub enum ExportError {
    Write,
    UnsupportedFormat,
    MissingTimestamps,
}

impl ExportError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Write => "export_error",
            Self::UnsupportedFormat => "unsupported_format",
            Self::MissingTimestamps => "missing_timestamps",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::Write => "无法保存转写结果，请选择可写目录中的新文件名。",
            Self::UnsupportedFormat => "所选转写来源不支持 SRT 字幕导出。",
            Self::MissingTimestamps => "这次转写没有完整的有效分段时码，无法导出 SRT。",
        }
    }
}

impl From<io::Error> for ExportError {
    fn from(_: io::Error) -> Self {
        Self::Write
    }
}

fn timestamp(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02},{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1_000 % 60,
        ms % 1_000
    )
}

fn stage(
    directory: &Path,
    format: ExportFormat,
    result: &FileTranscript,
) -> Result<NamedTempFile, ExportError> {
    let cues = if format == ExportFormat::Srt {
        let cues = result
            .subtitles
            .as_deref()
            .ok_or(ExportError::UnsupportedFormat)?;
        if cues.is_empty() {
            return Err(ExportError::MissingTimestamps);
        }
        cues
    } else {
        &[]
    };
    let mut temporary = NamedTempFile::new_in(directory)?;
    let file = temporary.as_file_mut();
    match format {
        ExportFormat::Text => file.write_all(result.text.as_bytes())?,
        ExportFormat::Markdown => {
            // Indent every line so transcript text cannot introduce active markup.
            writeln!(file, "# {DEFAULT_NAME}\n")?;
            for line in result.text.lines() {
                writeln!(file, "    {line}")?;
            }
        }
        ExportFormat::Srt => {
            for (i, cue) in cues.iter().enumerate() {
                writeln!(
                    file,
                    "{}\n{} --> {}\n{}\n",
                    i + 1,
                    timestamp(cue.start_ms),
                    timestamp(cue.end_ms),
                    cue.text
                )?;
            }
        }
    }
    file.sync_all()?;
    Ok(temporary)
}

pub(crate) fn save(
    path: &Path,
    format: ExportFormat,
    result: &FileTranscript,
) -> Result<(), ExportError> {
    if !path.is_absolute() || path.extension() != Some(OsStr::new(format.extension())) {
        return Err(ExportError::Write);
    }
    let directory = path.parent().ok_or(ExportError::Write)?;
    stage(directory, format, result)?
        .persist_noclobber(path)
        .map_err(|error| error.error)?;
    Ok(())
}

/// Save each supplied successful result in order. A collision only consumes a
/// name, and a failed write does not prevent later results from being saved.
pub fn save_batch<'a>(
    directory: &Path,
    format: ExportFormat,
    results: impl IntoIterator<Item = (&'a Path, &'a FileTranscript)>,
) -> Vec<Result<PathBuf, ExportError>> {
    results
        .into_iter()
        .map(|(source, result)| save_in_directory(directory, format, source, result))
        .collect()
}

pub(super) fn save_in_directory(
    directory: &Path,
    format: ExportFormat,
    source: &Path,
    result: &FileTranscript,
) -> Result<PathBuf, ExportError> {
    if !directory.is_absolute() {
        return Err(ExportError::Write);
    }
    let stem = source.file_stem().unwrap_or(OsStr::new(DEFAULT_NAME));
    let bytes = stem.as_bytes();
    let mut temporary = stage(directory, format, result)?;
    // SAFETY: The staged file is open on the destination filesystem.
    let name_max = unsafe { libc::fpathconf(temporary.as_file().as_raw_fd(), libc::_PC_NAME_MAX) };
    let name_max = usize::try_from(name_max).unwrap_or(255);
    let extension = format.extension();
    for number in 1..=MAX_NAMES {
        let suffix = if number == 1 {
            format!(".{extension}")
        } else {
            format!("-{number}.{extension}")
        };
        let budget = name_max
            .checked_sub(suffix.len())
            .ok_or(ExportError::Write)?;
        let mut end = bytes.len().min(budget);
        // Keep the original filesystem bytes but never cut through a UTF-8 character.
        if end < bytes.len() {
            while end > 0 && bytes[end] & 0b1100_0000 == 0b1000_0000 {
                end -= 1;
            }
        }
        let mut name = OsStr::from_bytes(&bytes[..end]).to_os_string();
        name.push(suffix);
        let path = directory.join(name);
        match temporary.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                temporary = error.file;
            }
            Err(_) => return Err(ExportError::Write),
        }
    }
    Err(ExportError::Write)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn srt_saves_ordered_cues_with_gaps_and_skips_untimed_results() {
        use crate::file_transcript::SubtitleCue;
        use crate::local_audio::RATE;
        let folder = tempfile::tempdir().unwrap();
        let directory = folder.path();
        let occupied = directory.join("episode.srt");
        fs::write(&occupied, "existing").unwrap();
        let result = FileTranscript {
            text: "plain result".into(),
            subtitles: Some(vec![
                SubtitleCue::from_chunk(0.125, 1.025, "English\r\n\r\n line two", 0, 3 * RATE)
                    .unwrap(),
                SubtitleCue::from_chunk(0.250, 0.500, "中文", 61 * RATE, RATE).unwrap(),
            ]),
        };
        let untimed = FileTranscript {
            text: "missing timing".into(),
            subtitles: Some(vec![]),
        };
        let unsupported = FileTranscript::plain("plain only");
        let batch = save_batch(
            directory,
            ExportFormat::Srt,
            [
                (Path::new("one/episode.wav"), &result),
                (Path::new("missing.mp3"), &untimed),
                (Path::new("unsupported.wav"), &unsupported),
                (Path::new("two/episode.m4a"), &result),
            ],
        );
        let expected = "1\n00:00:00,125 --> 00:00:01,150\nEnglish\nline two\n\n2\n00:01:01,250 --> 00:01:01,750\n中文\n\n";
        assert_eq!(
            fs::read_to_string(batch[0].as_ref().unwrap()).unwrap(),
            expected
        );
        assert!(matches!(batch[1], Err(ExportError::MissingTimestamps)));
        assert!(matches!(batch[2], Err(ExportError::UnsupportedFormat)));
        assert_eq!(batch[0].as_ref().unwrap(), &directory.join("episode-2.srt"));
        assert_eq!(batch[3].as_ref().unwrap(), &directory.join("episode-3.srt"));
        assert_eq!(
            fs::read_to_string(batch[3].as_ref().unwrap()).unwrap(),
            expected
        );
        assert!(save(&occupied, ExportFormat::Srt, &result).is_err());
        assert_eq!(fs::read_to_string(&occupied).unwrap(), "existing");
        let single = directory.join("single.srt");
        save(&single, ExportFormat::Srt, &result).unwrap();
        assert_eq!(fs::read_to_string(single).unwrap(), expected);
        assert_eq!(fs::read_dir(directory).unwrap().count(), 4);
    }

    #[test]
    fn maximum_length_wav_stem_collisions_reserve_suffix_and_extension_bytes() {
        let folder = tempfile::tempdir().unwrap();
        let exports = folder.path().join("exports");
        fs::create_dir(&exports).unwrap();
        let multibyte = "界".repeat(82);
        let fixtures = [
            (
                "a".repeat(251),
                "a".repeat(249),
                "a".repeat(248),
                ExportFormat::Text,
            ),
            (
                format!("{multibyte}a界b"),
                format!("{multibyte}a界"),
                format!("{multibyte}a"),
                ExportFormat::Markdown,
            ),
        ];
        for (stem, short, shorter, format) in fixtures {
            let source = folder.path().join(format!("{stem}.wav"));
            assert_eq!(source.file_name().unwrap().len(), 255);
            fs::write(&source, b"synthetic audio bytes").unwrap();
            let extension = format.extension();
            let occupied = exports.join(format!("{stem}.{extension}"));
            fs::write(&occupied, b"existing export bytes").unwrap();
            let transcripts: Vec<_> = (2..=11)
                .map(|n| FileTranscript::plain(format!("第 {n} 项\n[plain text](local)")))
                .collect();
            let outputs = save_batch(
                &exports,
                format,
                transcripts.iter().map(|text| (source.as_path(), text)),
            );
            assert_eq!(outputs.len(), transcripts.len());
            for (i, (output, text)) in outputs.into_iter().zip(&transcripts).enumerate() {
                let n = i + 2;
                let output = output.unwrap();
                let expected_stem = if n < 10 { &short } else { &shorter };
                let expected = format!("{expected_stem}-{n}.{extension}");
                assert_eq!(
                    output.file_name().unwrap().to_str(),
                    Some(expected.as_str())
                );
                assert!(expected.len() <= 255);
                let bytes = match format {
                    ExportFormat::Text => text.text.as_bytes().to_vec(),
                    ExportFormat::Markdown => {
                        format!("# 转写结果\n\n    第 {n} 项\n    [plain text](local)\n")
                            .into_bytes()
                    }
                    ExportFormat::Srt => unreachable!(),
                };
                assert_eq!(fs::read(output).unwrap(), bytes);
            }
            assert_eq!(fs::read(source).unwrap(), b"synthetic audio bytes");
            assert_eq!(fs::read(occupied).unwrap(), b"existing export bytes");
        }
        assert_eq!(fs::read_dir(&exports).unwrap().count(), 22);
    }

    #[test]
    fn concurrent_long_name_exports_never_replace_prior_writes() {
        let folder = tempfile::tempdir().unwrap();
        let directory = folder.path();
        let stem = "x".repeat(251);
        let source = PathBuf::from(format!("{stem}.wav"));
        let occupied = directory.join(format!("{stem}.txt"));
        fs::write(&occupied, b"existing").unwrap();
        let writers = 8;
        let start = std::sync::Barrier::new(writers);
        let paths = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..writers)
                .map(|number| {
                    let (source, start) = (&source, &start);
                    scope.spawn(move || {
                        let result = FileTranscript::plain(format!("writer {number}"));
                        start.wait();
                        let output =
                            save_in_directory(directory, ExportFormat::Text, source, &result)
                                .unwrap();
                        assert_eq!(fs::read(&output).unwrap(), result.text.as_bytes());
                        output
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect::<std::collections::HashSet<_>>()
        });
        assert_eq!(paths.len(), writers);
        let short = "x".repeat(249);
        for number in 2..=9 {
            assert!(paths.contains(&directory.join(format!("{short}-{number}.txt"))));
        }
        assert_eq!(fs::read(occupied).unwrap(), b"existing");
        assert_eq!(fs::read_dir(directory).unwrap().count(), writers + 1);
    }
}
