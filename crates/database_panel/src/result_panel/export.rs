use super::*;

impl ResultPanel {
    /// Exports the active tab's statement, re-run in full, to a file chosen in the save dialog.
    pub(crate) fn export_current_tab(&mut self, format: ExportFormat, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let (Some(sql), Some(context)) = (tab.sql.clone(), tab.query_context()) else {
            self.open_error_tab(
                "Export",
                "This result has no statement to export.".to_string(),
                None,
                cx,
            );
            return;
        };
        let job = ExportJob {
            session: context.session,
            runtime: context.runtime,
            sql,
            format,
            source_table: context.source_table,
            directory: self.export_directory.clone(),
        };
        self.start_export(job, cx);
    }

    pub(crate) fn set_export_directory(&mut self, directory: PathBuf) {
        self.export_directory = directory;
    }

    /// Asks for a save path, then exports. Only read statements are exported: a write would
    /// run its side effects again.
    pub(crate) fn start_export(&mut self, job: ExportJob, cx: &mut Context<Self>) {
        if let Some(message) = export_refusal(&job.sql) {
            self.open_error_tab("Export", message.to_string(), Some(job.sql), cx);
            return;
        }
        if self.operation.is_some() {
            self.reject_busy(cx);
            return;
        }
        let suggested_name = suggested_file_name(job.source_table.as_ref(), job.format);
        let chosen = cx.prompt_for_new_path(&job.directory, Some(&suggested_name));
        cx.spawn(async move |this, cx| {
            let path = match chosen.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) => return,
                Ok(Err(error)) => {
                    this.update(cx, |panel, cx| {
                        panel.open_error_tab(
                            "Export",
                            format!("The save dialog failed: {error:#}"),
                            None,
                            cx,
                        );
                    })
                    .ok();
                    return;
                }
                Err(_) => return,
            };
            this.update(cx, |panel, cx| panel.begin_export(job, path, cx))
                .ok();
        })
        .detach();
    }

    fn begin_export(&mut self, job: ExportJob, path: PathBuf, cx: &mut Context<Self>) {
        if self.operation.is_some() {
            self.reject_busy(cx);
            return;
        }
        let path = if path.extension().is_some() {
            path
        } else {
            path.with_extension(job.format.extension())
        };
        let context = QueryContext {
            session: job.session.clone(),
            runtime: job.runtime.clone(),
            source_table: job.source_table.clone(),
            origin: QueryOrigin::User,
        };
        self.supersede_cursor(&context, cx);
        let cancel = Arc::new(AtomicBool::new(false));
        self.begin_operation(&context, true, "Exporting...".to_string());
        if let Some(operation) = self.operation.as_mut() {
            operation.export_cancel = Some(Arc::clone(&cancel));
        }
        cx.notify();

        // The progress sender moves into the export, so the progress loop ends when it finishes.
        let (progress_sender, mut progress_receiver) = futures::channel::mpsc::unbounded::<u64>();
        let request = ExportRequest {
            sql: job.sql,
            format: job.format,
            source_table: job.source_table,
            path: path.clone(),
        };
        let session = job.session;
        let runtime = job.runtime;
        cx.spawn(async move |this, cx| {
            while let Some(rows) = progress_receiver.next().await {
                this.update(cx, |panel, cx| panel.set_export_progress(rows, cx))
                    .ok();
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let outcome = match run_on_runtime(&runtime, async move {
                Ok::<_, QueryError>(export_rows(session, request, cancel, progress_sender).await)
            })
            .await
            {
                Ok(outcome) => outcome,
                Err(error) => Err(anyhow::Error::from(error)),
            };
            this.update(cx, |panel, cx| panel.finish_export(outcome, path, cx))
                .ok();
        })
        .detach();
    }

    fn set_export_progress(&mut self, rows: u64, cx: &mut Context<Self>) {
        self.set_operation_status(format!("Exported {rows} rows..."));
        cx.notify();
    }

    fn finish_export(
        &mut self,
        outcome: anyhow::Result<ExportOutcome>,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.end_operation(cx);
        match outcome {
            Ok(ExportOutcome::Written { rows }) => {
                let tab_id = self.allocate_tab_id();
                self.push_tab(ResultTab::new(
                    tab_id,
                    "Export".to_string(),
                    ResultState::Exported { rows, path },
                ));
                cx.notify();
            }
            Ok(ExportOutcome::Cancelled) => self.open_error_tab(
                "Export",
                "The export was cancelled and its partial file was deleted.".to_string(),
                None,
                cx,
            ),
            Err(error) => {
                self.open_error_tab("Export", format!("{error:#}"), None, cx);
            }
        }
    }

    /// Export the visible rows as CSV to a file in ~/Downloads.
    pub(super) fn export_csv_to_file(&mut self, _cx: &mut Context<Self>) {
        self.save_visible_rows(CopyFormat::Csv, "csv", "CSV");
    }

    /// Export the visible rows as JSON to a file in ~/Downloads.
    pub(super) fn export_json_to_file(&mut self, _cx: &mut Context<Self>) {
        self.save_visible_rows(CopyFormat::Json, "json", "JSON");
    }

    fn save_visible_rows(&mut self, format: CopyFormat, extension: &str, label: &str) {
        let outcome = match self.active_grid() {
            Some(grid) => grid.format_visible(format, &self.filter_text),
            None => return,
        };
        let content = match outcome {
            Ok(content) => content,
            Err(error) => {
                self.copy_error = Some(format!("{error:#}"));
                return;
            }
        };
        let filename = format!(
            "pgblade_export_{}.{extension}",
            chrono::Utc::now().format("%Y%m%d_%H%M%S")
        );
        let path = dirs::download_dir()
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_default())
            .join(&filename);

        match std::fs::write(&path, content) {
            Ok(_) => {
                self.copy_error = None;
                tracing::info!("Exported {label} to {}", path.display());
            }
            Err(error) => {
                self.copy_error = Some(format!("{label} export failed: {error}"));
            }
        }
    }
}
