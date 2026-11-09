use crate::editor_binding::editor_key;
use crate::error_highlight::EditorRun;
use crate::{ConnectionPanel, MULTI_EXCERPT_RUN_MESSAGE, ResultPanel, connection_panel};
use editor::Editor;
use gpui::{App, Context, Entity, PromptLevel, Window};
use pgblade_core::connection::{ConnectionId, Environment};
use pgblade_core::driver::DatabaseSession;
use pgblade_core::safety::{ConfirmationRequest, run_confirmation};
use std::sync::Arc;
use tokio::runtime::Runtime;
use workspace::Workspace;

/// The connection bound to the active editor, which the transaction actions act on.
pub(crate) fn editor_connection(
    workspace: &Workspace,
    cx: &App,
) -> Option<pgblade_core::connection::ConnectionId> {
    workspace
        .panel::<ConnectionPanel>(cx)?
        .read(cx)
        .active_editor_binding()
        .map(|choice| choice.id)
}

pub(crate) fn notify_no_connection(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    workspace.show_toast(
        workspace::Toast::new(
            workspace::notifications::NotificationId::unique::<ConnectionPanel>(),
            "This editor has no connection. Choose one in the status bar first.".to_string(),
        ),
        cx,
    );
}

pub(crate) fn get_sql_from_editor(
    editor: &Entity<Editor>,
    cx: &mut Context<Workspace>,
) -> Option<String> {
    let is_sql = is_sql_editor(editor.read(cx), cx);
    let sql = editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        let selections = editor.selections.all::<language::Point>(&snapshot);
        let buffer = editor.buffer().read(cx).read(cx);

        // Use selected text if any selection has content, otherwise full buffer
        let selected: String = selections
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| buffer.text_for_range(s.start..s.end).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");

        if selected.trim().is_empty() {
            editor.text(cx)
        } else {
            selected
        }
    });

    sql_text_for_buffer(sql, is_sql)
}

/// SQL buffers are used verbatim. Other files may hold SQL inside string literals, so
/// their delimiters and concatenation artifacts are removed.
pub(crate) fn sql_text_for_buffer(text: String, is_sql_buffer: bool) -> Option<String> {
    if text.trim().is_empty() {
        return None;
    }
    if is_sql_buffer {
        return Some(text);
    }
    Some(strip_string_delimiters(text.trim()))
}

/// Strip common string delimiters so SQL selected inside Python, JS, Rust, Go,
/// etc. source files can be executed directly.
fn strip_string_delimiters(s: &str) -> String {
    let trimmed = s.trim();

    // Triple-quoted strings (Python, etc.)
    if trimmed.starts_with("\"\"\"") && trimmed.ends_with("\"\"\"") && trimmed.len() >= 6 {
        return trimmed[3..trimmed.len() - 3].trim().to_string();
    }
    if trimmed.starts_with("'''") && trimmed.ends_with("'''") && trimmed.len() >= 6 {
        return trimmed[3..trimmed.len() - 3].trim().to_string();
    }

    // Rust raw strings: r##"..."## (check before r#"..."#)
    if trimmed.starts_with("r##\"") && trimmed.ends_with("\"##") && trimmed.len() >= 7 {
        return trimmed[4..trimmed.len() - 3].trim().to_string();
    }
    if trimmed.starts_with("r#\"") && trimmed.ends_with("\"#") && trimmed.len() >= 5 {
        return trimmed[3..trimmed.len() - 2].trim().to_string();
    }

    // Template literals / Go raw strings (backticks)
    if trimmed.starts_with('`') && trimmed.ends_with('`') && trimmed.len() >= 2 {
        return trimmed[1..trimmed.len() - 1].trim().to_string();
    }

    // Regular double or single quotes
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        return trimmed[1..trimmed.len() - 1].trim().to_string();
    }

    // Strip common string concatenation artifacts
    trimmed
        .replace("\\n", "\n")
        .replace("\\t", "\t")
        .replace("\" +", "")
        .replace("+ \"", "")
        .replace("\" &", "")
        .replace("& \"", "")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunMode {
    Current,
    Script,
}

/// A statement ready to run. `buffer_range` locates `text` in the buffer it came from, so a
/// server error can be pointed back at the editor. None when the text was altered first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StatementToRun {
    pub text: String,
    pub buffer_range: Option<std::ops::Range<usize>>,
}

