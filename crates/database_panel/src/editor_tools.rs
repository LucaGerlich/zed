use crate::error_highlight::EditorRun;
use crate::sql_error_position::ExplainMode;
use crate::{
    ConnectionPanel, ResultPanel, RunMode, connection_panel, get_sql_from_editor, is_sql_editor,
    metadata_result_label, resolve_editor_target, resolve_run_statements, run_metadata_for_editor,
    run_metadata_on, run_with_confirmation, show_result_message, sql_format,
    statement_source_from_editor,
};
use editor::{Editor, MultiBufferOffset};
use gpui::Focusable as _;
use gpui::{App, Context, Entity, Window};
use workspace::Workspace;

pub(crate) fn view_sessions_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT pid, datname AS database, usename AS user, \
               application_name AS app, state, \
               CASE WHEN state = 'active' THEN (now() - query_start)::text ELSE '' END AS duration, \
               COALESCE(LEFT(query, 200), '') AS query, \
               COALESCE(wait_event_type || ': ' || wait_event, '') AS wait_event \
               FROM pg_stat_activity WHERE datname IS NOT NULL ORDER BY state DESC, query_start";

    execute_system_query(workspace, "Active sessions", sql, window, cx);
}

pub(crate) fn explain_analyze_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    run_explain(
        workspace,
        window,
        cx,
        ExplainMode::Analyze,
        explain_analyze_action,
    );
}

pub(crate) fn explain_estimate_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    run_explain(
        workspace,
        window,
        cx,
        ExplainMode::Estimate,
        explain_estimate_action,
    );
}

/// ANALYZE executes the statement, so it goes through the same confirmation as a normal run.
/// The estimate-only plan never executes it and runs without a prompt.
fn run_explain(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    mode: ExplainMode,
    rerun: fn(&mut Workspace, &mut Window, &mut Context<Workspace>),
) {
    let Some(active_item) = workspace.active_item(cx) else {
        return;
    };
    let Some(editor) = active_item.act_as::<Editor>(cx) else {
        return;
    };
    let statements = match resolve_run_statements(&editor, RunMode::Current, cx) {
        Ok(statements) => statements,
        Err(message) => {
            show_result_message(workspace, message, window, cx);
            return;
        }
    };
    let Some(statement) = statements.into_iter().next() else {
        return;
    };
    let Some(editor_run) = EditorRun::new(&editor, cx) else {
        return;
    };
    let sql = statement.text.clone();
    let explain_sql = mode.sql(&sql);

    // Get session from ConnectionPanel
    let target = match resolve_editor_target(workspace, Some(&editor), rerun, window, cx) {
        Ok(target) => target,
        Err(message) => {
            show_result_message(workspace, &message, window, cx);
            return;
        }
    };
    let session = target.session;
    let runtime = target.runtime;
    let environment = target.environment;

    // Open and update the result panel with explain view
    workspace.open_panel::<ResultPanel>(window, cx);

    let Some(result_panel) = workspace.panel::<ResultPanel>(cx) else {
        return;
    };

    let run = move |app: &mut App| {
        result_panel.update(app, |panel, cx| {
            panel.execute_explain(
                mode,
                explain_sql,
                session,
                runtime,
                Some((editor_run, statement)),
                cx,
            );
        });
    };
    match mode {
        ExplainMode::Analyze => run_with_confirmation(
            std::slice::from_ref(&sql),
            environment,
            false,
            window,
            cx,
            run,
        ),
        ExplainMode::Estimate => run(cx),
    }
}

