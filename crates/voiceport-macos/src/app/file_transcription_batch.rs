use super::*;

pub(super) struct Batch {
    plan: Plan,
    rows: Vec<Row>,
    started: bool,
}

struct Row {
    path: PathBuf,
    name: String,
    state: RowState,
}

enum RowState {
    Queued,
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
}

impl Batch {
    fn successful_results<'a>(
        &'a self,
        jobs: &'a service::Jobs,
    ) -> impl Iterator<Item = (&'a std::path::Path, &'a str)> {
        self.rows.iter().filter_map(move |row| {
            let (_, text) = jobs.result(row.operation()?).ok()?;
            Some((row.path.as_path(), text?))
        })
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
            .find(|(_, row)| matches!(row.state, RowState::Queued))
        {
            let launch = self.plan.verify_source(&controller.catalog).and_then(|()| {
                controller
                    .file_jobs
                    .start_local_path(index, row.path.clone(), self.plan.clone())
            });
            row.state = match launch {
                Ok(status) => RowState::Operation(status.operation),
                Err(error) => RowState::Failed(error),
            };
            // Reserve admission for queued rows even after polling settles the active job.
            controller.file_jobs.set_batch_pending(
                self.rows
                    .iter()
                    .any(|row| matches!(row.state, RowState::Queued)),
            );
        }
    }

    pub(super) fn cancel(&mut self, jobs: &mut service::Jobs) {
        self.started = true;
        for row in &mut self.rows {
            if matches!(row.state, RowState::Queued) {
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

impl Page {
    pub(super) fn accept_batch(&self, owner: &Delegate, urls: &NSArray<NSURL>, plan: Plan) {
        if owner.ivars().quitting.get() || !self.choose.isEnabled() {
            return;
        }
        if urls.count() > MAXIMUM_LOCAL_FILES {
            set_label(
                &self.notice,
                &format!("每批最多选择 {MAXIMUM_LOCAL_FILES} 个本地音频文件。"),
            );
            return;
        }
        let Some(rows) = urls
            .iter()
            .map(|url| {
                let path = path_from_url(&url)?;
                Some(Row {
                    name: file_name(&path),
                    path,
                    state: RowState::Queued,
                })
            })
            .collect::<Option<Vec<_>>>()
        else {
            set_label(&self.notice, "请选择本地音频文件。");
            return;
        };
        self.selection.borrow_mut().take();
        self.operation.borrow_mut().take();
        self.batch_files.removeAllItems();
        for index in 1..=rows.len() {
            self.batch_files
                .addItemWithTitle(&NSString::from_str(&index.to_string()));
        }
        self.batch_files.selectItemAtIndex(0);
        self.batch.replace(Some(Batch {
            plan,
            rows,
            started: false,
        }));
        self.displayed_error.set(None);
        set_label(&self.notice, "");
        owner.with_controller(|controller| {
            controller.file_jobs.clear_page_batch();
            self.refresh(controller);
        });
    }

    fn batch_row<'a>(&self, batch: &'a Batch) -> Option<&'a Row> {
        batch
            .rows
            .get(self.batch_files.indexOfSelectedItem() as usize)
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
            let outcomes = file_export::save_batch(
                &directory,
                format,
                batch.successful_results(&controller.file_jobs),
            );
            let written = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
            let failed = outcomes.len() - written;
            let message = if failed == 0 {
                format!("已导出 {written} 项。")
            } else {
                format!("已导出 {written} 项，{failed} 项保存失败。请检查所选目录。")
            };
            set_label(&self.notice, &message);
        });
    }

    pub(super) fn refresh_batch(&self, batch: &Batch, controller: &Controller) {
        let jobs = &controller.file_jobs;
        let mut pending = false;
        let mut can_cancel = false;
        let mut cancelling = false;
        for (index, row) in batch.rows.iter().enumerate() {
            let status = row.status(jobs).map(|status| status.state);
            let label = match (&row.state, status) {
                (RowState::Queued, _) => {
                    pending |= batch.started;
                    can_cancel = true;
                    "待转写"
                }
                (_, Some(State::Working)) => {
                    pending = true;
                    can_cancel = true;
                    "转写中"
                }
                (_, Some(State::Cancelling)) => {
                    pending = true;
                    cancelling = true;
                    "取消中"
                }
                (_, Some(State::Ready)) => "已完成",
                (RowState::Cancelled, _) | (_, Some(State::Cancelled)) => "已取消",
                _ => "失败",
            };
            let title = NSString::from_str(&format!("{label} · {}. {}", index + 1, row.name));
            if let Some(item) = self.batch_files.itemAtIndex(index as isize)
                && *item.title() != *title
            {
                item.setTitle(&title);
                if self.batch_files.indexOfSelectedItem() == index as isize {
                    self.batch_files.synchronizeTitleAndSelectedItem();
                }
            }
        }
        let can_choose = !pending && self.panel.borrow().is_none();
        self.choose.setEnabled(can_choose);
        self.source
            .setEnabled(can_choose && batch.started && !controller.discovering());
        self.batch_files.setEnabled(self.panel.borrow().is_none());
        let retry = batch.rows.iter().any(|row| row.failed(jobs))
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
            .setEnabled(can_cancel && !cancelling && self.panel.borrow().is_none());
        let row = self.batch_row(batch);
        let current = row
            .and_then(Row::operation)
            .and_then(|id| jobs.result(id).ok());
        let error = row.and_then(|row| match &row.state {
            RowState::Failed(error) => Some(error),
            _ => current.and_then(|(status, _)| status.error.as_ref()),
        });
        let code = error.map(|error| error.code);
        if self.displayed_error.replace(code) != code {
            set_label(&self.notice, error.map_or("", |error| error.message));
        }
        let result = row.zip(current).and_then(|(row, (status, text))| {
            text.map(|text| (status.operation.as_str(), row.name.as_str(), text))
        });
        self.save_text.setEnabled(can_choose && result.is_some());
        self.save_markdown
            .setEnabled(can_choose && result.is_some());
        self.save_batch.setEnabled(
            can_choose && batch.started && batch.successful_results(jobs).next().is_some(),
        );
        self.show_result(result);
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
