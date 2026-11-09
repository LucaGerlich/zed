use super::*;

impl ResultPanel {
    /// An export replaces the open cursor like any statement. The tab that owned it can no
    /// longer load more rows, so it shows as finished. The cursor is closed through its owner's
    /// connection, or through the export's own when the owner tab is gone.
    pub(super) fn supersede_cursor(&mut self, fallback: &QueryContext, cx: &mut Context<Self>) {
        let owner_id = self.cursor_owner.take();
        let owner_context = owner_id
            .and_then(|tab_id| self.tabs.iter().find(|tab| tab.id == tab_id))
            .and_then(ResultTab::query_context);
        if let Some(tab) = owner_id.and_then(|tab_id| self.tab_mut(tab_id)) {
            tab.has_more = false;
        }
        let Some(token) = self.cursor.take() else {
            return;
        };
        let QueryContext {
            session, runtime, ..
        } = owner_context.unwrap_or_else(|| fallback.clone());
        cx.spawn(async move |_this, _cx| {
            close_cursor(session, token, &runtime).await;
        })
        .detach();
    }

    /// Fetch the next page into the tab that owns the open cursor.
    pub(super) fn load_more(&mut self, cx: &mut Context<Self>) {
        if self.operation.is_some() {
            self.reject_busy(cx);
            return;
        }
        let Some(tab) = self.cursor_tab() else {
            return;
        };
        let Some(context) = tab.query_context() else {
            return;
        };
        let Some(token) = self.cursor else {
            return;
        };
        let tab_id = tab.id;
        let previous = tab.state.clone();
        if !matches!(previous, ResultState::Success { .. }) {
            return;
        }
        self.set_tab_state(tab_id, ResultState::Loading);
        self.begin_operation(&context, true, "Loading more rows...".to_string());
        cx.notify();

        let session = context.session.clone();
        let runtime = context.runtime.clone();
        cx.spawn(async move |this, cx| {
            let outcome = run_on_runtime(&runtime, async move {
                session.fetch_more(token, PAGE_SIZE).await
            })
            .await;
            this.update(cx, |panel, cx| {
                panel.finish_load_more(tab_id, previous, outcome, context, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_load_more(
        &mut self,
        tab_id: u64,
        previous: ResultState,
        outcome: Result<ExecutionOutcome, QueryError>,
        context: QueryContext,
        cx: &mut Context<Self>,
    ) {
        let cursor = cursor_after(&outcome);
        match outcome {
            Ok(ExecutionOutcome::Rows { rows, has_more, .. }) => {
                let (state, cut_short) =
                    append_to_grid(previous, rows, self.grid_row_cap, has_more);
                self.set_tab_state(tab_id, state);
                let server_has_more = has_more && !cut_short;
                if let Some(tab) = self.tab_mut(tab_id) {
                    tab.has_more = server_has_more;
                    tab.grid_truncated = cut_short;
                }
                self.cursor = if server_has_more { cursor } else { None };
                self.cursor_owner = (server_has_more && self.tab_exists(tab_id)).then_some(tab_id);
                if let Some(token) = cursor.filter(|_| cut_short && has_more) {
                    let QueryContext {
                        session, runtime, ..
                    } = context;
                    cx.spawn(async move |_this, _cx| {
                        close_cursor(session, token, &runtime).await;
                    })
                    .detach();
                }
            }
            Err(QueryError::Cancelled) => {
                // The cursor's position is unknown after a cancel, so the tab offers a re-run instead.
                self.set_tab_state(tab_id, previous);
                self.cursor_owner = None;
                self.cursor = None;
            }
            Ok(ExecutionOutcome::Command { .. }) => {
                self.cursor_owner = None;
                self.cursor = None;
                self.set_tab_state(
                    tab_id,
                    ResultState::Error(
                        "Unexpected command result while fetching rows.".to_string(),
                    ),
                );
            }
            Err(error) => {
                self.cursor_owner = None;
                self.cursor = None;
                self.set_tab_state(tab_id, ResultState::Error(format_query_error(&error)));
            }
        }
        self.end_operation(cx);
        cx.notify();
    }

    /// Drain the open cursor into the tab that owns it, up to MAX_GRID_ROWS.
    pub(super) fn load_all(&mut self, cx: &mut Context<Self>) {
        if self.operation.is_some() {
            self.reject_busy(cx);
            return;
        }
        let Some(tab) = self.cursor_tab() else {
            return;
        };
        let Some(context) = tab.query_context() else {
            return;
        };
        let tab_id = tab.id;
        let ResultState::Success {
            mut grid,
            duration_ms,
        } = tab.state.clone()
        else {
            return;
        };
        self.set_tab_state(tab_id, ResultState::Loading);
        // The tab no longer holds the rows, so this moves them out instead of copying.
        let rows = grid.take_rows();
        self.begin_operation(&context, true, "Loading all rows...".to_string());
        cx.notify();

        let Some(token) = self.cursor else {
            return;
        };
        let session = context.session.clone();
        let runtime = context.runtime.clone();
        let row_cap = self.grid_row_cap;
        cx.spawn(async move |this, cx| {
            let drained = drain_cursor(session, token, runtime, rows, row_cap).await;
            this.update(cx, |panel, cx| {
                panel.finish_load_all(tab_id, grid, duration_ms, drained, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_load_all(
        &mut self,
        tab_id: u64,
        mut grid: DataGrid,
        duration_ms: u128,
        drained: DrainedRows,
        cx: &mut Context<Self>,
    ) {
        // Draining ends with the cursor closed: the server closes it after its last page, and the
        // session aborts it on any error, cancel included.
        self.cursor_owner = None;
        self.cursor = None;
        let DrainedRows {
            rows,
            has_more,
            truncated,
            error,
        } = drained;
        let state = match error {
            Some(QueryError::Cancelled) | None => {
                grid.replace_rows(rows);
                ResultState::Success { grid, duration_ms }
            }
            Some(error) => ResultState::Error(format_query_error(&error)),
        };
        self.set_tab_state(tab_id, state);
        if let Some(tab) = self.tab_mut(tab_id) {
            tab.has_more = has_more;
            tab.grid_truncated = truncated;
        }
        self.end_operation(cx);
        cx.notify();
    }
}

/// The cursor a finished fetch leaves open. A failed statement leaves none: the session aborts
/// its cursor on failure.
pub(crate) fn cursor_after(outcome: &Result<ExecutionOutcome, QueryError>) -> Option<CursorToken> {
    match outcome {
        Ok(ExecutionOutcome::Rows { cursor, .. }) => *cursor,
        _ => None,
    }
}

pub(crate) async fn close_cursor(
    session: Arc<dyn DatabaseSession>,
    token: CursorToken,
    runtime: &Runtime,
) {
    if let Err(error) =
        run_on_runtime(runtime, async move { session.close_cursor(token).await }).await
    {
        tracing::warn!(%error, "failed to close result cursor");
    }
}

/// Drain the open cursor, starting from the rows already in the grid. Stops at `row_cap`
/// rows, closing the cursor when the server still holds rows.
async fn drain_cursor(
    session: Arc<dyn DatabaseSession>,
    token: CursorToken,
    runtime: Arc<Runtime>,
    mut rows: Vec<Vec<CellValue>>,
    row_cap: usize,
) -> DrainedRows {
    loop {
        let next_session = session.clone();
        let outcome = run_on_runtime(&runtime, async move {
            next_session.fetch_more(token, LOAD_ALL_CHUNK_SIZE).await
        })
        .await;
        match outcome {
            Ok(ExecutionOutcome::Rows {
                rows: chunk,
                has_more,
                ..
            }) => {
                rows.extend(chunk);
                if apply_row_cap(&mut rows, row_cap, has_more) {
                    if has_more {
                        close_cursor(session, token, &runtime).await;
                    }
                    return DrainedRows {
                        rows,
                        has_more: false,
                        truncated: true,
                        error: None,
                    };
                }
                if !has_more {
                    return DrainedRows {
                        rows,
                        has_more: false,
                        truncated: false,
                        error: None,
                    };
                }
            }
            Ok(ExecutionOutcome::Command { .. }) => {
                return DrainedRows {
                    rows,
                    has_more: false,
                    truncated: false,
                    error: Some(QueryError::Other {
                        message: "Unexpected command result while fetching rows.".to_string(),
                    }),
                };
            }
            Err(error) => {
                return DrainedRows {
                    rows,
                    has_more: true,
                    truncated: false,
                    error: Some(error),
                };
            }
        }
    }
}
