use super::*;
use voiceport_control::trace::TraceId;

pub(super) struct Batch {
    id: TraceId,
    retry_revision: RefCell<Option<RetryRevision>>,
    plan: Plan,
    rows: Vec<Row>,
    started: bool,
}

struct RetryRevision {
    id: TraceId,
    rows: Vec<usize>,
}

struct RetryPreview {
    revision: TraceId,
    settled: bool,
    inputs: Vec<(usize, Input)>,
}

struct Row {
    path: PathBuf,
    name: String,
    state: RowState,
}

enum RowState {
    Queued,
    Retry(Input),
    Operation(String),
    Failed(service::Error),
    Cancelled,
}

impl Row {
    fn operation(&self) -> Option<&str> {
        match &self.state {
            RowState::Operation(id) => Some(id),
            _ => None,
        }
    }

    fn status<'a>(&self, jobs: &'a service::Jobs) -> Option<&'a service::Status> {
        self.operation().and_then(|id| jobs.status(id).ok())
    }

    fn failed(&self, jobs: &service::Jobs) -> bool {
        matches!(self.state, RowState::Failed(_))
            || self
                .status(jobs)
                .is_some_and(|status| status.state == State::Failed)
    }

    fn display_state(&self, jobs: &service::Jobs) -> Option<State> {
        match self.state {
            RowState::Queued | RowState::Retry(_) => None,
            RowState::Operation(_) => Some(self.status(jobs).map_or(State::Failed, |s| s.state)),
            RowState::Failed(_) => Some(State::Failed),
            RowState::Cancelled => Some(State::Cancelled),
        }
    }
}

fn state_label(state: Option<State>) -> &'static str {
    match state {
        None => "待转写",
        Some(State::Working) => "转写中",
        Some(State::Cancelling) => "取消中",
        Some(State::Ready) => "已完成",
        Some(State::Failed) => "失败",
        Some(State::Cancelled) => "已取消",
    }
}

impl Batch {
    fn new(paths: Vec<PathBuf>, plan: Plan) -> Self {
        let rows = paths
            .into_iter()
            .map(|path| Row {
                name: file_name(&path),
                path,
                state: RowState::Queued,
            })
            .collect();
        Self {
            id: TraceId::new_v4(),
            retry_revision: RefCell::new(None),
            plan,
            rows,
            started: false,
        }
    }

    fn operations(&self) -> impl Iterator<Item = (&str, &std::path::Path)> {
        self.rows
            .iter()
            .filter_map(|row| Some((row.operation()?, row.path.as_path())))
    }

    pub(super) fn owns_job(&self, id: &str) -> bool {
        self.rows.iter().any(|row| row.operation() == Some(id))
    }

    fn retry_input(row: &Row, jobs: &service::Jobs) -> Option<Input> {
        let status = row.status(jobs)?;
        if status.state != State::Failed {
            return None;
        }
        let input = jobs.batch_retry_input(&status.operation)?;
        input.verify_path(&row.path).ok()?;
        Some(input)
    }

    fn settled(&self, jobs: &service::Jobs) -> bool {
        self.started
            && self.rows.iter().all(|row| {
                matches!(
                    row.display_state(jobs),
                    Some(State::Ready | State::Failed | State::Cancelled)
                )
            })
    }

    fn retry_preview(&self, jobs: &service::Jobs) -> RetryPreview {
        let settled = self.settled(jobs);
        let inputs: Vec<_> = if settled {
            self.rows
                .iter()
                .enumerate()
                .filter_map(|(index, row)| Self::retry_input(row, jobs).map(|input| (index, input)))
                .collect()
        } else {
            Vec::new()
        };
        // The batch plan and each failed row's receipt stay pinned until start or
        // cancel clears the revision. A filesystem change can alter eligibility
        // independently, so a changed set gets a fresh ID even on a read.
        let eligible = || inputs.iter().map(|(index, _)| *index);
        let mut current = self.retry_revision.borrow_mut();
        let revision = match current.as_ref() {
            Some(previous) if previous.rows.iter().copied().eq(eligible()) => previous.id,
            _ => {
                let id = TraceId::new_v4();
                *current = Some(RetryRevision {
                    id,
                    rows: eligible().collect(),
                });
                id
            }
        };
        RetryPreview {
            revision,
            settled,
            inputs,
        }
    }

    pub(super) fn job_snapshot(&self, jobs: &service::Jobs) -> serde_json::Value {
        self.snapshot_with_preview(jobs, &self.retry_preview(jobs))
    }

