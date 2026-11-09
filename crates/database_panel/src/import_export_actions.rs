use crate::{
    ResultPanel, connection_panel, get_sql_from_editor, resolve_editor_target,
    run_with_confirmation, show_result_message,
};
use editor::Editor;
use gpui::{Context, Window};
use workspace::Workspace;

/// A CSV cell. `None` is SQL NULL, which only an unquoted `\N` produces.
pub(crate) type CsvCell = Option<String>;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CsvError {
    UnterminatedQuote,
    TextAfterClosingQuote {
        record: usize,
    },
    RaggedRow {
        record: usize,
        found: usize,
        expected: usize,
    },
}

impl std::fmt::Display for CsvError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnterminatedQuote => {
                write!(formatter, "CSV has a quoted field that is never closed")
            }
            Self::TextAfterClosingQuote { record } => {
                write!(
                    formatter,
                    "CSV record {record} has text after a closing quote"
                )
            }
            Self::RaggedRow {
                record,
                found,
                expected,
            } => write!(
                formatter,
                "CSV record {record} has {found} fields, expected {expected}"
            ),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CsvFieldEnd {
    Delimiter,
    RecordEnd,
    Input,
}

struct CsvField {
    cell: CsvCell,
    unquoted_empty: bool,
    end: CsvFieldEnd,
}

/// Tab-separated when the first line contains a tab, comma-separated otherwise.
pub(crate) fn csv_delimiter(text: &str) -> char {
    if text.lines().next().unwrap_or_default().contains('\t') {
        '\t'
    } else {
        ','
    }
}

/// RFC 4180 records. Quoted fields may hold delimiters, line breaks and `""` escapes, and records
/// end at CRLF or LF. Unquoted fields are trimmed; quoted fields keep their text as written.
/// Blank lines are skipped.
pub(crate) fn parse_csv_records(
    text: &str,
    delimiter: char,
) -> Result<Vec<Vec<CsvCell>>, CsvError> {
    // Spreadsheet exports often start with a byte order mark that would otherwise end up in the
    // first column name.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut chars = text.chars().peekable();
    let mut records: Vec<Vec<CsvCell>> = Vec::new();
    while chars.peek().is_some() {
        let mut fields: Vec<CsvCell> = Vec::new();
        loop {
            let field = parse_csv_field(&mut chars, delimiter, records.len() + 1)?;
            if fields.is_empty() && field.unquoted_empty && field.end == CsvFieldEnd::RecordEnd {
                break;
            }
            fields.push(field.cell);
            if field.end != CsvFieldEnd::Delimiter {
                break;
            }
        }
        if !fields.is_empty() {
            records.push(fields);
        }
    }
    Ok(records)
}

fn parse_csv_field(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    delimiter: char,
    record: usize,
) -> Result<CsvField, CsvError> {
    if chars.peek() == Some(&'"') {
        chars.next();
        let text = read_quoted_csv_text(chars)?;
        let end = match chars.next() {
            None => CsvFieldEnd::Input,
            Some('\n') => CsvFieldEnd::RecordEnd,
            Some('\r') if chars.peek() == Some(&'\n') => {
                chars.next();
                CsvFieldEnd::RecordEnd
            }
            Some(character) if character == delimiter => CsvFieldEnd::Delimiter,
            Some(_) => return Err(CsvError::TextAfterClosingQuote { record }),
        };
        return Ok(CsvField {
            cell: Some(text),
            unquoted_empty: false,
            end,
        });
    }

    let mut text = String::new();
    let end = loop {
        match chars.next() {
            None => break CsvFieldEnd::Input,
            Some('\n') => break CsvFieldEnd::RecordEnd,
            Some('\r') if chars.peek() == Some(&'\n') => {
                chars.next();
                break CsvFieldEnd::RecordEnd;
            }
            Some(character) if character == delimiter => break CsvFieldEnd::Delimiter,
            Some(character) => text.push(character),
        }
    };
    let trimmed = text.trim();
    Ok(CsvField {
        cell: if trimmed == "\\N" {
            None
        } else {
            Some(trimmed.to_string())
        },
        unquoted_empty: trimmed.is_empty(),
        end,
    })
}

