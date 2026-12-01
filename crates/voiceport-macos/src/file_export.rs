//! Save finished transcripts without replacing existing directory entries.
use std::{
    ffi::OsStr,
    io::{self, Write},
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub(crate) const DEFAULT_NAME: &str = "转写结果";
pub(crate) const MAX_NAMES: usize = 1000;

#[derive(Clone, Copy)]
pub enum ExportFormat {
    Text,
    Markdown,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Text => "txt",
            Self::Markdown => "md",
        }
    }
}

fn stage(directory: &Path, format: ExportFormat, text: &str) -> io::Result<NamedTempFile> {
    let mut temporary = NamedTempFile::new_in(directory)?;
    let file = temporary.as_file_mut();
    match format {
        ExportFormat::Text => file.write_all(text.as_bytes())?,
        ExportFormat::Markdown => {
            // Indent every line so transcript text cannot introduce active markup.
            writeln!(file, "# {DEFAULT_NAME}\n")?;
            for line in text.lines() {
                writeln!(file, "    {line}")?;
            }
        }
    }
    file.sync_all()?;
    Ok(temporary)
}

pub(crate) fn save(path: &Path, format: ExportFormat, text: &str) -> io::Result<()> {
    if !path.is_absolute() || path.extension() != Some(OsStr::new(format.extension())) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    stage(directory, format, text)?.persist_noclobber(path)?;
    Ok(())
}

/// Save each supplied successful result in order. A collision only consumes a
/// name, and a failed write does not prevent later results from being saved.
pub fn save_batch<'a>(
    directory: &Path,
    format: ExportFormat,
    results: impl IntoIterator<Item = (&'a Path, &'a str)>,
) -> Vec<io::Result<PathBuf>> {
    results
        .into_iter()
        .map(|(source, text)| save_in_directory(directory, format, source, text))
        .collect()
}

fn save_in_directory(
    directory: &Path,
    format: ExportFormat,
    source: &Path,
    text: &str,
) -> io::Result<PathBuf> {
    if !directory.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let stem = source.file_stem().unwrap_or(OsStr::new(DEFAULT_NAME));
    let bytes = stem.as_bytes();
    let mut temporary = stage(directory, format, text)?;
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
            .ok_or(io::ErrorKind::InvalidFilename)?;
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
            Err(error) => return Err(error.error),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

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
                .map(|n| format!("第 {n} 项\n[plain text](local)"))
                .collect();
            let outputs = save_batch(
                &exports,
                format,
                transcripts
                    .iter()
                    .map(|text| (source.as_path(), text.as_str())),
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
                    ExportFormat::Text => text.as_bytes().to_vec(),
                    ExportFormat::Markdown => {
                        format!("# 转写结果\n\n    第 {n} 项\n    [plain text](local)\n")
                            .into_bytes()
                    }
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
                        let text = format!("writer {number}");
                        start.wait();
                        let output =
                            save_in_directory(directory, ExportFormat::Text, source, &text)
                                .unwrap();
                        assert_eq!(fs::read(&output).unwrap(), text.as_bytes());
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