    fn snapshot_with_preview(
        &self,
        jobs: &service::Jobs,
        preview: &RetryPreview,
    ) -> serde_json::Value {
        use serde_json::json;
        let rows = self
            .rows
            .iter()
            .enumerate()
            .map(|(row, entry)| {
                let state = entry.display_state(jobs);
                let error = match &entry.state {
                    RowState::Failed(error) => Some(error.code),
                    _ => None,
                };
                json!({"row": row, "state": state, "status": entry.status(jobs), "error": error,
                    "retry_possible": preview.inputs.iter().any(|(index, _)| *index == row)})
            })
            .collect::<Vec<_>>();
        json!({"kind": "batch", "batch": self.id, "revision": preview.revision, "started": self.started,
            "settled": preview.settled, "target": self.plan.target, "rows": rows, "next": "app open files"})
    }

    pub(super) fn successful_results<'a>(
        &'a self,
        jobs: &'a service::Jobs,
    ) -> impl Iterator<Item = &'a crate::FileTranscript> {
        self.operations()
            .filter_map(|(operation, _)| jobs.export_result(operation))
    }

    pub(super) fn start(&mut self, controller: &mut Controller) {
        if controller.busy() {
            return;
        }
        if self.started {
            for row in &mut self.rows {
                if row.failed(&controller.file_jobs) {
                    row.state = RowState::Queued;
                }
            }
        }
        self.started = true;
        self.retry_revision.take();
        self.advance(controller);
    }

    pub(super) fn advance(&mut self, controller: &mut Controller) {
        if !self.started || controller.file_jobs.has_active() {
            return;
        }
        if let Some((index, row)) = self
            .rows
            .iter_mut()
            .enumerate()
            .find(|(_, row)| matches!(row.state, RowState::Queued | RowState::Retry(_)))
        {
            let launch =
                self.plan.verify_source(&controller.catalog).and_then(
                    |()| match std::mem::replace(&mut row.state, RowState::Queued) {
                        RowState::Retry(input) => controller.file_jobs.retry_local_path(
                            index,
                            row.path.clone(),
                            input,
                            self.plan.clone(),
                        ),
                        _ => controller.file_jobs.start_local_path(
                            index,
                            row.path.clone(),
                            self.plan.clone(),
                        ),
                    },
                );
            row.state = match launch {
                Ok(status) => RowState::Operation(status.operation),
                Err(error) => RowState::Failed(error),
            };
            // Reserve admission for queued rows even after polling settles the active job.
            controller.file_jobs.set_batch_pending(
                self.rows
                    .iter()
                    .any(|row| matches!(row.state, RowState::Queued | RowState::Retry(_))),
            );
        }
    }

    pub(super) fn cancel(&mut self, jobs: &mut service::Jobs) {
        self.started = true;
        self.retry_revision.take();
        for row in &mut self.rows {
            if matches!(row.state, RowState::Queued | RowState::Retry(_)) {
                row.state = RowState::Cancelled;
            } else if let Some(status) = row.status(jobs)
                && status.state == State::Working
            {
                let id = status.operation.clone();
                let _ = jobs.cancel(&id);
            }
        }
        jobs.set_batch_pending(false);
    }
}

