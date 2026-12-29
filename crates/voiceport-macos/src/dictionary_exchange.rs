//! Local exchange for the post-transcription dictionary.
use crate::{
    dictation_dictionary::{Dictionary, RULE_LIMIT, Rule, format_rules, parse_rules},
    file_acl::has_no_extended_acl,
};
use std::{
    collections::HashSet,
    ffi::CString,
    fs::{Metadata, OpenOptions, Permissions},
    io::{Read, Write},
    iter::Peekable,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::Path,
    str::Chars,
};
use voiceport_control::DictionaryImportMode;

const HEADER: &str = "input,output";
const SCOPED_HEADER: &str = "input,output,bundle_id";
const PHRASE_HEADER: &str = "input,output,bundle_id,match";
const STATUS_HEADER: &str = "input,output,bundle_id,match,status";
const MAX_BYTES: usize = 1024 * 1024;
const FILE_ERROR: &str = "请选择可读取的 UTF-8 CSV 或 TXT 普通文件。";
const SAVE_ERROR: &str = "无法导出词典。请选择一个新的 .csv 文件名。";
const PRIVATE_SAVE_ERROR: &str = "无法确认导出文件仅当前用户可读写。请选择没有继承访问规则的目录。";
const CLEANUP_SAVE_ERROR: &str = "无法导出词典，也无法确认已清除临时文件内容。请检查所选目录中的 .voiceport-dictionary- 临时文件。";

pub(crate) struct ImportPlan {
    pub(crate) rules: Vec<Rule>,
    pub(crate) imported: usize,
    pub(crate) skipped_duplicates: usize,
}

impl ImportPlan {
    pub(crate) fn new(
        current: &[Rule],
        incoming: Vec<Rule>,
        mode: DictionaryImportMode,
    ) -> Result<Self, String> {
        let imported = incoming.len();
        let mut skipped_duplicates = 0;
        let rules = match mode {
            DictionaryImportMode::Replace => incoming,
            DictionaryImportMode::Merge => {
                let seen: HashSet<_> = current.iter().map(Rule::key).collect();
                let mut merged = current.to_vec();
                for rule in incoming {
                    if seen.contains(&rule.key()) {
                        skipped_duplicates += 1;
                    } else {
                        merged.push(rule);
                    }
                }
                merged
            }
        };
        Dictionary::compile(&rules)?;
        Ok(Self {
            rules,
            imported,
            skipped_duplicates,
        })
    }
}

fn extension(path: &Path) -> Option<&str> {
    path.extension().and_then(|value| value.to_str())
}

pub(crate) fn read(path: &Path) -> Result<Vec<Rule>, String> {
    let format = extension(path).map(str::to_ascii_lowercase);
    let Some(format @ ("csv" | "txt")) = format.as_deref().filter(|_| path.is_absolute()) else {
        return Err(FILE_ERROR.into());
    };
    let before = path.symlink_metadata().map_err(|_| FILE_ERROR)?;
    if !before.is_file() {
        return Err(FILE_ERROR.into());
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| FILE_ERROR)?;
    let opened = file.metadata().map_err(|_| FILE_ERROR)?;
    let fingerprint = |metadata: &std::fs::Metadata| {
        (
            metadata.dev(),
            metadata.ino(),
            metadata.len(),
            metadata.mtime(),
            metadata.mtime_nsec(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        )
    };
    if !opened.is_file() || fingerprint(&before) != fingerprint(&opened) {
        return Err(FILE_ERROR.into());
    }
    let oversized = "词典文件最多可读取 1 MiB。";
    if opened.len() > MAX_BYTES as u64 {
        return Err(oversized.into());
    }
    let mut text = String::new();
    (&mut file)
        .take(MAX_BYTES as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|_| FILE_ERROR)?;
    if text.len() > MAX_BYTES {
        return Err(oversized.into());
    }
    if text.len() as u64 != opened.len()
        || fingerprint(&file.metadata().map_err(|_| FILE_ERROR)?) != fingerprint(&opened)
    {
        return Err("词典文件在读取时发生变化，请重新选择。".into());
    }
    if format == "csv" {
        parse_csv(&text)
    } else {
        parse_rules(without_bom(&text))
    }
}

pub(crate) fn write(path: &Path, rules: &[Rule]) -> Result<(), String> {
    if !path.is_absolute() || !extension(path).is_some_and(|ext| ext.eq_ignore_ascii_case("csv")) {
        return Err(SAVE_ERROR.into());
    }
    let destination = CString::new(path.as_os_str().as_bytes()).map_err(|_| SAVE_ERROR)?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".voiceport-dictionary-")
        .disable_cleanup(true)
        .tempfile_in(path.parent().ok_or(SAVE_ERROR)?)
        .map_err(|_| SAVE_ERROR)?;
    let mut may_contain_rules = false;
    let result = (|| {
        let source =
            CString::new(temporary.path().as_os_str().as_bytes()).map_err(|_| SAVE_ERROR)?;
        temporary
            .as_file()
            .set_permissions(Permissions::from_mode(0o600))
            .map_err(|_| PRIVATE_SAVE_ERROR)?;
        verify_private_export(&temporary)?;
        may_contain_rules = true;
        temporary
            .write_all(format_csv(rules).as_bytes())
            .and_then(|_| temporary.as_file().sync_all())
            .map_err(|_| SAVE_ERROR)?;
        verify_private_export(&temporary)?;
        // An exclusive rename publishes one name or fails. In particular, it
        // cannot leave a second name behind if the filesystem rejects unlink.
        if unsafe { libc::renamex_np(source.as_ptr(), destination.as_ptr(), libc::RENAME_EXCL) }
            != 0
        {
            return Err(SAVE_ERROR);
        }
        Ok(())
    })();
    if let Err(error) = result {
        discard_export(temporary, may_contain_rules)?;
        return Err(error.into());
    }
    Ok(())
}

