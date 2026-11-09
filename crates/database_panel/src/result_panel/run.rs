use super::*;

impl ResultPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let table_interaction = cx.new(|cx| TableInteractionState::new(cx));
        Self {
            focus_handle: cx.focus_handle(),
            active: false,
            tabs: Vec::new(),
            active_tab: 0,
            grid_row_cap: MAX_GRID_ROWS,
            table_interaction,
            filter_text: String::new(),
            data_masking_enabled: false,
            tab_id_counter: 0,
            cursor_owner: None,
            cursor: None,
            operation: None,
            copy_error: None,
            export_directory: default_export_directory(None),
            error_highlight: None,
        }
    }

    /// Execute a SQL query using the given session and display results in a new tab.
    pub fn execute_query(
        &mut self,
        sql: String,
        session: Arc<dyn DatabaseSession>,
        runtime: Arc<Runtime>,
        cx: &mut Context<Self>,
    ) {
        self.execute_query_with_source(sql, session, runtime, None, cx);
    }

    /// Execute one statement on the user connection with an optional source table for inline editing.
    pub fn execute_query_with_source(
        &mut self,
        sql: String,
        session: Arc<dyn DatabaseSession>,
        runtime: Arc<Runtime>,
        source_table: Option<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        self.run_statements(vec![sql], session, runtime, source_table, cx);
    }

    /// Run statements one after another on the user connection, stopping at the first failure.
    pub fn run_statements(
        &mut self,
        statements: Vec<String>,
        session: Arc<dyn DatabaseSession>,
        runtime: Arc<Runtime>,
        source_table: Option<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        let statements = statements
            .into_iter()
            .map(|text| StatementToRun {
                text,
                buffer_range: None,
            })
            .collect();
        self.start_script(statements, None, session, runtime, source_table, cx);
    }

    pub(crate) fn run_editor_statements(
        &mut self,
        statements: Vec<StatementToRun>,
        editor_run: EditorRun,
        session: Arc<dyn DatabaseSession>,
        runtime: Arc<Runtime>,
        cx: &mut Context<Self>,
    ) {
        self.start_script(statements, Some(editor_run), session, runtime, None, cx);
    }

    fn start_script(
        &mut self,
        statements: Vec<StatementToRun>,
        editor_run: Option<EditorRun>,
        session: Arc<dyn DatabaseSession>,
        runtime: Arc<Runtime>,
        source_table: Option<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        if statements.is_empty() {
            return;
        }
        if self.operation.is_some() {
            self.reject_busy(cx);
            return;
        }
        self.dismiss_error_highlight(cx);
        let context = QueryContext {
            session,
            runtime,
            source_table,
            origin: QueryOrigin::User,
        };
        let total = statements.len();
        self.reset_view();
        self.begin_operation(&context, true, format!("Running statement 1 of {total}"));
        cx.notify();

        let script = Script {
            statements,
            context,
            editor_run,
        };
        cx.spawn(async move |this, cx| {
            run_script(this, cx, script).await;
        })
        .detach();
    }

    /// Run a catalog or admin query on the metadata connection and show it in a new tab.
    pub fn run_metadata_query(
        &mut self,
        sql: String,
        label: Option<String>,
        session: Arc<dyn DatabaseSession>,
        runtime: Arc<Runtime>,
        cx: &mut Context<Self>,
    ) {
        if self.operation.is_some() {
            self.reject_busy(cx);
            return;
        }
        let label = label.unwrap_or_else(|| Self::smart_label(&sql));
        let context = QueryContext {
            session,
            runtime,
            source_table: None,
            origin: QueryOrigin::Metadata,
        };
        self.reset_view();
        let tab_id = self.allocate_tab_id();
        let tab =
            ResultTab::new(tab_id, label, ResultState::Loading).with_query(sql.clone(), &context);
        self.push_tab(tab);
        cx.notify();
        self.start_metadata_fetch(tab_id, sql, None, &context, cx);
    }

    /// Request cancellation of the running user-connection statement, if any.
    pub fn cancel_active(&mut self, cx: &mut Context<Self>) {
        let Some(operation) = self.operation.as_mut() else {
            return;
        };
        if !operation.cancellable {
            return;
        }
        operation.cancel_requested = true;
        if let Some(export_cancel) = &operation.export_cancel {
            export_cancel.store(true, Ordering::SeqCst);
        }
        let session = operation.session.clone();
        let runtime = operation.runtime.clone();
        cx.spawn(async move |_this, _cx| {
            if let Err(error) =
                run_on_runtime(&runtime, async move { session.cancel().await }).await
            {
                tracing::warn!(%error, "failed to cancel the running query");
            }
        })
        .detach();
    }

    /// Display pre-built result data directly without executing a query.
    pub fn show_results(
        &mut self,
        columns: Vec<ColumnMeta>,
        rows: Vec<Vec<CellValue>>,
        cx: &mut Context<Self>,
    ) {
        self.reset_view();
        let tab_id = self.allocate_tab_id();
        let state = ResultState::Success {
            grid: DataGrid::new(columns, rows).with_masking(self.data_masking_enabled),
            duration_ms: 0,
        };
        self.push_tab(ResultTab::new(tab_id, "Results".to_string(), state));
        cx.notify();
    }

    /// True while a statement runs or the user connection may still hold a cursor this panel
    /// opened. Another statement on the user connection would replace that cursor.
    pub(super) fn cancel_requested(&self) -> bool {
        self.operation
            .as_ref()
            .is_some_and(|operation| operation.cancel_requested)
    }

    pub(crate) fn is_busy_or_owns_cursor(&self) -> bool {
        self.operation.is_some() || self.cursor.is_some()
    }

    /// Display DDL text in the result panel.
    pub fn show_ddl(&mut self, ddl: String, cx: &mut Context<Self>) {
        self.reset_view();
        let tab_id = self.allocate_tab_id();
        self.push_tab(ResultTab::new(
            tab_id,
            "DDL".to_string(),
            ResultState::Ddl(ddl),
        ));
        cx.notify();
    }
}