/// Formats the selection, else the statement at the cursor, else the whole buffer when it
/// holds exactly one statement. Only that byte range is replaced, in one edit, so undo
/// restores it. Refused formats leave the buffer untouched.
pub(crate) fn format_sql_action(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let Some(active_item) = workspace.active_item(cx) else {
        return;
    };
    let Some(editor) = active_item.act_as::<Editor>(cx) else {
        return;
    };
    if !is_sql_editor(editor.read(cx), cx) {
        return;
    }

    let (text, selection, cursor, _) = statement_source_from_editor(&editor, cx);
    let Some(range) = format_target_range(&text, selection, cursor) else {
        workspace.show_toast(
            workspace::Toast::new(
                workspace::notifications::NotificationId::unique::<sql_format::FormatRefusal>(),
                "No SQL statement to format at cursor".to_string(),
            ),
            cx,
        );
        return;
    };
    let Some(target) = text.get(range.clone()) else {
        return;
    };
    let formatted = match sql_format::format_statement(target) {
        Ok(formatted) => formatted,
        Err(refusal) => {
            workspace.show_toast(
                workspace::Toast::new(
                    workspace::notifications::NotificationId::unique::<sql_format::FormatRefusal>(),
                    refusal.to_string(),
                ),
                cx,
            );
            return;
        }
    };

    editor.update(cx, |editor, cx| {
        editor.edit(
            [(
                MultiBufferOffset(range.start)..MultiBufferOffset(range.end),
                formatted,
            )],
            cx,
        );
    });
}

/// `selection` is a non-empty byte range; otherwise the cursor's statement, or the whole
/// buffer when it is a single statement.
pub(crate) fn format_target_range(
    text: &str,
    selection: Option<std::ops::Range<usize>>,
    cursor: usize,
) -> Option<std::ops::Range<usize>> {
    if let Some(range) = selection {
        return Some(range);
    }
    if let Some(span) = pgblade_core::sql_split::statement_at(text, cursor) {
        return Some(span.range);
    }
    (pgblade_core::sql_split::split_statements(text).len() == 1).then_some(0..text.len())
}

/// Show recent query history in the result panel.
pub(crate) fn view_history_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) else {
        return;
    };
    let history = match conn_panel.read(cx).load_history() {
        Ok(history) => history,
        Err(error) => {
            conn_panel.update(cx, |panel, cx| {
                panel.report_error(format!("Could not load query history: {error}"), cx);
            });
            return;
        }
    };

    let columns = vec![
        pgblade_core::result::ColumnMeta {
            name: "Time".to_string(),
            type_name: "timestamp".to_string(),
            nullable: false,
        },
        pgblade_core::result::ColumnMeta {
            name: "SQL".to_string(),
            type_name: "text".to_string(),
            nullable: false,
        },
        pgblade_core::result::ColumnMeta {
            name: "Type".to_string(),
            type_name: "text".to_string(),
            nullable: false,
        },
        pgblade_core::result::ColumnMeta {
            name: "Duration".to_string(),
            type_name: "text".to_string(),
            nullable: true,
        },
        pgblade_core::result::ColumnMeta {
            name: "Database".to_string(),
            type_name: "text".to_string(),
            nullable: false,
        },
    ];

    let rows: Vec<Vec<pgblade_core::result::CellValue>> = history
        .iter()
        .map(|r| {
            vec![
                pgblade_core::result::CellValue::Text(
                    r.executed_at.format("%Y-%m-%d %H:%M:%S").to_string(),
                ),
                pgblade_core::result::CellValue::Text(r.sql.chars().take(200).collect()),
                pgblade_core::result::CellValue::Text(r.classification.label().to_string()),
                r.duration_ms
                    .map(|d| pgblade_core::result::CellValue::Text(format!("{d}ms")))
                    .unwrap_or(pgblade_core::result::CellValue::Null),
                pgblade_core::result::CellValue::Text(r.database.clone()),
            ]
        })
        .collect();

    workspace.open_panel::<ResultPanel>(window, cx);
    if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
        result_panel.update(cx, |panel, cx| {
            panel.show_results(columns, rows, cx);
        });
    }
}

