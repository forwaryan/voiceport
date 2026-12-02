use super::*;
use crate::{FileTranscript, file_export::ExportError};

impl Page {
    pub(super) fn refresh_subtitle_export(
        &self,
        jobs: &service::Jobs,
        operation: Option<&str>,
        can_export: bool,
    ) {
        let result = operation.and_then(|id| jobs.export_result(id));
        self.save_srt
            .setEnabled(can_export && result.is_some_and(FileTranscript::has_subtitles));
        let reason = result
            .filter(|result| !result.has_subtitles())
            .map(|result| {
                if result.subtitles.is_some() {
                    ExportError::MissingTimestamps
                } else {
                    ExportError::UnsupportedFormat
                }
            });
        self.save_srt.setToolTip(
            reason
                .map(|error| NSString::from_str(error.message()))
                .as_deref(),
        );
    }

    pub(super) fn batch_export_formats(
        &self,
        owner: &Delegate,
    ) -> Vec<(ExportFormat, &'static NSString)> {
        let mut formats = vec![
            (ExportFormat::Text, ns_string!("TXT")),
            (ExportFormat::Markdown, ns_string!("Markdown")),
        ];
        owner.with_controller(|controller| {
            if self.batch.borrow().as_ref().is_some_and(|batch| {
                batch
                    .successful_results(&controller.file_jobs)
                    .any(|(_, result)| result.has_subtitles())
            }) {
                formats.push((ExportFormat::Srt, ns_string!("SRT 字幕")));
            }
        });
        formats
    }
}

pub(super) fn batch_export_message(outcomes: &[Result<PathBuf, ExportError>]) -> String {
    let written = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
    let untimed = outcomes
        .iter()
        .filter(|outcome| {
            matches!(
                outcome,
                Err(ExportError::MissingTimestamps | ExportError::UnsupportedFormat)
            )
        })
        .count();
    let failed = outcomes.len() - written - untimed;
    let mut message = format!("已导出 {written} 项");
    if untimed != 0 {
        message.push_str(&format!("，{untimed} 项缺少有效时码"));
    }
    if failed != 0 {
        message.push_str(&format!("，{failed} 项保存失败。请检查所选目录"));
    }
    message.push('。');
    message
}