impl ScriptLog {
    fn record_success(&mut self, statement: &str) {
        if is_schema_changing(statement) {
            self.schema_changed = true;
        }
    }
}

async fn run_script(this: WeakEntity<ResultPanel>, cx: &mut AsyncApp, script: Script) {
    let total = script.statements.len();
    let mut log = ScriptLog::default();
    for (index, script_statement) in script.statements.iter().enumerate() {
        let number = index + 1;
        let statement = &script_statement.text;
        let may_continue = this
            .update(cx, |panel, cx| panel.begin_statement(number, total, cx))
            .unwrap_or(false);
        if !may_continue {
            break;
        }

        let started = std::time::Instant::now();
        let session = script.context.session.clone();
        let sql = statement.clone();
        let outcome = run_on_runtime(&script.context.runtime, async move {
            session.execute_user(&sql, PAGE_SIZE).await
        })
        .await;
        let elapsed = started.elapsed().as_millis();

        match outcome {
            Ok(ExecutionOutcome::Rows {
                columns,
                rows,
                has_more,
                cursor,
                truncated,
            }) => {
                log.lines.push(output_line(
                    number,
                    statement,
                    &format!("{} rows", rows.len()),
                    elapsed,
                ));
                log.record_success(statement);
                let label = ResultPanel::smart_label(statement);
                let grid = DataGrid::new(columns, rows);
                let context = script.context.clone();
                let sql = statement.clone();
                this.update(cx, move |panel, _cx| {
                    let state = ResultState::Success {
                        grid: grid.with_masking(panel.data_masking_enabled),
                        duration_ms: elapsed,
                    };
                    let tab_id = panel.allocate_tab_id();
                    let mut tab = ResultTab::new(tab_id, label, state).with_query(sql, &context);
                    tab.has_more = has_more;
                    tab.cursor = cursor;
                    tab.grid_truncated = truncated;
                    panel.open_rows_tab(tab);
                })
                .ok();
            }
            Ok(ExecutionOutcome::Command { rows_affected }) => {
                log.ran_command = true;
                log.record_success(statement);
                log.lines.push(output_line(
                    number,
                    statement,
                    &command_summary(rows_affected),
                    elapsed,
                ));
            }
            Err(error) => {
                log.lines
                    .push(output_line(number, statement, "ERROR", elapsed));
                let message = format!(
                    "Statement {number} of {total} failed\n\n{}",
                    format_query_error(&error)
                );
                let sql = statement.clone();
                let failed = script_statement.clone();
                let editor_run = script.editor_run.clone();
                this.update(cx, move |panel, cx| {
                    let tab_id = panel.add_error_tab("Error", message, Some(sql), cx);
                    panel.show_error_position(tab_id, editor_run.as_ref(), &failed, &error, cx);
                })
                .ok();
                break;
            }
        }
    }
    let session = script.context.session.clone();
    this.update(cx, |panel, cx| panel.finish_script(log, total, session, cx))
        .ok();
}
/// Await a session future on the tokio runtime, turning a join failure into a query error.
#[cfg(not(test))]
pub(crate) async fn run_on_runtime<T, Fut>(runtime: &Runtime, future: Fut) -> Result<T, QueryError>
where
    T: Send + 'static,
    Fut: Future<Output = Result<T, QueryError>> + Send + 'static,
{
    match runtime.spawn(future).await {
        Ok(result) => result,
        Err(join_error) => Err(QueryError::Other {
            message: format!("runtime error: {join_error}"),
        }),
    }
}