fn read_quoted_csv_text(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> Result<String, CsvError> {
    let mut text = String::new();
    loop {
        match chars.next().ok_or(CsvError::UnterminatedQuote)? {
            '"' if chars.peek() == Some(&'"') => {
                chars.next();
                text.push('"');
            }
            '"' => return Ok(text),
            character => text.push(character),
        }
    }
}

/// The parenthesised column list from a header record. A header has no NULL, so an unquoted
/// `\N` names the column literally.
fn csv_column_list(header: &[CsvCell]) -> String {
    header
        .iter()
        .map(|cell| connection_panel::quoted_identifier(cell.as_deref().unwrap_or("\\N")))
        .collect::<Vec<_>>()
        .join(", ")
}

/// One multi-row INSERT for every data record, so the import is atomic on its own. `None` when
/// there are no data records. Empty fields are empty text, not NULL.
pub(crate) fn csv_insert_statement(
    table_sql: &str,
    records: &[Vec<CsvCell>],
) -> Result<Option<String>, CsvError> {
    let Some((header, data_records)) = records.split_first() else {
        return Ok(None);
    };
    if data_records.is_empty() {
        return Ok(None);
    }
    let mut value_rows = Vec::with_capacity(data_records.len());
    for (index, record) in data_records.iter().enumerate() {
        if record.len() != header.len() {
            return Err(CsvError::RaggedRow {
                record: index + 2,
                found: record.len(),
                expected: header.len(),
            });
        }
        let values = record
            .iter()
            .map(|cell| match cell {
                Some(text) => connection_panel::sql_string_literal(text),
                None => "NULL".to_string(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        value_rows.push(format!("({values})"));
    }
    Ok(Some(format!(
        "INSERT INTO {table_sql} ({}) VALUES\n    {};",
        csv_column_list(header),
        value_rows.join(",\n    ")
    )))
}

/// Import CSV data from the clipboard and execute the INSERT statements directly.
/// Reads the target table name from the editor selection.
pub(crate) fn import_csv_execute_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(clipboard) = cx.read_from_clipboard() else {
        tracing::warn!("ImportCsvExecute: clipboard is empty");
        return;
    };
    let Some(text) = clipboard.text() else {
        tracing::warn!("ImportCsvExecute: clipboard has no text content");
        return;
    };
    if text.trim().is_empty() {
        tracing::warn!("ImportCsvExecute: clipboard text is empty");
        return;
    }

    // Read table name from editor selection
    let table_name = workspace
        .active_item(cx)
        .and_then(|item| item.act_as::<Editor>(cx))
        .and_then(|editor| get_sql_from_editor(&editor, cx))
        .unwrap_or_else(|| "your_table".to_string());
    let table_name = table_name.trim().to_string();
    let Some(table_sql) = connection_panel::qualified_name_sql(&table_name) else {
        show_result_message(
            workspace,
            "Select a table name on one line to import into",
            window,
            cx,
        );
        return;
    };

    let parsed = parse_csv_records(&text, csv_delimiter(&text))
        .and_then(|records| csv_insert_statement(&table_sql, &records));
    let statements = match parsed {
        Ok(Some(statement)) => vec![statement],
        Ok(None) => return,
        Err(error) => {
            show_result_message(workspace, &error.to_string(), window, cx);
            return;
        }
    };

    let active_editor = workspace
        .active_item(cx)
        .and_then(|item| item.act_as::<Editor>(cx));
    let target = match resolve_editor_target(
        workspace,
        active_editor.as_ref(),
        import_csv_execute_action,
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

    workspace.open_panel::<ResultPanel>(window, cx);
    let Some(result_panel) = workspace.panel::<ResultPanel>(cx) else {
        return;
    };
    let confirmed_statements = statements.clone();
    run_with_confirmation(&statements, environment, false, window, cx, move |app| {
        result_panel.update(app, |panel, cx| {
            panel.run_statements(confirmed_statements, session, runtime, None, cx);
        });
    });
}
