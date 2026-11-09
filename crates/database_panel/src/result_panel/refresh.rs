use super::*;

impl ResultPanel {
    pub(super) fn start_metadata_fetch(
        &mut self,
        tab_id: u64,
        sql: String,
        sort: Option<SortSpec>,
        context: &QueryContext,
        cx: &mut Context<Self>,
    ) {
        self.set_tab_state(tab_id, ResultState::Loading);
        self.begin_operation(context, false, "Running query...".to_string());
        cx.notify();

        let session = context.session.clone();
        let runtime = context.runtime.clone();
        cx.spawn(async move |this, cx| {
            let started = std::time::Instant::now();
            let result = run_on_runtime(&runtime, async move { session.execute(&sql).await }).await;
            let elapsed = started.elapsed().as_millis();
            this.update(cx, |panel, cx| {
                panel.finish_metadata_fetch(tab_id, sort, result, elapsed, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_metadata_fetch(
        &mut self,
        tab_id: u64,
        sort: Option<SortSpec>,
        result: Result<ResultSet, QueryError>,
        elapsed_ms: u128,
        cx: &mut Context<Self>,
    ) {
        self.end_operation(cx);
        let truncated = result.as_ref().is_ok_and(|result_set| result_set.truncated);
        if let Some(tab) = self.tab_mut(tab_id) {
            tab.grid_truncated = truncated;
        }
        let state = match result {
            Ok(result_set) => ResultState::Success {
                grid: DataGrid::new(result_set.columns, result_set.rows)
                    .with_masking(self.data_masking_enabled)
                    .with_sort(sort),
                duration_ms: elapsed_ms,
            },
            Err(error) => ResultState::Error(format_query_error(&error)),
        };
        self.set_tab_state(tab_id, state);
        cx.notify();
    }

    /// Re-execute the query that produced the current tab's results.
    pub(super) fn refresh_current_tab(&mut self, cx: &mut Context<Self>) {
        if self.operation.is_some() {
            self.reject_busy(cx);
            return;
        }
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let Some(sql) = tab.sql.clone() else {
            return;
        };
        let Some(context) = tab.query_context() else {
            return;
        };
        let tab_id = tab.id;
        let sort = match &tab.state {
            ResultState::Success { grid, .. } => grid.sort_spec(),
            _ => None,
        };
        self.filter_text.clear();
        match context.origin {
            QueryOrigin::Metadata => self.start_metadata_fetch(tab_id, sql, sort, &context, cx),
            QueryOrigin::User => self.start_user_refresh(tab_id, sql, &context, cx),
        }
    }

    fn start_user_refresh(
        &mut self,
        tab_id: u64,
        sql: String,
        context: &QueryContext,
        cx: &mut Context<Self>,
    ) {
        // Re-running a write would repeat its side effects, so only reads are refreshed.
        if classify_sql(&sql) != QueryClassification::Read {
            self.set_tab_state(
                tab_id,
                ResultState::Output("Re-run this statement from the editor".to_string()),
            );
            cx.notify();
            return;
        }
        // Executing a statement on the user connection replaces any open cursor.
        self.cursor_owner = None;
        self.cursor = None;
        self.set_tab_state(tab_id, ResultState::Loading);
        self.begin_operation(context, true, "Refreshing...".to_string());
        cx.notify();

        let session = context.session.clone();
        let runtime = context.runtime.clone();
        cx.spawn(async move |this, cx| {
            let started = std::time::Instant::now();
            let outcome = run_on_runtime(&runtime, async move {
                session.execute_user(&sql, PAGE_SIZE).await
            })
            .await;
            let elapsed = started.elapsed().as_millis();
            this.update(cx, |panel, cx| {
                panel.finish_refresh(tab_id, outcome, elapsed, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_refresh(
        &mut self,
        tab_id: u64,
        outcome: Result<ExecutionOutcome, QueryError>,
        elapsed_ms: u128,
        cx: &mut Context<Self>,
    ) {
        self.cursor_owner = None;
        // Only a successful page can leave a cursor open: every error, cancel included, makes the
        // session abort its cursor.
        self.cursor = cursor_after(&outcome);
        let state = match outcome {
            Ok(ExecutionOutcome::Rows {
                columns,
                rows,
                has_more,
                truncated,
                ..
            }) => {
                if has_more && self.tab_exists(tab_id) {
                    self.cursor_owner = Some(tab_id);
                }
                if let Some(tab) = self.tab_mut(tab_id) {
                    tab.has_more = has_more;
                    tab.grid_truncated = truncated;
                }
                ResultState::Success {
                    grid: DataGrid::new(columns, rows).with_masking(self.data_masking_enabled),
                    duration_ms: elapsed_ms,
                }
            }
            Ok(ExecutionOutcome::Command { rows_affected }) => {
                ResultState::Output(command_summary(rows_affected))
            }
            Err(error) => ResultState::Error(format_query_error(&error)),
        };
        self.end_operation(cx);
        self.set_tab_state(tab_id, state);
        cx.notify();
    }
}
