use super::*;

impl ResultPanel {
    /// Generate an UPDATE statement for the selected row and open it in a new DDL tab.
    pub(super) fn edit_selected_row(&mut self, cx: &mut Context<Self>) {
        let Some(origin) = self.tabs.get(self.active_tab) else {
            return;
        };
        let ResultState::Success { grid, .. } = &origin.state else {
            return;
        };
        let Some(row_index) = grid.visible_selection(&self.filter_text) else {
            return;
        };
        let Some(row) = grid.rows().get(row_index) else {
            return;
        };
        let sql = update_row_sql(
            &table_name_sql(origin.source_table.as_ref()),
            grid.columns(),
            row,
        );
        let text = format!(
            "-- Edit the values below and execute with Cmd+Enter\n\
             -- Original row #{}\n\
             -- (Also copied to clipboard)\n\n{sql}",
            row_index + 1
        );
        cx.write_to_clipboard(ClipboardItem::new_string(sql));
        self.open_generated_tab(format!("Edit Row {}", row_index + 1), text);
        cx.notify();
    }

    /// Generate a DELETE statement for the selected row and open it in a new DDL tab.
    pub(super) fn delete_selected_row(&mut self, cx: &mut Context<Self>) {
        let Some(origin) = self.tabs.get(self.active_tab) else {
            return;
        };
        let ResultState::Success { grid, .. } = &origin.state else {
            return;
        };
        let Some(row_index) = grid.visible_selection(&self.filter_text) else {
            return;
        };
        let Some(row) = grid.rows().get(row_index) else {
            return;
        };
        let sql = delete_row_sql(
            &table_name_sql(origin.source_table.as_ref()),
            grid.columns(),
            row,
        );
        let text = format!(
            "-- Review the DELETE below and execute with Cmd+Enter\n\
             -- Original row #{}\n\
             -- (Also copied to clipboard)\n\n{sql}",
            row_index + 1
        );
        cx.write_to_clipboard(ClipboardItem::new_string(sql));
        self.open_generated_tab(format!("Delete Row {}", row_index + 1), text);
        cx.notify();
    }

    /// Opens generated SQL in a new DDL tab that keeps the active tab's table and connection.
    fn open_generated_tab(&mut self, label: String, text: String) {
        let Some(origin) = self.tabs.get(self.active_tab) else {
            return;
        };
        let source_table = origin.source_table.clone();
        let session = origin.session.clone();
        let runtime = origin.runtime.clone();
        let tab_id = self.allocate_tab_id();
        let mut tab = ResultTab::new(tab_id, label, ResultState::Ddl(text));
        tab.source_table = source_table;
        tab.session = session;
        tab.runtime = runtime;
        self.push_tab(tab);
    }

    /// Export the visible rows as UPDATE statements to clipboard.
    pub(super) fn export_update(&self, cx: &mut Context<Self>) {
        let Some((columns, rows)) = self.active_visible_grid() else {
            return;
        };

        let mut sql =
            String::from("-- No source table info. Replace 'your_table' and add WHERE clause.\n\n");
        for row in rows {
            let sets = set_clauses(columns, row);
            if sets.is_empty() {
                continue;
            }
            sql.push_str(&format!(
                "UPDATE your_table SET\n{}\nWHERE /* condition */;\n\n",
                sets.join(",\n")
            ));
        }
        cx.write_to_clipboard(ClipboardItem::new_string(sql));
    }

    /// Export the visible rows as DELETE statements to clipboard.
    pub(super) fn export_delete(&self, cx: &mut Context<Self>) {
        let Some((columns, rows)) = self.active_visible_grid() else {
            return;
        };

        let mut sql = String::new();
        for row in rows {
            sql.push_str(&format!(
                "DELETE FROM your_table\nWHERE\n    {};\n\n",
                row_predicate(columns, row)
            ));
        }
        cx.write_to_clipboard(ClipboardItem::new_string(sql));
    }
}

/// The WHERE condition that identifies `row`. Unsupported columns cannot be compared, so they are
/// skipped and named in a leading comment. json is compared as its exact text: jsonb equality
/// would also match rows that differ only in whitespace, key order or duplicate keys, so a Delete
/// or Update could touch rows the grid does not show. When no column is left, the condition is
/// FALSE so the statement can never match every row.
pub(super) fn row_predicate(columns: &[ColumnMeta], row: &[CellValue]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for (column, cell) in columns.iter().zip(row) {
        let name = quote_identifier(&column.name);
        match cell {
            CellValue::Unsupported { .. } => skipped.push(name),
            CellValue::Null => parts.push(format!("{name} IS NULL")),
            CellValue::Json(text) => parts.push(format!("{name}::text = {}", string_literal(text))),
            value => parts.push(format!("{name} = {}", sql_literal(value))),
        }
    }
    let condition = if parts.is_empty() {
        "/* no column can identify this row */ FALSE".to_string()
    } else {
        parts.join("\n    AND ")
    };
    if skipped.is_empty() {
        condition
    } else {
        // Server-supplied names may contain line breaks, which would end the comment early and
        // leave the rest of the name as live SQL, so the names are left out in that case.
        let names_are_comment_safe = skipped.iter().all(|name| !name.contains(['\r', '\n']));
        let note = if names_are_comment_safe {
            format!(
                "-- note: columns {} could not be matched exactly",
                skipped.join(", ")
            )
        } else {
            "-- note: some columns could not be matched exactly".to_string()
        };
        format!("{note}\n    {condition}")
    }
}

pub(super) fn table_name_sql(source_table: Option<&(String, String)>) -> String {
    source_table
        .map(|(schema, table)| format!("{}.{}", quote_identifier(schema), quote_identifier(table)))
        .unwrap_or_else(|| "your_table".to_string())
}

/// SET clauses for `row`. Unsupported values are left out, so an UPDATE never overwrites a
/// column whose value the grid cannot represent.
fn set_clauses(columns: &[ColumnMeta], row: &[CellValue]) -> Vec<String> {
    columns
        .iter()
        .zip(row)
        .filter(|(_, cell)| !matches!(cell, CellValue::Unsupported { .. }))
        .map(|(column, cell)| {
            format!(
                "    {} = {}",
                quote_identifier(&column.name),
                sql_literal(cell)
            )
        })
        .collect()
}

pub(super) fn update_row_sql(
    table_name: &str,
    columns: &[ColumnMeta],
    row: &[CellValue],
) -> String {
    let sets = set_clauses(columns, row);
    if sets.is_empty() {
        return "-- No column can be updated: every value is of an unsupported type.".to_string();
    }
    format!(
        "UPDATE {table_name}\nSET\n{}\nWHERE\n    {};",
        sets.join(",\n"),
        row_predicate(columns, row)
    )
}

pub(super) fn delete_row_sql(
    table_name: &str,
    columns: &[ColumnMeta],
    row: &[CellValue],
) -> String {
    format!(
        "DELETE FROM {table_name}\nWHERE\n    {};",
        row_predicate(columns, row)
    )
}