/// The gpui test scheduler rejects activity on tokio worker threads, so tests await the
/// session future inline. The fake sessions in the tests never block.
#[cfg(test)]
pub(crate) async fn run_on_runtime<T, Fut>(_runtime: &Runtime, future: Fut) -> Result<T, QueryError>
where
    T: Send + 'static,
    Fut: Future<Output = Result<T, QueryError>> + Send + 'static,
{
    future.await
}
const SCHEMA_CHANGING_KEYWORDS: [&str; 7] = [
    "CREATE", "ALTER", "DROP", "TRUNCATE", "COMMENT", "GRANT", "REVOKE",
];

fn is_schema_changing(statement: &str) -> bool {
    leading_keyword(statement)
        .is_some_and(|keyword| SCHEMA_CHANGING_KEYWORDS.contains(&keyword.as_str()))
}

/// Cuts `rows` down to `row_cap`. Returns true when the grid is cut short: rows were dropped,
/// or the server still holds rows that would not fit.
pub(super) fn apply_row_cap(
    rows: &mut Vec<Vec<CellValue>>,
    row_cap: usize,
    has_more: bool,
) -> bool {
    let cut_short = rows.len() > row_cap || (has_more && rows.len() == row_cap);
    rows.truncate(row_cap);
    cut_short
}

/// Appends a fetched page to the grid without exceeding `row_cap`. Returns the new state and
/// whether the grid was cut short.
pub(super) fn append_to_grid(
    previous: ResultState,
    mut rows: Vec<Vec<CellValue>>,
    row_cap: usize,
    has_more: bool,
) -> (ResultState, bool) {
    match previous {
        ResultState::Success {
            mut grid,
            duration_ms,
        } => {
            let room = row_cap.saturating_sub(grid.row_count());
            let cut_short = apply_row_cap(&mut rows, room, has_more);
            // The caller cleared the tab's own handle, so the append happens in place.
            grid.append_rows(rows);
            (ResultState::Success { grid, duration_ms }, cut_short)
        }
        other => (other, false),
    }
}

pub(super) fn command_summary(rows_affected: Option<u64>) -> String {
    match rows_affected {
        Some(count) => format!("{count} rows affected"),
        None => "OK".to_string(),
    }
}

fn output_line(number: usize, statement: &str, outcome: &str, elapsed_ms: u128) -> String {
    format!(
        "{number:>3}  {}  {outcome}  {elapsed_ms} ms",
        statement_preview(statement)
    )
}

/// The statement collapsed onto one line and cut to STATEMENT_PREVIEW_CHARS.
fn statement_preview(statement: &str) -> String {
    let collapsed = statement.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= STATEMENT_PREVIEW_CHARS {
        return collapsed;
    }
    let preview: String = collapsed.chars().take(STATEMENT_PREVIEW_CHARS).collect();
    format!("{preview}...")
}
