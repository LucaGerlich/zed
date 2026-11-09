use std::collections::HashSet;

use anyhow::Context as _;
use pgblade_core::result::{CellValue, ColumnMeta};
use pgblade_core::sql_quote::{quote_identifier, string_literal};

/// JSON readers that hold numbers as doubles only keep integers up to 2^53 - 1 exactly.
const MAX_EXACT_JSON_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopyFormat {
    Tsv,
    Csv,
    Json,
    Markdown,
    SqlInsert,
    SqlInList,
}

pub(crate) const COPY_AS_CHOICES: [(&str, CopyFormat); 6] = [
    ("CSV", CopyFormat::Csv),
    ("TSV", CopyFormat::Tsv),
    ("JSON", CopyFormat::Json),
    ("Markdown", CopyFormat::Markdown),
    ("SQL INSERT", CopyFormat::SqlInsert),
    ("SQL IN list", CopyFormat::SqlInList),
];

pub(crate) struct CopyInput<'a> {
    pub(crate) columns: &'a [ColumnMeta],
    pub(crate) rows: &'a [Vec<CellValue>],
    /// Copied in the order given, which is the visible order.
    pub(crate) row_indices: &'a [usize],
    pub(crate) column: Option<usize>,
    pub(crate) source_table: Option<&'a (String, String)>,
}

pub(crate) fn format_rows(format: CopyFormat, input: &CopyInput<'_>) -> anyhow::Result<String> {
    match format {
        CopyFormat::Tsv => Ok(delimited(input, "\t", "\n", tsv_escape)),
        CopyFormat::Csv => Ok(delimited(input, ",", "\r\n", csv_escape)),
        CopyFormat::Json => json_array(input),
        CopyFormat::Markdown => Ok(markdown_table(input)),
        CopyFormat::SqlInsert => sql_insert(input),
        CopyFormat::SqlInList => Ok(sql_in_list(input)),
    }
}

pub(crate) fn cell_text(cell: &CellValue) -> String {
    match cell {
        CellValue::Null => String::new(),
        other => text_of(other),
    }
}

/// Unsupported types become a bare NULL, never the server-supplied type name, which could
/// otherwise break out of a comment.
pub(crate) fn sql_literal(cell: &CellValue) -> String {
    match cell {
        CellValue::Null | CellValue::Unsupported { .. } => "NULL".to_string(),
        CellValue::Boolean(value) => value.to_string(),
        CellValue::Integer(value) => value.to_string(),
        CellValue::Float(value) => float_literal(*value),
        CellValue::Numeric(text) => numeric_literal(text),
        CellValue::Bytes(bytes) => {
            let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            format!(r"E'\\x{hex}'::bytea")
        }
        CellValue::Json(text) => format!("{}::jsonb", string_literal(text)),
        CellValue::Array(items) => string_literal(&array_literal(items)),
        CellValue::Text(text)
        | CellValue::Timestamp(text)
        | CellValue::Date(text)
        | CellValue::Time(text)
        | CellValue::Uuid(text)
        | CellValue::Interval(text) => string_literal(text),
    }
}

fn selected_rows<'a>(input: &CopyInput<'a>) -> Vec<&'a Vec<CellValue>> {
    input
        .row_indices
        .iter()
        .filter_map(|&index| input.rows.get(index))
        .collect()
}

fn delimited(
    input: &CopyInput<'_>,
    separator: &str,
    line_end: &str,
    escape: fn(&str) -> String,
) -> String {
    let mut output = delimited_header(input.columns, separator, line_end, escape);
    for row in selected_rows(input) {
        output.push_str(&delimited_row(row, separator, line_end, escape));
    }
    output
}

/// The header line of a delimited text, one escaped column name per field.
pub(crate) fn delimited_header(
    columns: &[ColumnMeta],
    separator: &str,
    line_end: &str,
    escape: fn(&str) -> String,
) -> String {
    let header: Vec<String> = columns.iter().map(|column| escape(&column.name)).collect();
    format!("{}{line_end}", header.join(separator))
}

/// One data line of a delimited text. NULL is an empty field.
pub(crate) fn delimited_row(
    row: &[CellValue],
    separator: &str,
    line_end: &str,
    escape: fn(&str) -> String,
) -> String {
    let fields: Vec<String> = row
        .iter()
        .map(|cell| match cell {
            CellValue::Null => String::new(),
            other => escape(&text_of(other)),
        })
        .collect();
    format!("{}{line_end}", fields.join(separator))
}