fn same_file(open: &Metadata, named: &Metadata) -> bool {
    named.is_file() && (open.dev(), open.ino()) == (named.dev(), named.ino())
}

fn verify_private_export(temporary: &tempfile::NamedTempFile) -> Result<(), &'static str> {
    let file = temporary.as_file();
    let open = file.metadata().map_err(|_| PRIVATE_SAVE_ERROR)?;
    let named = temporary
        .path()
        .symlink_metadata()
        .map_err(|_| PRIVATE_SAVE_ERROR)?;
    if !same_file(&open, &named)
        || open.nlink() != 1
        || open.uid() != unsafe { libc::geteuid() }
        || open.mode() & 0o7777 != 0o600
        || !matches!(has_no_extended_acl(file.as_raw_fd()), Ok(true))
    {
        return Err(PRIVATE_SAVE_ERROR);
    }
    // The creation descriptor can stay writable even if a fresh open is denied.
    let reopened = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(temporary.path())
        .map_err(|_| PRIVATE_SAVE_ERROR)?;
    if !same_file(&open, &reopened.metadata().map_err(|_| PRIVATE_SAVE_ERROR)?) {
        return Err(PRIVATE_SAVE_ERROR);
    }
    Ok(())
}

fn discard_export(
    temporary: tempfile::NamedTempFile,
    may_contain_rules: bool,
) -> Result<(), &'static str> {
    let (file, path) = temporary.into_parts();
    // Directory permissions can block unlink while the owned handle can still
    // clear the inode. If the handle cannot clear it, check that it was unlinked.
    let cleared = !may_contain_rules || file.set_len(0).and_then(|_| file.sync_all()).is_ok();
    if file.metadata().is_ok_and(|open| {
        path.symlink_metadata()
            .is_ok_and(|named| same_file(&open, &named))
    }) {
        let _ = path.close();
    }
    if cleared || file.metadata().is_ok_and(|open| open.nlink() == 0) {
        Ok(())
    } else {
        Err(CLEANUP_SAVE_ERROR)
    }
}

fn without_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

pub(crate) fn is_csv_editor(text: &str) -> bool {
    matches!(
        without_bom(text).lines().next(),
        Some(HEADER | SCOPED_HEADER | PHRASE_HEADER | STATUS_HEADER)
    )
}

pub(crate) fn parse_editor(text: &str) -> Result<Vec<Rule>, String> {
    if is_csv_editor(text) {
        parse_csv(text)
    } else {
        parse_rules(text)
    }
}

pub(crate) fn format_editor(rules: &[Rule]) -> String {
    // The legacy editor trims both fields. Use CSV if that would change a rule.
    if rules
        .iter()
        .any(|rule| rule.input != rule.input.trim() || rule.output != rule.output.trim())
    {
        format_csv(rules)
    } else {
        format_rules(rules)
    }
}