#[cfg(test)]
#[test]
fn gguf_batch_keeps_load_failure_for_next_row_retry_and_prepared_file() {
    use std::time::{Duration, Instant};
    let fixture = crate::local_runtime::gguf::fixture::Fixture::new();
    let mut c = Controller::new();
    let entry = fixture.entry();
    let id = entry.id.clone();
    c.catalog.entries.push(entry);
    let plan = Plan::resolve(&c.catalog, &id, "en").unwrap();
    let paths = ["one.wav", "two.wav"].map(|name| {
        let path = fixture.root.path().join(name);
        std::fs::write(&path, crate::plugin_runtime::sample()).unwrap();
        path
    });
    let prepared = Input::open(&paths[0]).unwrap();
    let mut batch = Batch::new(paths.into(), plan.clone());
    c.file_jobs.simulate_gguf_open_failure();
    batch.start(&mut c);
    assert!(batch.rows[0].operation().is_some());
    let deadline = Instant::now() + Duration::from_secs(5);
    while c.file_jobs.has_active() {
        c.file_jobs.poll();
        assert!(Instant::now() < deadline, "first file did not settle");
        std::thread::sleep(Duration::from_millis(2));
    }
    let first = batch.rows[0].status(&c.file_jobs).unwrap();
    assert_eq!(first.state, State::Failed);
    let error = first.error.as_ref().unwrap().clone();
    assert_eq!(error.code, "source_unavailable");
    assert!(error.message.contains("GGUF") && error.message.contains("识别会话"));
    let check = |row: &Row| {
        let RowState::Failed(failure) = &row.state else {
            panic!("expected preflight failure")
        };
        assert_eq!((failure.code, failure.message), (error.code, error.message));
    };
    batch.advance(&mut c);
    check(&batch.rows[1]);
    assert!(!c.file_jobs.busy());
    let single = c
        .start_prepared_file(prepared, plan.clone(), false)
        .unwrap_err();
    assert_eq!((single.code, single.message), (error.code, error.message));
    // Even after background discovery omits this unselected source, the batch
    // still knows which local model failed. No new worker should start.
    let mut entry = c.catalog.entries.pop().unwrap();
    batch.start(&mut c);
    check(&batch.rows[0]);
    batch.advance(&mut c);
    check(&batch.rows[1]);
    assert!(!c.file_jobs.busy());
    assert_eq!(batch.successful_results(&c.file_jobs).count(), 0);
    entry.source = Ok(crate::local_models::SessionSource::ChatGpt);
    c.catalog.entries.push(entry);
    assert_eq!(
        plan.verify_source(&c.catalog).unwrap_err().code,
        "source_changed"
    );
    assert!(!c.file_jobs.has_active());
}

impl Page {
    pub(in crate::app) fn retry_cli_batch(
        &self,
        c: &mut Controller,
        id: TraceId,
        revision: TraceId,
        confirm: bool,
        locked: bool,
    ) -> voiceport_control::Response {
        use serde_json::json;
        use voiceport_control::Response;
        let mut slot = self.batch.borrow_mut();
        let Some(batch) = slot.as_mut().filter(|batch| batch.id == id) else {
            return Response::error("not_found", "The GUI batch is no longer selected.");
        };
        let preview = batch.retry_preview(&c.file_jobs);
        let refusal = |code, message| {
            let mut response = Response::error(code, message);
            response.data = json!({"files": batch.snapshot_with_preview(&c.file_jobs, &preview)});
            response
        };
        if preview.revision != revision {
            return refusal(
                "not_found",
                "The batch revision changed. Review the current rows before confirming again.",
            );
        }
        if locked || c.busy() || !preview.settled {
            return refusal("busy", "Only an idle, settled GUI batch may be retried.");
        }
        if batch.plan.target.destination != service::Destination::OnDevice
            || self.plan.borrow().as_ref() != Some(&batch.plan)
            || picker::selected_id(&self.source).as_deref()
                != Some(batch.plan.target.source.as_str())
        {
            return refusal(
                "unsupported",
                "Select the batch's original local source in the App before retrying.",
            );
        }
        if let Err(error) = batch.plan.verify_source(&c.catalog) {
            return refusal(error.code, error.message);
        }
        if preview.inputs.is_empty() {
            return refusal(
                "unsupported",
                "No failed row has a retained original file. Review the batch in the App.",
            );
        }
        if !confirm {
            return refusal(
                "confirmation_required",
                "Review the eligible rows and confirm with --confirm.",
            );
        }
        let indices: Vec<_> = preview.inputs.iter().map(|(index, _)| *index).collect();
        for (index, input) in preview.inputs {
            batch.rows[index].state = RowState::Retry(input);
        }
        batch.retry_revision.take();
        // Use the GUI queue, admission and worker; do not claim a CLI file job.
        batch.advance(c);
        let response = Response::ok(
            json!({"retry_of_revision": revision, "retried_rows": indices,
            "files": batch.job_snapshot(&c.file_jobs)}),
        );
        drop(slot);
        self.refresh(c);
        response
    }

    pub(super) fn accept_batch(&self, owner: &Delegate, paths: Vec<PathBuf>, plan: Plan) {
        let batch = Batch::new(paths, plan);
        self.selection.borrow_mut().take();
        self.operation.borrow_mut().take();
        self.queue
            .replace_files(batch.rows.iter().map(|row| row.name.clone()));
        self.batch.replace(Some(batch));
        self.displayed_result.borrow_mut().take();
        self.displayed_error.set(None);
        self.file_label.setToolTip(None);
        set_label(&self.notice, "");
        owner.with_controller(|controller| {
            controller.file_jobs.clear_page_batch();
            self.refresh(controller);
        });
    }