/// `selection` is a byte range into `text`; an empty range is treated as no selection.
/// Non-SQL buffers (Python, JS, ...) only run an explicit selection, which is unquoted
/// before splitting, because surrounding source code is not SQL. SQL buffers are never
/// altered.
pub(crate) fn statements_to_run(
    text: &str,
    selection: Option<std::ops::Range<usize>>,
    cursor: usize,
    mode: RunMode,
    is_sql_buffer: bool,
) -> Vec<StatementToRun> {
    let selection = selection.filter(|range| !range.is_empty());
    if let Some(range) = selection.clone()
        && let Some(selected) = text.get(range.clone())
    {
        return statements_from_source(selected, range.start, is_sql_buffer);
    }
    if !is_sql_buffer {
        return Vec::new();
    }

    match mode {
        RunMode::Script => statements_from_source(text, 0, is_sql_buffer),
        RunMode::Current => pgblade_core::sql_split::statement_at(text, cursor)
            .map(|span| statements_from_source(span.text(text), span.range.start, is_sql_buffer))
            .unwrap_or_default(),
    }
}

// Altered text no longer maps to buffer offsets, so only unaltered text keeps its range.
fn statements_from_source(
    source: &str,
    source_start: usize,
    is_sql_buffer: bool,
) -> Vec<StatementToRun> {
    let prepared = if is_sql_buffer {
        source.to_string()
    } else {
        strip_string_delimiters(source)
    };
    let unaltered = prepared == source;
    pgblade_core::sql_split::split_statements(&prepared)
        .iter()
        .map(|span| StatementToRun {
            text: span.text(&prepared).to_string(),
            buffer_range: unaltered
                .then(|| source_start + span.range.start..source_start + span.range.end),
        })
        .collect()
}

pub(crate) fn is_sql_buffer(
    language_name: Option<&str>,
    extension: Option<&str>,
    has_file: bool,
) -> bool {
    let sql_language = language_name.is_some_and(|name| name.eq_ignore_ascii_case("SQL"));
    let sql_extension = extension.is_some_and(|ext| {
        ext.eq_ignore_ascii_case("sql")
            || ext.eq_ignore_ascii_case("pgsql")
            || ext.eq_ignore_ascii_case("psql")
    });
    let scratch = !has_file && language_name.is_none();
    sql_language || sql_extension || scratch
}

pub(crate) fn buffer_is_sql(buffer: &language::Buffer) -> bool {
    let language_name = buffer.language().map(|language| language.name());
    let extension = buffer.file().and_then(|file| file.path().extension());
    is_sql_buffer(
        language_name.as_ref().map(|name| name.as_ref()),
        extension,
        buffer.file().is_some(),
    )
}

pub(crate) fn is_sql_editor(editor: &Editor, cx: &App) -> bool {
    let Some(buffer) = editor.buffer().read(cx).as_singleton() else {
        return false;
    };
    buffer_is_sql(buffer.read(cx))
}

/// The message shown when a run command resolves to no statements.
pub(crate) fn empty_run_message(is_sql_buffer: bool, has_selection: bool) -> &'static str {
    if !is_sql_buffer && !has_selection {
        "Select the SQL to run (non-SQL file)"
    } else {
        "No SQL statement at cursor"
    }
}

/// The cursor is the head of the newest selection.
pub(crate) fn statement_source_from_editor(
    editor: &Entity<Editor>,
    cx: &mut Context<Workspace>,
) -> (String, Option<std::ops::Range<usize>>, usize, bool) {
    editor.update(cx, |editor, cx| {
        let display_snapshot = editor.display_snapshot(cx);
        let newest = editor
            .selections
            .newest::<language::Point>(&display_snapshot);
        let buffer_snapshot = editor.buffer().read(cx).read(cx);

        let text = buffer_snapshot.text();
        let selection_range = newest.range();
        let selection = if selection_range.start == selection_range.end {
            None
        } else {
            Some(
                buffer_snapshot.point_to_offset(selection_range.start).0
                    ..buffer_snapshot.point_to_offset(selection_range.end).0,
            )
        };
        let cursor = buffer_snapshot.point_to_offset(newest.head()).0;

        let is_sql = is_sql_editor(editor, cx);

        (text, selection, cursor, is_sql)
    })
}