/// Backslash is escaped first, so the escapes added for tabs and line breaks are not doubled.
pub(crate) fn tsv_escape(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

pub(crate) fn csv_escape(text: &str) -> String {
    if text.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

fn json_array(input: &CopyInput<'_>) -> anyhow::Result<String> {
    let names = unique_column_names(input.columns);
    let objects: Vec<serde_json::Value> = selected_rows(input)
        .into_iter()
        .map(|row| json_object(&names, row))
        .collect();
    serde_json::to_string_pretty(&objects).context("failed to build the JSON copy")
}

/// One JSON object per row, keyed by the names from `unique_column_names`.
pub(crate) fn json_object(names: &[String], row: &[CellValue]) -> serde_json::Value {
    let object: serde_json::Map<String, serde_json::Value> = names
        .iter()
        .zip(row.iter())
        .map(|(name, cell)| (name.clone(), json_value(cell)))
        .collect();
    serde_json::Value::Object(object)
}

/// A join can return two columns with one name, and a JSON object keeps one value per key. The
/// first keeps its name and later repeats get the lowest free `_n` suffix, where a suffix that
/// is a real column name is skipped.
pub(crate) fn unique_column_names(columns: &[ColumnMeta]) -> Vec<String> {
    let real_names: HashSet<&str> = columns.iter().map(|column| column.name.as_str()).collect();
    let mut assigned: HashSet<String> = HashSet::new();
    let mut names = Vec::with_capacity(columns.len());
    for column in columns {
        let name = if assigned.contains(&column.name) {
            let mut suffix = 2;
            loop {
                let candidate = format!("{}_{suffix}", column.name);
                if !real_names.contains(candidate.as_str()) && !assigned.contains(&candidate) {
                    break candidate;
                }
                suffix += 1;
            }
        } else {
            column.name.clone()
        };
        assigned.insert(name.clone());
        names.push(name);
    }
    names
}

/// Numbers become JSON numbers only when exact. Numeric values and larger integers become
/// strings, and Json values are embedded when they parse.
pub(crate) fn json_value(cell: &CellValue) -> serde_json::Value {
    match cell {
        CellValue::Null => serde_json::Value::Null,
        CellValue::Boolean(value) => serde_json::Value::Bool(*value),
        CellValue::Integer(value) if value.unsigned_abs() <= MAX_EXACT_JSON_INTEGER => {
            serde_json::Value::from(*value)
        }
        CellValue::Float(value) => serde_json::Number::from_f64(*value).map_or_else(
            || serde_json::Value::String(text_of(cell)),
            serde_json::Value::Number,
        ),
        CellValue::Json(text) => {
            serde_json::from_str(text).unwrap_or_else(|_| serde_json::Value::String(text.clone()))
        }
        CellValue::Array(items) => serde_json::Value::Array(items.iter().map(json_value).collect()),
        other => serde_json::Value::String(text_of(other)),
    }
}

fn markdown_table(input: &CopyInput<'_>) -> String {
    if input.columns.is_empty() {
        return String::new();
    }
    let mut output = markdown_header(input.columns);
    for row in selected_rows(input) {
        output.push_str(&markdown_row(row));
    }
    output
}

/// The header and divider lines. A table without columns has no lines at all.
pub(crate) fn markdown_header(columns: &[ColumnMeta]) -> String {
    if columns.is_empty() {
        return String::new();
    }
    let header: Vec<String> = columns
        .iter()
        .map(|column| markdown_escape(&column.name))
        .collect();
    let divider = vec!["---"; columns.len()];
    format!("| {} |\n| {} |\n", header.join(" | "), divider.join(" | "))
}

/// One data line of a Markdown table. NULL is shown as the word NULL.
pub(crate) fn markdown_row(row: &[CellValue]) -> String {
    let cells: Vec<String> = row
        .iter()
        .map(|cell| match cell {
            CellValue::Null => "NULL".to_string(),
            other => markdown_escape(&text_of(other)),
        })
        .collect();
    format!("| {} |\n", cells.join(" | "))
}

/// A pipe would end the cell, and a line break would end the row, so both are escaped.
fn markdown_escape(text: &str) -> String {
    text.replace('|', "\\|")
        .replace("\r\n", "<br>")
        .replace(['\n', '\r'], "<br>")
}

fn sql_insert(input: &CopyInput<'_>) -> anyhow::Result<String> {
    let rows = selected_rows(input);
    if input.columns.is_empty() || rows.is_empty() {
        return Ok(String::new());
    }
    let (prefix, table) = insert_target(input.source_table);
    let row_slices: Vec<&[CellValue]> = rows.iter().map(|row| row.as_slice()).collect();
    Ok(format!(
        "{prefix}{}",
        insert_statement(input.columns, &row_slices, &table)?
    ))
}

/// The comment and target table for INSERT statements. Without a known source table, the
/// comment asks the user to name the target.
pub(crate) fn insert_target(source_table: Option<&(String, String)>) -> (String, String) {
    match source_table {
        Some((schema, table)) => (
            String::new(),
            format!("{}.{}", quote_identifier(schema), quote_identifier(table)),
        ),
        None => (
            "-- replace \"table_name\" with the target table\n".to_string(),
            quote_identifier("table_name"),
        ),
    }
}

/// One INSERT statement for `rows`. A column is left out when any row holds an unsupported
/// value in it, so every row of the statement lines up with the same column list.
pub(crate) fn insert_statement(
    columns: &[ColumnMeta],
    rows: &[&[CellValue]],
    table: &str,
) -> anyhow::Result<String> {
    let kept: Vec<usize> = (0..columns.len())
        .filter(|&index| {
            !rows
                .iter()
                .any(|row| matches!(row.get(index), Some(CellValue::Unsupported { .. })))
        })
        .collect();
    if kept.is_empty() {
        anyhow::bail!("No column can be inserted: every value is of an unsupported type.");
    }
    let names: Vec<String> = kept
        .iter()
        .filter_map(|&index| columns.get(index))
        .map(|column| quote_identifier(&column.name))
        .collect();
    let values: Vec<String> = rows
        .iter()
        .map(|row| {
            let literals: Vec<String> = kept
                .iter()
                .map(|&index| {
                    row.get(index)
                        .map_or_else(|| "NULL".to_string(), sql_literal)
                })
                .collect();
            format!("    ({})", literals.join(", "))
        })
        .collect();
    Ok(format!(
        "INSERT INTO {table} ({})\nVALUES\n{};\n",
        names.join(", "),
        values.join(",\n")
    ))
}

fn sql_in_list(input: &CopyInput<'_>) -> String {
    let Some(column) = input.column else {
        return String::new();
    };
    let literals: Vec<String> = selected_rows(input)
        .into_iter()
        .filter_map(|row| row.get(column))
        .filter(|cell| !matches!(cell, CellValue::Null | CellValue::Unsupported { .. }))
        .map(sql_literal)
        .collect();
    if literals.is_empty() {
        String::new()
    } else {
        format!("({})", literals.join(", "))
    }
}

fn text_of(cell: &CellValue) -> String {
    match cell {
        CellValue::Float(value) if value.is_nan() => "NaN".to_string(),
        CellValue::Float(value) if value.is_infinite() && value.is_sign_positive() => {
            "Infinity".to_string()
        }
        CellValue::Float(value) if value.is_infinite() => "-Infinity".to_string(),
        other => other.display(),
    }
}

/// Non-finite floats have no bare SQL spelling, so they are quoted with PostgreSQL's names.
fn float_literal(value: f64) -> String {
    if value.is_nan() || value.is_infinite() {
        format!("'{}'", text_of(&CellValue::Float(value)))
    } else {
        value.to_string()
    }
}

/// Anything other than a plain decimal is quoted, so the server reads it as a string literal
/// rather than a column reference.
fn numeric_literal(text: &str) -> String {
    if is_plain_decimal(text) {
        text.to_string()
    } else {
        string_literal(text)
    }
}

fn is_plain_decimal(text: &str) -> bool {
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let all_digits =
        |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    match unsigned.split_once('.') {
        Some((whole, fraction)) => all_digits(whole) && all_digits(fraction),
        None => all_digits(unsigned),
    }
}

/// Elements are double-quoted with `\` and `"` escaped, and nested arrays keep their braces.
fn array_literal(items: &[CellValue]) -> String {
    let elements: Vec<String> = items.iter().map(array_element).collect();
    format!("{{{}}}", elements.join(","))
}

fn array_element(cell: &CellValue) -> String {
    match cell {
        CellValue::Null | CellValue::Unsupported { .. } => "NULL".to_string(),
        CellValue::Array(items) => array_literal(items),
        other => {
            let escaped = text_of(other).replace('\\', "\\\\").replace('"', "\\\"");
            format!("\"{escaped}\"")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy_text(format: CopyFormat, input: &CopyInput<'_>) -> String {
        format_rows(format, input).expect("copy formats")
    }

    fn column(name: &str) -> ColumnMeta {
        ColumnMeta {
            name: name.to_string(),
            type_name: "text".to_string(),
            nullable: true,
        }
    }

    fn text(value: &str) -> CellValue {
        CellValue::Text(value.to_string())
    }

    fn input<'a>(
        columns: &'a [ColumnMeta],
        rows: &'a [Vec<CellValue>],
        row_indices: &'a [usize],
    ) -> CopyInput<'a> {
        CopyInput {
            columns,
            rows,
            row_indices,
            column: None,
            source_table: None,
        }
    }

    #[test]
    fn csv_quotes_fields_with_commas_quotes_and_line_breaks() {
        let columns = [column("a"), column("b"), column("c")];
        let rows = vec![
            vec![text("x,y"), text("say \"hi\""), text("line1\nline2")],
            vec![text("a\rb"), CellValue::Null, text("plain")],
        ];
        let copied = copy_text(CopyFormat::Csv, &input(&columns, &rows, &[0, 1]));
        assert_eq!(
            copied,
            "a,b,c\r\n\"x,y\",\"say \"\"hi\"\"\",\"line1\nline2\"\r\n\"a\rb\",,plain\r\n"
        );
    }

    #[test]
    fn tsv_escapes_tabs_newlines_and_backslashes() {
        let columns = [column("a"), column("b")];
        let rows = vec![
            vec![text("tab\there"), text("new\nline")],
            vec![text("back\\slash"), text("cr\rend")],
        ];
        let copied = copy_text(CopyFormat::Tsv, &input(&columns, &rows, &[0, 1]));
        assert_eq!(
            copied,
            "a\tb\ntab\\there\tnew\\nline\nback\\\\slash\tcr\\rend\n"
        );
    }

    #[test]
    fn tsv_and_csv_write_null_as_an_empty_field() {
        let columns = [column("a"), column("b")];
        let rows = vec![vec![CellValue::Null, text("x")]];
        assert_eq!(
            copy_text(CopyFormat::Tsv, &input(&columns, &rows, &[0])),
            "a\tb\n\tx\n"
        );
        assert_eq!(
            copy_text(CopyFormat::Csv, &input(&columns, &rows, &[0])),
            "a,b\r\n,x\r\n"
        );
    }

    #[test]
    fn markdown_escapes_pipes_and_turns_line_breaks_into_br() {
        let columns = [column("name"), column("note")];
        let rows = vec![
            vec![text("a|b"), text("line1\nline2")],
            vec![CellValue::Null, text("x\r\ny")],
        ];
        let copied = copy_text(CopyFormat::Markdown, &input(&columns, &rows, &[0, 1]));
        assert_eq!(
            copied,
            "| name | note |\n| --- | --- |\n| a\\|b | line1<br>line2 |\n| NULL | x<br>y |\n"
        );
    }

    #[test]
    fn json_maps_scalars_to_native_json_types() {
        let columns = [
            column("id"),
            column("flag"),
            column("ratio"),
            column("missing"),
        ];
        let rows = vec![vec![
            CellValue::Integer(42),
            CellValue::Boolean(true),
            CellValue::Float(1.5),
            CellValue::Null,
        ]];
        let copied = copy_text(CopyFormat::Json, &input(&columns, &rows, &[0]));
        let parsed: serde_json::Value = serde_json::from_str(&copied).expect("valid JSON");
        assert_eq!(
            parsed,
            serde_json::json!([{"id": 42, "flag": true, "ratio": 1.5, "missing": null}])
        );
    }

    #[test]
    fn json_keeps_big_integers_and_numeric_values_exact_as_strings() {
        let columns = [column("big"), column("precise")];
        let rows = vec![
            vec![
                CellValue::Integer(9_007_199_254_740_993),
                CellValue::Numeric("12345678901234567890.123456789".to_string()),
            ],
            vec![
                CellValue::Integer(9_007_199_254_740_991),
                CellValue::Numeric("1.50".to_string()),
            ],
        ];
        let copied = copy_text(CopyFormat::Json, &input(&columns, &rows, &[0, 1]));
        let parsed: serde_json::Value = serde_json::from_str(&copied).expect("valid JSON");
        assert_eq!(
            parsed,
            serde_json::json!([
                {"big": "9007199254740993", "precise": "12345678901234567890.123456789"},
                {"big": 9007199254740991i64, "precise": "1.50"}
            ])
        );
    }

    #[test]
    fn json_embeds_valid_json_and_keeps_invalid_json_as_text() {
        let columns = [column("doc"), column("broken")];
        let rows = vec![vec![
            CellValue::Json("{\"a\":[1,2]}".to_string()),
            CellValue::Json("{oops".to_string()),
        ]];
        let copied = copy_text(CopyFormat::Json, &input(&columns, &rows, &[0]));
        let parsed: serde_json::Value = serde_json::from_str(&copied).expect("valid JSON");
        assert_eq!(
            parsed,
            serde_json::json!([{"doc": {"a": [1, 2]}, "broken": "{oops"}])
        );
    }

    #[test]
    fn json_writes_bytea_as_a_hex_string_and_non_finite_floats_as_text() {
        let columns = [column("bin"), column("nan"), column("inf")];
        let rows = vec![vec![
            CellValue::Bytes(vec![0xde, 0xad, 0xbe, 0xef]),
            CellValue::Float(f64::NAN),
            CellValue::Float(f64::INFINITY),
        ]];
        let copied = copy_text(CopyFormat::Json, &input(&columns, &rows, &[0]));
        let parsed: serde_json::Value = serde_json::from_str(&copied).expect("valid JSON");
        assert_eq!(
            parsed,
            serde_json::json!([{"bin": "\\xdeadbeef", "nan": "NaN", "inf": "Infinity"}])
        );
    }

    #[test]
    fn json_turns_arrays_into_nested_arrays() {
        let columns = [column("tags")];
        let rows = vec![vec![CellValue::Array(vec![
            CellValue::Integer(1),
            CellValue::Null,
            text("x"),
        ])]];
        let copied = copy_text(CopyFormat::Json, &input(&columns, &rows, &[0]));
        let parsed: serde_json::Value = serde_json::from_str(&copied).expect("valid JSON");
        assert_eq!(parsed, serde_json::json!([{"tags": [1, null, "x"]}]));
    }

    #[test]
    fn bytea_is_hex_in_text_formats_and_a_bytea_cast_in_sql() {
        let columns = [column("bin")];
        let rows = vec![vec![CellValue::Bytes(vec![0xde, 0xad])]];
        assert_eq!(
            copy_text(CopyFormat::Csv, &input(&columns, &rows, &[0])),
            "bin\r\n\\xdead\r\n"
        );
        assert_eq!(
            copy_text(CopyFormat::Tsv, &input(&columns, &rows, &[0])),
            "bin\n\\\\xdead\n"
        );
        assert_eq!(
            sql_literal(&CellValue::Bytes(vec![0xde, 0xad])),
            "E'\\\\xdead'::bytea"
        );
    }

    #[test]
    fn unicode_passes_through_text_formats_unchanged() {
        let columns = [column("text")];
        let rows = vec![vec![text("héllo 🦀")], vec![text("日本, \"語\"")]];
        assert_eq!(
            copy_text(CopyFormat::Tsv, &input(&columns, &rows, &[0, 1])),
            "text\nhéllo 🦀\n日本, \"語\"\n"
        );
        assert_eq!(
            copy_text(CopyFormat::Csv, &input(&columns, &rows, &[0, 1])),
            "text\r\nhéllo 🦀\r\n\"日本, \"\"語\"\"\"\r\n"
        );
    }

    #[test]
    fn empty_selection_writes_headers_only_and_no_statements() {
        let columns = [column("a"), column("b")];
        let rows = vec![vec![text("x"), text("y")]];
        assert_eq!(
            copy_text(CopyFormat::Tsv, &input(&columns, &rows, &[])),
            "a\tb\n"
        );
        assert_eq!(
            copy_text(CopyFormat::Csv, &input(&columns, &rows, &[])),
            "a,b\r\n"
        );
        assert_eq!(
            copy_text(CopyFormat::Markdown, &input(&columns, &rows, &[])),
            "| a | b |\n| --- | --- |\n"
        );
        assert_eq!(
            copy_text(CopyFormat::Json, &input(&columns, &rows, &[])),
            "[]"
        );
        assert_eq!(
            copy_text(CopyFormat::SqlInsert, &input(&columns, &rows, &[])),
            ""
        );
        assert_eq!(
            copy_text(CopyFormat::SqlInList, &input(&columns, &rows, &[])),
            ""
        );
        assert_eq!(
            copy_text(CopyFormat::Tsv, &input(&columns, &rows, &[7])),
            "a\tb\n"
        );
    }

    #[test]
    fn sql_insert_targets_the_source_table_when_known() {
        let columns = [column("id"), column("name")];
        let rows = vec![
            vec![CellValue::Integer(1), text("o'brien")],
            vec![CellValue::Null, text("x")],
        ];
        let source = ("public".to_string(), "people".to_string());
        let copy = CopyInput {
            source_table: Some(&source),
            ..input(&columns, &rows, &[0, 1])
        };
        assert_eq!(
            copy_text(CopyFormat::SqlInsert, &copy),
            "INSERT INTO \"public\".\"people\" (\"id\", \"name\")\nVALUES\n    (1, 'o''brien'),\n    (NULL, 'x');\n"
        );
    }

    #[test]
    fn sql_insert_marks_a_placeholder_table_when_the_source_is_unknown() {
        let columns = [column("id"), column("name")];
        let rows = vec![vec![CellValue::Integer(1), text("x")]];
        assert_eq!(
            copy_text(CopyFormat::SqlInsert, &input(&columns, &rows, &[0])),
            "-- replace \"table_name\" with the target table\nINSERT INTO \"table_name\" (\"id\", \"name\")\nVALUES\n    (1, 'x');\n"
        );
    }

    #[test]
    fn sql_literals_quote_strings_and_double_backslashes_in_escape_form() {
        assert_eq!(sql_literal(&text("o'brien")), "'o''brien'");
        assert_eq!(sql_literal(&text("a\\b")), "E'a\\\\b'");
        assert_eq!(sql_literal(&text("x' OR '1'='1")), "'x'' OR ''1''=''1'");
    }

    #[test]
    fn sql_literals_cast_json_and_keep_scalars_bare_or_quoted() {
        assert_eq!(
            sql_literal(&CellValue::Json("{\"a\":1}".to_string())),
            "'{\"a\":1}'::jsonb"
        );
        assert_eq!(sql_literal(&CellValue::Boolean(true)), "true");
        assert_eq!(sql_literal(&CellValue::Integer(-7)), "-7");
        assert_eq!(sql_literal(&CellValue::Float(2.5)), "2.5");
        assert_eq!(sql_literal(&CellValue::Float(f64::INFINITY)), "'Infinity'");
        assert_eq!(sql_literal(&CellValue::Null), "NULL");
        assert_eq!(
            sql_literal(&CellValue::Unsupported {
                type_name: "money".to_string()
            }),
            "NULL"
        );
    }

    #[test]
    fn sql_array_literal_escapes_elements() {
        assert_eq!(
            sql_literal(&CellValue::Array(
                vec![CellValue::Integer(1), text("a\"b"),]
            )),
            "E'{\"1\",\"a\\\\\"b\"}'"
        );
    }

    #[test]
    fn big_numeric_precision_survives_every_text_and_sql_format() {
        let columns = [column("n")];
        let precise = "12345678901234567890.0001";
        let rows = vec![vec![CellValue::Numeric(precise.to_string())]];
        assert_eq!(
            copy_text(CopyFormat::Tsv, &input(&columns, &rows, &[0])),
            format!("n\n{precise}\n")
        );
        assert_eq!(
            copy_text(CopyFormat::Csv, &input(&columns, &rows, &[0])),
            format!("n\r\n{precise}\r\n")
        );
        assert_eq!(
            sql_literal(&CellValue::Numeric(precise.to_string())),
            precise
        );
        assert_eq!(sql_literal(&CellValue::Numeric("1e5".to_string())), "'1e5'");
        assert_eq!(sql_literal(&CellValue::Numeric("NaN".to_string())), "'NaN'");
    }

    #[test]
    fn sql_in_list_uses_the_selected_column_and_skips_nulls() {
        let columns = [column("id"), column("name")];
        let rows = vec![
            vec![CellValue::Integer(1), text("a")],
            vec![CellValue::Null, text("b")],
            vec![CellValue::Integer(3), text("o'x")],
        ];
        let by_id = CopyInput {
            column: Some(0),
            ..input(&columns, &rows, &[0, 1, 2])
        };
        assert_eq!(copy_text(CopyFormat::SqlInList, &by_id), "(1, 3)");
        let by_name = CopyInput {
            column: Some(1),
            ..input(&columns, &rows, &[0, 1, 2])
        };
        assert_eq!(
            copy_text(CopyFormat::SqlInList, &by_name),
            "('a', 'b', 'o''x')"
        );
    }

    #[test]
    fn sql_in_list_without_a_column_or_values_is_empty() {
        let columns = [column("id")];
        let rows = vec![vec![CellValue::Null]];
        let no_column = input(&columns, &rows, &[0]);
        assert_eq!(copy_text(CopyFormat::SqlInList, &no_column), "");
        let all_null = CopyInput {
            column: Some(0),
            ..input(&columns, &rows, &[0])
        };
        assert_eq!(copy_text(CopyFormat::SqlInList, &all_null), "");
    }

    #[test]
    fn cell_text_is_the_raw_value_and_null_is_empty() {
        assert_eq!(cell_text(&text("line\nbreak")), "line\nbreak");
        assert_eq!(cell_text(&CellValue::Null), "");
        assert_eq!(cell_text(&CellValue::Integer(12)), "12");
        assert_eq!(cell_text(&CellValue::Bytes(vec![0xab])), "\\xab");
    }

    #[test]
    fn json_keeps_duplicate_column_names_apart() {
        let columns = [column("id"), column("name"), column("id")];
        let rows = vec![vec![
            CellValue::Integer(1),
            text("x"),
            CellValue::Integer(2),
        ]];
        let copied = copy_text(CopyFormat::Json, &input(&columns, &rows, &[0]));
        let parsed: serde_json::Value = serde_json::from_str(&copied).expect("valid JSON");
        assert_eq!(
            parsed,
            serde_json::json!([{"id": 1, "name": "x", "id_2": 2}])
        );
    }

    #[test]
    fn json_suffix_skips_a_real_column_name_that_already_exists() {
        let columns = [column("id"), column("id_2"), column("id")];
        let rows = vec![vec![
            CellValue::Integer(1),
            CellValue::Integer(5),
            CellValue::Integer(2),
        ]];
        let copied = copy_text(CopyFormat::Json, &input(&columns, &rows, &[0]));
        let parsed: serde_json::Value = serde_json::from_str(&copied).expect("valid JSON");
        assert_eq!(parsed, serde_json::json!([{"id": 1, "id_2": 5, "id_3": 2}]));
    }

    #[test]
    fn sql_insert_leaves_out_columns_with_unsupported_values() {
        let columns = [column("id"), column("money")];
        let rows = vec![
            vec![
                CellValue::Integer(1),
                CellValue::Unsupported {
                    type_name: "money".to_string(),
                },
            ],
            vec![
                CellValue::Integer(2),
                CellValue::Unsupported {
                    type_name: "money".to_string(),
                },
            ],
        ];
        assert_eq!(
            copy_text(CopyFormat::SqlInsert, &input(&columns, &rows, &[0, 1])),
            "-- replace \"table_name\" with the target table\nINSERT INTO \"table_name\" (\"id\")\nVALUES\n    (1),\n    (2);\n"
        );
    }

    #[test]
    fn sql_insert_refuses_when_every_column_is_unsupported() {
        let columns = [column("money")];
        let rows = vec![vec![CellValue::Unsupported {
            type_name: "money".to_string(),
        }]];
        let error = format_rows(CopyFormat::SqlInsert, &input(&columns, &rows, &[0]))
            .expect_err("no INSERT can be built");
        assert!(error.to_string().contains("No column can be inserted"));
    }
}