/// Runs a system query and displays the result in the ResultPanel. `title` names the action in
/// the result tab label. When the workspace's active item is an editor, the query runs on that
/// editor's connection, so an editor command never reaches a different database.
pub(crate) fn execute_system_query(
    workspace: &mut Workspace,
    title: &str,
    sql: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(editor) = focused_editor(workspace, window, cx) {
        run_system_query_on_editor(workspace, &editor, title, sql, window, cx);
        return;
    }
    let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) else {
        return;
    };
    let panel = conn_panel.read(cx);
    let Some(session) = panel.active_session() else {
        tracing::warn!("system query: no active database connection");
        return;
    };
    let runtime = panel.runtime();
    let label = panel
        .active_connection_id()
        .map(|id| metadata_result_label(title, &panel.connection_name(id)));
    run_metadata_on(workspace, session, runtime, label, sql, window, cx);
}

/// The SQL editor the user is working in: the active item, when it holds window focus. Palette
/// commands restore focus to the element they were opened from before they dispatch, so they
/// still count as used from the editor.
pub(crate) fn focused_editor(
    workspace: &Workspace,
    window: &Window,
    cx: &App,
) -> Option<Entity<Editor>> {
    let editor = workspace.active_item(cx)?.act_as::<Editor>(cx)?;
    if !is_sql_editor(editor.read(cx), cx) {
        return None;
    }
    editor
        .focus_handle(cx)
        .contains_focused(window, cx)
        .then_some(editor)
}

/// Runs a system query on the connection bound to `editor`, connecting it first when needed.
fn run_system_query_on_editor(
    workspace: &mut Workspace,
    editor: &Entity<Editor>,
    title: &str,
    sql: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let rerun_editor = editor.downgrade();
    let rerun_title = title.to_string();
    let rerun_sql = sql.to_string();
    let target = resolve_editor_target(
        workspace,
        Some(editor),
        move |workspace, window, cx| {
            if let Some(editor) = rerun_editor.upgrade() {
                run_system_query_on_editor(
                    workspace,
                    &editor,
                    &rerun_title,
                    &rerun_sql,
                    window,
                    cx,
                );
            }
        },
        window,
        cx,
    );
    match target {
        Ok(target) => {
            let label = metadata_result_label(title, &target.connection_name);
            run_metadata_on(
                workspace,
                target.session,
                target.runtime,
                Some(label),
                sql,
                window,
                cx,
            );
        }
        Err(message) => show_result_message(workspace, &message, window, cx),
    }
}

/// Search database objects (tables, columns, functions) matching the selected text.
pub(crate) fn search_objects_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(active_item) = workspace.active_item(cx) else {
        return;
    };
    let Some(editor) = active_item.act_as::<Editor>(cx) else {
        return;
    };
    let Some(search_term) = get_sql_from_editor(&editor, cx) else {
        return;
    };
    let term = search_term.trim();
    if term.is_empty() {
        return;
    }

    // Sanitize the search term to prevent SQL injection
    let safe_term = connection_panel::escape_sql_like(term);

    let sql = format!(
        "SELECT 'TABLE' as type, table_schema as schema, table_name as name, '' as detail \
         FROM information_schema.tables \
         WHERE table_name ILIKE '%{safe_term}%' ESCAPE '\\' AND table_schema NOT IN ('pg_catalog', 'information_schema') \
         UNION ALL \
         SELECT 'COLUMN', table_schema, table_name || '.' || column_name, data_type \
         FROM information_schema.columns \
         WHERE column_name ILIKE '%{safe_term}%' ESCAPE '\\' AND table_schema NOT IN ('pg_catalog', 'information_schema') \
         UNION ALL \
         SELECT 'FUNCTION', n.nspname, p.proname, pg_get_function_result(p.oid) \
         FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE p.proname ILIKE '%{safe_term}%' ESCAPE '\\' AND n.nspname NOT IN ('pg_catalog', 'information_schema') \
         ORDER BY type, name \
         LIMIT 50"
    );

    run_metadata_for_editor(workspace, &editor, &sql, search_objects_action, window, cx);
}
