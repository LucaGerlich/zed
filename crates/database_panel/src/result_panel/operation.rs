use super::*;

impl ResultPanel {
    /// Ends the running operation. When no live tab owns the user cursor, the cursor is
    /// closed so no driver transaction is left open. Closing an idle cursor is a no-op.
    pub(super) fn end_operation(&mut self, cx: &mut Context<Self>) {
        let Some(operation) = self.operation.take() else {
            return;
        };
        let owner_alive = self
            .cursor_owner
            .is_some_and(|tab_id| self.tab_exists(tab_id));
        if owner_alive {
            return;
        }
        self.cursor_owner = None;
        let cursor = self.cursor.take();
        let ActiveOperation {
            session,
            runtime,
            cancellable,
            ..
        } = operation;
        let Some(token) = cursor.filter(|_| cancellable) else {
            return;
        };
        cx.spawn(async move |_this, _cx| {
            close_cursor(session, token, &runtime).await;
        })
        .detach();
    }

    pub(super) fn begin_operation(
        &mut self,
        context: &QueryContext,
        cancellable: bool,
        status: String,
    ) {
        self.operation = Some(ActiveOperation {
            session: context.session.clone(),
            runtime: context.runtime.clone(),
            cancellable,
            cancel_requested: false,
            export_cancel: None,
            status,
        });
    }

    pub(super) fn set_operation_status(&mut self, status: String) {
        if let Some(operation) = self.operation.as_mut() {
            operation.status = status;
        }
    }

    /// Called before each script statement: the statement's execute closes any previous cursor.
    /// Returns false when cancellation was requested, after recording a Cancelled tab.
    pub(super) fn begin_statement(
        &mut self,
        number: usize,
        total: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        self.cursor_owner = None;
        if self
            .operation
            .as_ref()
            .is_some_and(|op| op.cancel_requested)
        {
            // The cursor from the previous statement stays flagged open so end_operation closes it.
            self.open_error_tab(
                "Cancelled",
                format!("Script cancelled before statement {number} of {total}. Later statements did not run."),
                None,
                cx,
            );
            return false;
        }
        // The statement about to run replaces any cursor from the previous one.
        self.cursor = None;
        self.set_operation_status(format!("Running statement {number} of {total}"));
        cx.notify();
        true
    }

    pub(super) fn reject_busy(&mut self, cx: &mut Context<Self>) {
        self.open_error_tab(
            "Busy",
            "Another query is still running. Cancel it before starting a new one.".to_string(),
            None,
            cx,
        );
    }

    pub(super) fn open_rows_tab(&mut self, tab: ResultTab) {
        if tab.has_more {
            self.cursor_owner = Some(tab.id);
            self.cursor = tab.cursor;
        }
        self.push_tab(tab);
    }

    pub(super) fn finish_script(
        &mut self,
        log: ScriptLog,
        total: usize,
        session: Arc<dyn DatabaseSession>,
        cx: &mut Context<Self>,
    ) {
        self.end_operation(cx);
        if log.ran_command || total > 1 {
            self.show_script_output(log.lines.join("\n"));
        }
        if log.schema_changed {
            cx.emit(ResultPanelEvent::SchemaChanged(session));
        }
        cx.notify();
    }

    /// Shows the script log in the single Output tab, reusing it when a previous run created it.
    fn show_script_output(&mut self, output: String) {
        let state = ResultState::Output(output);
        match self
            .tabs
            .iter()
            .position(|tab| tab.label == OUTPUT_TAB_LABEL)
        {
            Some(index) => {
                let tab_id = self.tabs[index].id;
                self.set_tab_state(tab_id, state);
                self.activate_tab(index);
            }
            None => {
                let tab_id = self.allocate_tab_id();
                self.push_tab(ResultTab::new(tab_id, OUTPUT_TAB_LABEL.to_string(), state));
            }
        }
    }

    /// Close a tab's cursor on the user connection when that tab owns it.
    pub(super) fn release_cursor_of(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        if self.cursor_owner != Some(tab_id) {
            return;
        }
        self.cursor_owner = None;
        if self.operation.is_some() {
            return;
        }
        let Some(token) = self.cursor.take() else {
            return;
        };
        let Some(context) = self
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(ResultTab::query_context)
        else {
            return;
        };
        let QueryContext {
            session, runtime, ..
        } = context;
        cx.spawn(async move |_this, _cx| {
            close_cursor(session, token, &runtime).await;
        })
        .detach();
    }
}