pub(crate) fn statement_texts(statements: Vec<StatementToRun>) -> Vec<String> {
    statements
        .into_iter()
        .map(|statement| statement.text)
        .collect()
}

pub(crate) fn resolve_run_statements(
    editor: &Entity<Editor>,
    mode: RunMode,
    cx: &mut Context<Workspace>,
) -> Result<Vec<StatementToRun>, &'static str> {
    if editor.read(cx).buffer().read(cx).as_singleton().is_none() {
        return Err(MULTI_EXCERPT_RUN_MESSAGE);
    }
    let (text, selection, cursor, is_sql) = statement_source_from_editor(editor, cx);
    let has_selection = selection.is_some();
    let statements = statements_to_run(&text, selection, cursor, mode, is_sql);
    if statements.is_empty() {
        Err(empty_run_message(is_sql, has_selection))
    } else {
        Ok(statements)
    }
}

pub(crate) fn show_result_message(
    workspace: &mut Workspace,
    message: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    workspace.open_panel::<ResultPanel>(window, cx);
    if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
        result_panel.update(cx, |panel, cx| {
            panel.show_ddl(message.to_string(), cx);
        });
    }
}

pub(crate) fn execute_query_action(
    workspace: &mut Workspace,
    mode: RunMode,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(active_item) = workspace.active_item(cx) else {
        return;
    };
    let Some(editor) = active_item.act_as::<Editor>(cx) else {
        return;
    };
    let statements = match resolve_run_statements(&editor, mode, cx) {
        Ok(statements) => statements,
        Err(message) => {
            show_result_message(workspace, message, window, cx);
            return;
        }
    };
    let Some(editor_run) = EditorRun::new(&editor, cx) else {
        return;
    };

    let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) else {
        return;
    };
    let target = match resolve_editor_target(
        workspace,
        Some(&editor),
        move |workspace, window, cx| execute_query_action(workspace, mode, window, cx),
        window,
        cx,
    ) {
        Ok(target) => target,
        Err(message) => {
            show_result_message(workspace, &message, window, cx);
            return;
        }
    };
    let session = target.session;
    let runtime = target.runtime;
    let environment = target.environment;
    let from_non_sql_buffer = !is_sql_editor(editor.read(cx), cx);

    workspace.open_panel::<ResultPanel>(window, cx);

    let Some(result_panel) = workspace.panel::<ResultPanel>(cx) else {
        return;
    };

    let texts: Vec<String> = statements
        .iter()
        .map(|statement| statement.text.clone())
        .collect();
    let history_entry = texts.join(";\n");
    run_with_confirmation(
        &texts,
        environment,
        from_non_sql_buffer,
        window,
        cx,
        move |app| {
            conn_panel.update(app, |panel, cx| panel.save_to_history(&history_entry, cx));
            result_panel.update(app, |panel, cx| {
                panel.run_editor_statements(statements, editor_run, session, runtime, cx);
            });
        },
    );
}

/// What an action run from an editor executes against.
pub(crate) struct EditorTarget {
    pub(crate) connection_id: ConnectionId,
    pub(crate) session: Arc<dyn DatabaseSession>,
    pub(crate) runtime: Arc<Runtime>,
    pub(crate) environment: Environment,
    pub(crate) connection_name: String,
}

/// Resolves the connection an editor-originated action runs on: the editor's binding, or the
/// navigator's connection when there is no editor. A saved binding is connected here, and
/// `rerun` runs the action again once it is open. The error text is shown to the user.
pub(crate) fn resolve_editor_target(
    workspace: &mut Workspace,
    editor: Option<&Entity<Editor>>,
    rerun: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Result<EditorTarget, String> {
    let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) else {
        return Err(connection_panel::NOT_CONNECTED_MESSAGE.to_string());
    };
    let key = editor.and_then(|editor| editor_key(editor.read(cx), cx));
    let connection_id = conn_panel.update(cx, |panel, cx| {
        panel.connection_for_action(key, Box::new(rerun), window, cx)
    })?;
    let panel = conn_panel.read(cx);
    let Some(session) = panel.session(connection_id) else {
        return Err("The bound connection is not open.".to_string());
    };
    Ok(EditorTarget {
        connection_id,
        session,
        runtime: panel.runtime(),
        environment: panel
            .environment(connection_id)
            .unwrap_or(Environment::Production),
        connection_name: panel.connection_name(connection_id),
    })
}

