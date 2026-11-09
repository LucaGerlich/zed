use super::*;

impl ResultPanel {
    pub(super) fn open_error_tab(
        &mut self,
        label: &str,
        message: String,
        sql: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.add_error_tab(label, message, sql, cx);
    }

    pub(super) fn add_error_tab(
        &mut self,
        label: &str,
        message: String,
        sql: Option<String>,
        cx: &mut Context<Self>,
    ) -> u64 {
        let tab_id = self.allocate_tab_id();
        let mut tab = ResultTab::new(tab_id, label.to_string(), ResultState::Error(message));
        tab.sql = sql;
        self.push_tab(tab);
        cx.notify();
        tab_id
    }

    // Deferred because an edit that triggers this may be running inside the highlighted editor.
    pub(crate) fn dismiss_error_highlight(&mut self, cx: &mut Context<Self>) {
        if let Some(highlight) = self.error_highlight.take() {
            cx.defer(move |cx| highlight.clear(cx));
        }
    }

    pub(super) fn show_error_position(
        &mut self,
        tab_id: u64,
        editor_run: Option<&EditorRun>,
        statement: &StatementToRun,
        error: &QueryError,
        cx: &mut Context<Self>,
    ) {
        let (Some(editor_run), Some(buffer_range), Some(position)) = (
            editor_run,
            statement.buffer_range.as_ref(),
            error_position(error),
        ) else {
            return;
        };
        let Some(within_statement) = error_range(&statement.text, position) else {
            return;
        };
        let start = buffer_range.start + within_statement.start;
        let end = buffer_range.start + within_statement.end;
        self.dismiss_error_highlight(cx);
        self.error_highlight = error_highlight::show(editor_run, start..end, tab_id, cx);
    }

    pub(super) fn go_to_error(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(highlight) = self.error_highlight.as_ref() else {
            return;
        };
        if highlight.is_current(cx) {
            highlight.reveal(window, cx);
        }
    }
}

/// The driver error text followed by the PostgreSQL detail, hint and position when present.
pub(crate) fn format_query_error(error: &QueryError) -> String {
    let QueryError::Postgres(details) = error else {
        return error.to_string();
    };
    let mut lines = vec![error.to_string()];
    lines.extend(
        details
            .detail
            .iter()
            .map(|detail| format!("Detail: {detail}")),
    );
    lines.extend(details.hint.iter().map(|hint| format!("Hint: {hint}")));
    lines.extend(
        details
            .position
            .iter()
            .map(|position| format!("Position: {position}")),
    );
    lines.join("\n")
}

/// The character position the server reported in the statement text. Positions inside
/// function bodies are internal and do not locate anything the user wrote.
fn error_position(error: &QueryError) -> Option<u32> {
    match error {
        QueryError::Postgres(details) => details.position,
        _ => None,
    }
}
