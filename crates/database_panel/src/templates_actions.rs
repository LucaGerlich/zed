use crate::{
    ConnectionPanel, ResultPanel, connection_panel, get_sql_from_editor, show_result_message,
};
use editor::Editor;
use gpui::{Context, Window};
use workspace::Workspace;

/// Save the current editor SQL as a bookmark.
pub(crate) fn save_bookmark_action(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let Some(active_item) = workspace.active_item(cx) else {
        return;
    };
    let Some(editor) = active_item.act_as::<Editor>(cx) else {
        return;
    };
    let Some(sql) = get_sql_from_editor(&editor, cx) else {
        return;
    };

    let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) else {
        return;
    };
    conn_panel.update(cx, |panel, cx| panel.save_bookmark(&sql, cx));
}

/// Display all saved bookmarks in the result panel.
pub(crate) fn view_bookmarks_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(conn_panel) = workspace.panel::<ConnectionPanel>(cx) else {
        return;
    };
    let bookmarks = match conn_panel.read(cx).load_bookmarks() {
        Ok(bookmarks) => bookmarks,
        Err(error) => {
            conn_panel.update(cx, |panel, cx| {
                panel.report_error(format!("Could not load bookmarks: {error}"), cx);
            });
            return;
        }
    };

    let columns = vec![
        pgblade_core::result::ColumnMeta {
            name: "Name".to_string(),
            type_name: "text".to_string(),
            nullable: false,
        },
        pgblade_core::result::ColumnMeta {
            name: "SQL".to_string(),
            type_name: "text".to_string(),
            nullable: false,
        },
        pgblade_core::result::ColumnMeta {
            name: "Created".to_string(),
            type_name: "text".to_string(),
            nullable: false,
        },
    ];
    let rows: Vec<Vec<pgblade_core::result::CellValue>> = bookmarks
        .iter()
        .map(|(_id, name, sql, created)| {
            vec![
                pgblade_core::result::CellValue::Text(name.clone()),
                pgblade_core::result::CellValue::Text(sql.chars().take(200).collect()),
                pgblade_core::result::CellValue::Text(created.clone()),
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

/// Shared helper to insert SQL text into the active editor.
pub(crate) fn insert_into_editor(
    workspace: &mut Workspace,
    sql: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(active_item) = workspace.active_item(cx)
        && let Some(editor) = active_item.act_as::<Editor>(cx)
    {
        editor.update(cx, |editor, cx| {
            let prefix = if editor.text(cx).is_empty() {
                ""
            } else {
                "\n\n"
            };
            editor.move_to_end(&editor::actions::MoveToEnd, window, cx);
            editor.insert(&format!("{prefix}{sql}"), window, cx);
        });
    }
}

/// Insert a CTE snippet into the active editor.
pub(crate) fn snippet_cte_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "WITH cte AS (\n    SELECT column1, column2\n    FROM table_name\n    WHERE condition\n)\nSELECT * FROM cte;";
    insert_into_editor(workspace, sql, window, cx);
}

/// Insert a window function snippet into the active editor.
pub(crate) fn snippet_window_function_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT\n    column1,\n    ROW_NUMBER() OVER (PARTITION BY column2 ORDER BY column3 DESC) AS row_num,\n    SUM(column4) OVER (PARTITION BY column2) AS total\nFROM table_name;";
    insert_into_editor(workspace, sql, window, cx);
}

/// Insert an UPSERT snippet into the active editor.
pub(crate) fn snippet_upsert_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "INSERT INTO table_name (column1, column2)\nVALUES ($1, $2)\nON CONFLICT (column1)\nDO UPDATE SET column2 = EXCLUDED.column2\nRETURNING *;";
    insert_into_editor(workspace, sql, window, cx);
}

/// Insert a pivot/FILTER snippet into the active editor.
pub(crate) fn snippet_pivot_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT\n    category,\n    COUNT(*) FILTER (WHERE status = 'active') AS active,\n    COUNT(*) FILTER (WHERE status = 'inactive') AS inactive,\n    COUNT(*) AS total\nFROM table_name\nGROUP BY category\nORDER BY total DESC;";
    insert_into_editor(workspace, sql, window, cx);
}

/// Insert a recursive CTE snippet into the active editor.
pub(crate) fn snippet_recursive_cte_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "WITH RECURSIVE tree AS (\n    -- Base case\n    SELECT id, parent_id, name, 1 AS depth\n    FROM categories\n    WHERE parent_id IS NULL\n    \n    UNION ALL\n    \n    -- Recursive case\n    SELECT c.id, c.parent_id, c.name, t.depth + 1\n    FROM categories c\n    JOIN tree t ON c.parent_id = t.id\n)\nSELECT * FROM tree ORDER BY depth, name;";
    insert_into_editor(workspace, sql, window, cx);
}

/// Insert a JSONB query snippet into the active editor.
pub(crate) fn snippet_json_query_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT\n    id,\n    data->>'name' AS name,\n    data->'address'->>'city' AS city,\n    jsonb_array_length(data->'tags') AS tag_count\nFROM documents\nWHERE data @> '{\"type\": \"user\"}'\nORDER BY data->>'name';";
    insert_into_editor(workspace, sql, window, cx);
}

/// Insert a LATERAL JOIN snippet into the active editor.
pub(crate) fn snippet_lateral_join_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT u.id, u.name, recent.*\nFROM users u\nCROSS JOIN LATERAL (\n    SELECT *\n    FROM orders o\n    WHERE o.user_id = u.id\n    ORDER BY o.created_at DESC\n    LIMIT 3\n) recent\nORDER BY u.name;";
    insert_into_editor(workspace, sql, window, cx);
}

/// Generate ALTER TABLE templates for the selected table name.
/// Reads the table name from the selected text in the active editor.
pub(crate) fn generate_alter_table_action(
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
    let Some(selected) = get_sql_from_editor(&editor, cx) else {
        return;
    };
    let table_name = selected.trim();
    let Some(table_sql) = connection_panel::qualified_name_sql(table_name) else {
        show_result_message(
            workspace,
            "Select a table name on one line to generate SQL",
            window,
            cx,
        );
        return;
    };

    let sql = format!(
        "-- Add column\n\
         ALTER TABLE {table_sql} ADD COLUMN new_column VARCHAR(255);\n\n\
         -- Modify column type\n\
         ALTER TABLE {table_sql} ALTER COLUMN column_name TYPE INTEGER USING column_name::integer;\n\n\
         -- Set/drop NOT NULL\n\
         ALTER TABLE {table_sql} ALTER COLUMN column_name SET NOT NULL;\n\
         ALTER TABLE {table_sql} ALTER COLUMN column_name DROP NOT NULL;\n\n\
         -- Set default\n\
         ALTER TABLE {table_sql} ALTER COLUMN column_name SET DEFAULT 'value';\n\n\
         -- Drop column\n\
         ALTER TABLE {table_sql} DROP COLUMN column_name;\n\n\
         -- Rename column\n\
         ALTER TABLE {table_sql} RENAME COLUMN old_name TO new_name;\n\n\
         -- Add constraint\n\
         ALTER TABLE {table_sql} ADD CONSTRAINT constraint_name UNIQUE (column_name);\n\n\
         -- Add foreign key\n\
         ALTER TABLE {table_sql} ADD CONSTRAINT fk_name FOREIGN KEY (column_name) REFERENCES other_table(id);"
    );

    insert_into_editor(workspace, &sql, window, cx);
}