    fn batch_row<'a>(&self, batch: &'a Batch) -> Option<&'a Row> {
        batch.rows.get(self.queue.selectedRow() as usize)
    }

    pub(super) fn export_operation(&self) -> Option<String> {
        if let Some(batch) = self.batch.borrow().as_ref() {
            return self.batch_row(batch)?.operation().map(str::to_owned);
        }
        self.operation.borrow().as_ref().map(|job| job.id.clone())
    }

    pub(super) fn finish_batch_export(
        &self,
        owner: &Delegate,
        url: Option<&NSURL>,
        format: ExportFormat,
    ) {
        let Some(directory) = url.and_then(path_from_url) else {
            set_label(&self.notice, "请选择本地保存目录。");
            return;
        };
        owner.with_controller(|controller| {
            let batch = self.batch.borrow();
            let Some(batch) = batch.as_ref() else { return };
            let outcomes =
                controller
                    .file_jobs
                    .export_batch(&directory, format, batch.operations());
            set_label(&self.notice, &export::batch_export_message(&outcomes));
        });
    }

    pub(super) fn refresh_batch(&self, batch: &Batch, controller: &Controller) {
        let jobs = &controller.file_jobs;
        let mut completed = 0;
        let mut failed = 0;
        let mut cancelled = 0;
        let mut cancelling = false;
        self.queue.update_statuses(batch.rows.iter().map(|row| {
            let state = row.display_state(jobs);
            match state {
                Some(State::Ready) => completed += 1,
                Some(State::Failed) => failed += 1,
                Some(State::Cancelled) => cancelled += 1,
                Some(State::Cancelling) => cancelling = true,
                _ => {}
            }
            state_label(state)
        }));
        let remaining = batch.rows.len() - completed - failed - cancelled;
        let mut summary = format!("已完成 {completed} · 失败 {failed} · 剩余 {remaining}");
        if cancelled > 0 {
            summary.push_str(&format!(" · 已取消 {cancelled}"));
        }
        set_label(&self.file_label, &summary);
        let pending = batch.started && remaining > 0;
        let can_choose = !pending && self.panel.borrow().is_none();
        self.choose.setEnabled(can_choose);
        self.source
            .setEnabled(can_choose && batch.started && !controller.discovering());
        let retry = failed > 0
            && self
                .plan
                .borrow()
                .as_ref()
                .is_some_and(|plan| plan.target == batch.plan.target);
        self.start
            .setEnabled(can_choose && !controller.busy() && (!batch.started || retry));
        let start_title = if batch.started {
            ns_string!("只重试失败")
        } else {
            ns_string!("开始转写")
        };
        if *self.start.title() != *start_title {
            self.start.setTitle(start_title);
        }
        if *self.cancel.title() != *ns_string!("取消批次") {
            self.cancel.setTitle(ns_string!("取消批次"));
        }
        self.cancel
            .setEnabled(remaining > 0 && !cancelling && self.panel.borrow().is_none());
        let row = self.batch_row(batch);
        let current = row
            .and_then(Row::operation)
            .and_then(|id| jobs.result(id).ok());
        let result =
            current.and_then(|(status, text)| text.map(|text| (status.operation.as_str(), text)));
        if let Some(row) = row {
            if let Some((id, text)) = result {
                self.show_result(Some((id, &row.name, text)));
            } else {
                let error = match &row.state {
                    RowState::Failed(error) => Some(error),
                    _ => current.and_then(|(status, _)| status.error.as_ref()),
                };
                let label = state_label(row.display_state(jobs));
                let detail = error.map_or(label, |error| error.message);
                // A retry can fail before launch with a different diagnosis.
                let key = format!("{}:{detail}", self.queue.selectedRow());
                self.show_result(Some((&key, &row.name, detail)));
            }
        } else {
            self.show_result(None);
        }
        let can_export_result = can_choose && result.is_some();
        self.save_text.setEnabled(can_export_result);
        self.save_markdown.setEnabled(can_export_result);
        self.refresh_subtitle_export(jobs, result.map(|(id, _)| id), can_choose);
        self.save_batch.setEnabled(
            can_choose && batch.started && batch.successful_results(jobs).next().is_some(),
        );
        set_label(
            &self.activity,
            if cancelling {
                "正在取消…"
            } else if pending {
                "正在转写…"
            } else if batch.started {
                "批次已结束"
            } else {
                "待转写"
            },
        );
    }
}