/// The connection an editor's schema context comes from. It only reads: nothing is connected
/// or bound, so these callers never start a connect.
pub(crate) fn editor_context_connection(
    workspace: &Workspace,
    editor: Option<&Entity<Editor>>,
    cx: &App,
) -> Option<(Entity<ConnectionPanel>, ConnectionId)> {
    let conn_panel = workspace.panel::<ConnectionPanel>(cx)?;
    let key = editor.and_then(|editor| editor_key(editor.read(cx), cx));
    let connection_id = conn_panel.read(cx).connection_for_context(key)?;
    Some((conn_panel, connection_id))
}

/// Runs a metadata query on the connection the editor is bound to.
pub(crate) fn run_metadata_for_editor(
    workspace: &mut Workspace,
    editor: &Entity<Editor>,
    sql: &str,
    rerun: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    match resolve_editor_target(workspace, Some(editor), rerun, window, cx) {
        Ok(target) => run_metadata_on(
            workspace,
            target.session,
            target.runtime,
            None,
            sql,
            window,
            cx,
        ),
        Err(message) => show_result_message(workspace, &message, window, cx),
    }
}

/// Opens the result panel and runs a metadata query on the given session. `label` names the
/// result tab; `None` keeps the label derived from the SQL.
pub(crate) fn run_metadata_on(
    workspace: &mut Workspace,
    session: Arc<dyn DatabaseSession>,
    runtime: Arc<Runtime>,
    label: Option<String>,
    sql: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    workspace.open_panel::<ResultPanel>(window, cx);
    let Some(result_panel) = workspace.panel::<ResultPanel>(cx) else {
        return;
    };
    result_panel.update(cx, |panel, cx| {
        panel.run_metadata_query(sql.to_string(), label, session, runtime, cx);
    });
}

/// The result tab label of an admin or DBA action, naming the connection it ran on.
pub(crate) fn metadata_result_label(title: &str, connection_name: &str) -> String {
    format!("{title} — {connection_name}")
}

/// Runs `on_confirmed` right away when the statements need no confirmation. Otherwise
/// shows the prompt and runs `on_confirmed` only if the user picks "Execute".
pub(crate) fn run_with_confirmation<T: 'static>(
    statements: &[String],
    environment: Environment,
    from_non_sql_buffer: bool,
    window: &mut Window,
    cx: &mut Context<T>,
    on_confirmed: impl FnOnce(&mut App) + 'static,
) {
    confirm_request(
        run_confirmation(statements, environment, from_non_sql_buffer),
        window,
        cx,
        on_confirmed,
    );
}

/// Runs `on_confirmed` right away when `request` is None. Otherwise shows the prompt and runs
/// `on_confirmed` only if the user picks "Execute".
pub(crate) fn confirm_request<T: 'static>(
    request: Option<ConfirmationRequest>,
    window: &mut Window,
    cx: &mut Context<T>,
    on_confirmed: impl FnOnce(&mut App) + 'static,
) {
    let Some(request) = request else {
        on_confirmed(cx);
        return;
    };

    let detail = confirmation_detail(&request.statements);
    let answer = window.prompt(
        PromptLevel::Warning,
        &request.reason,
        Some(&detail),
        &["Execute", "Cancel"],
        cx,
    );
    cx.spawn(async move |_, cx| {
        // A prompt that is dismissed without an answer (for example its window closed)
        // resolves to Err, which is treated as Cancel.
        if matches!(answer.await, Ok(0)) {
            cx.update(on_confirmed);
        }
    })
    .detach();
}

const CONFIRMATION_STATEMENT_CHAR_LIMIT: usize = 200;

pub(crate) fn confirmation_detail(statements: &[String]) -> String {
    statements
        .iter()
        .map(|statement| {
            if statement.chars().count() <= CONFIRMATION_STATEMENT_CHAR_LIMIT {
                statement.clone()
            } else {
                let truncated: String = statement
                    .chars()
                    .take(CONFIRMATION_STATEMENT_CHAR_LIMIT)
                    .collect();
                format!("{truncated}…")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