pub(crate) fn format_csv(rules: &[Rule]) -> String {
    let scoped = rules.iter().any(|rule| rule.bundle_id.is_some());
    let phrases = rules.iter().any(|rule| rule.whole_phrase);
    let (header, columns) = if rules.iter().any(|rule| rule.paused) {
        (STATUS_HEADER, 5)
    } else if phrases {
        (PHRASE_HEADER, 4)
    } else if scoped {
        (SCOPED_HEADER, 3)
    } else {
        (HEADER, 2)
    };
    let mut csv = format!("{header}\n");
    for rule in rules {
        let fields = [
            rule.input.as_str(),
            &rule.output,
            rule.bundle_id.as_deref().unwrap_or_default(),
            if rule.whole_phrase {
                "whole_phrase"
            } else {
                "word"
            },
            if rule.paused { "paused" } else { "enabled" },
        ];
        for (index, field) in fields.iter().take(columns).enumerate() {
            if index > 0 {
                csv.push(',');
            }
            csv.push('"');
            for ch in field.chars() {
                if ch == '"' {
                    csv.push('"');
                }
                csv.push(ch);
            }
            csv.push('"');
        }
        csv.push('\n');
    }
    csv
}

fn csv_field(chars: &mut Peekable<Chars<'_>>) -> Option<String> {
    let mut field = String::new();
    if chars.next_if_eq(&'"').is_some() {
        loop {
            let ch = chars.next()?;
            if ch == '"' && chars.next_if_eq(&'"').is_none() {
                break;
            }
            field.push(ch);
        }
    } else {
        while let Some(ch) = chars.next_if(|ch| !matches!(ch, ',' | '\n' | '\r' | '"')) {
            field.push(ch);
        }
    }
    Some(field)
}

fn csv_record(chars: &mut Peekable<Chars<'_>>, columns: usize) -> Option<Vec<String>> {
    let mut fields = vec![csv_field(chars)?];
    while fields.len() < columns && chars.next_if_eq(&',').is_some() {
        fields.push(csv_field(chars)?);
    }
    match chars.next() {
        None | Some('\n') => {}
        Some('\r') if chars.next_if_eq(&'\n').is_some() => {}
        _ => return None,
    }
    Some(fields)
}

fn parse_csv(text: &str) -> Result<Vec<Rule>, String> {
    if text.len() > MAX_BYTES {
        return Err("词典 CSV 最多可读取 1 MiB。".into());
    }
    let mut chars = without_bom(text).chars().peekable();
    let header = csv_record(&mut chars, 5).unwrap_or_default();
    let columns = match header.join(",").as_str() {
        HEADER if header.len() == 2 => 2,
        SCOPED_HEADER if header.len() == 3 => 3,
        PHRASE_HEADER if header.len() == 4 => 4,
        STATUS_HEADER if header.len() == 5 => 5,
        _ => {
            return Err(format!(
                "词典 CSV 的标题应为 {HEADER}、{SCOPED_HEADER} 或 {PHRASE_HEADER}。"
            ));
        }
    };
    let mut rules = Vec::new();
    while chars.peek().is_some() {
        if rules.len() == RULE_LIMIT {
            return Err(format!("词典最多可保存 {RULE_LIMIT} 条规则。"));
        }
        let fields = csv_record(&mut chars, columns)
            .filter(|fields| fields.len() == columns)
            .ok_or_else(|| {
                format!(
                    "CSV 第 {} 条规则须与标题列数一致，引号使用双引号转义。",
                    rules.len() + 1
                )
            })?;
        let mut fields = fields.into_iter();
        let input = fields.next().unwrap();
        let output = fields.next().unwrap();
        let bundle_id = fields.next().filter(|id| !id.is_empty());
        let whole_phrase = match fields.next().as_deref() {
            None | Some("word") => false,
            Some("whole_phrase") => true,
            _ => {
                return Err(format!(
                    "CSV 第 {} 条规则的 match 须为 word 或 whole_phrase。",
                    rules.len() + 1
                ));
            }
        };
        let paused = match fields.next().as_deref() {
            None | Some("enabled") => false,
            Some("paused") => true,
            _ => {
                return Err(format!(
                    "CSV 第 {} 条规则的 status 须为 enabled 或 paused。",
                    rules.len() + 1
                ));
            }
        };
        rules.push(Rule {
            input,
            output,
            bundle_id,
            whole_phrase,
            paused,
        });
    }
    Dictionary::compile(&rules)?;
    Ok(rules)
}

#[cfg(test)]
mod tests;
