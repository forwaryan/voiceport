//! Save finished transcripts without replacing existing directory entries.
use std::{
    ffi::OsStr,
    io::{self, Write},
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
    let mut temporary = stage(directory, format, text)?;
    for number in 1..=MAX_NAMES {
        let mut name = stem.to_os_string();
        if number > 1 {
            name.push(format!("-{number}"));
        }
        name.push(".");
        name.push(format.extension());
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
