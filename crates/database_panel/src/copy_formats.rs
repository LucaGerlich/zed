//! Text formats for copying grid rows and cells. Every format is a pure function of the grid's
//! columns, its rows, the chosen row indices and an optional column, so the result panel and the
//! table data editor produce the same text.

use pgblade_core::result::{CellValue, ColumnMeta};
use pgblade_core::sql_quote::{quote_identifier, string_literal};

/// Largest integer that a JSON reader holding numbers as doubles stores exactly (2^53 - 1).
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

/// The labels of the "Copy as" menus, with the format each one copies.
pub(crate) const COPY_AS_CHOICES: [(&str, CopyFormat); 6] = [
    ("CSV", CopyFormat::Csv),
    ("TSV", CopyFormat::Tsv),
    ("JSON", CopyFormat::Json),
    ("Markdown", CopyFormat::Markdown),
    ("SQL INSERT", CopyFormat::SqlInsert),
    ("SQL IN list", CopyFormat::SqlInList),
];

/// What a copy reads from the grid. `row_indices` index into `rows` and are copied in the order
/// given, which is the visible order. `column` is used only by `SqlInList`.
pub(crate) struct CopyInput<'a> {
    pub(crate) columns: &'a [ColumnMeta],
    pub(crate) rows: &'a [Vec<CellValue>],
    pub(crate) row_indices: &'a [usize],
    pub(crate) column: Option<usize>,
    pub(crate) source_table: Option<&'a (String, String)>,
}

pub(crate) fn format_rows(format: CopyFormat, input: &CopyInput<'_>) -> String {
    match format {
        CopyFormat::Tsv => delimited(input, "\t", "\n", tsv_escape),
        CopyFormat::Csv => delimited(input, ",", "\r\n", csv_escape),
        CopyFormat::Json => json_array(input),
        CopyFormat::Markdown => markdown_table(input),
        CopyFormat::SqlInsert => sql_insert(input),
        CopyFormat::SqlInList => sql_in_list(input),
    }
}

/// The text of a single cell as Cmd+C copies it: the raw value, with NULL as nothing.
pub(crate) fn cell_text(cell: &CellValue) -> String {
    match cell {
        CellValue::Null => String::new(),
        other => text_of(other),
    }
}

/// The SQL literal for a cell. Unsupported types become a bare NULL, never the server-supplied
/// type name, which could otherwise break out of a comment.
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

/// The rows to copy, in the order given. Indices outside `rows` are skipped.
fn selected_rows<'a>(input: &CopyInput<'a>) -> Vec<&'a Vec<CellValue>> {
    input
        .row_indices
        .iter()
        .filter_map(|&index| input.rows.get(index))
        .collect()
}

/// Header line, then one line per row, with NULL as an empty field.
fn delimited(
    input: &CopyInput<'_>,
    separator: &str,
    line_end: &str,
    escape: fn(&str) -> String,
) -> String {
    let mut output = String::new();
    let header: Vec<String> = input
        .columns
        .iter()
        .map(|column| escape(&column.name))
        .collect();
    output.push_str(&header.join(separator));
    output.push_str(line_end);
    for row in selected_rows(input) {
        let fields: Vec<String> = row
            .iter()
            .map(|cell| match cell {
                CellValue::Null => String::new(),
                other => escape(&text_of(other)),
            })
            .collect();
        output.push_str(&fields.join(separator));
        output.push_str(line_end);
    }
    output
}

/// Escapes backslash first, so the escapes added for tabs and line breaks are not doubled.
fn tsv_escape(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

/// RFC 4180: a field containing a comma, a quote or a line break is wrapped in quotes, and its
/// inner quotes are doubled.
fn csv_escape(text: &str) -> String {
    if text.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

fn json_array(input: &CopyInput<'_>) -> String {
    let objects: Vec<serde_json::Value> = selected_rows(input)
        .into_iter()
        .map(|row| {
            let object: serde_json::Map<String, serde_json::Value> = input
                .columns
                .iter()
                .zip(row.iter())
                .map(|(column, cell)| (column.name.clone(), json_value(cell)))
                .collect();
            serde_json::Value::Object(object)
        })
        .collect();
    serde_json::to_string_pretty(&objects).unwrap_or_default()
}

/// Numbers stay JSON numbers only when every JSON reader keeps them exactly. Numeric values and
/// larger integers become strings. Json values are embedded when they parse.
fn json_value(cell: &CellValue) -> serde_json::Value {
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
    let header: Vec<String> = input
        .columns
        .iter()
        .map(|column| markdown_escape(&column.name))
        .collect();
    let divider = vec!["---"; input.columns.len()];
    let mut output = format!("| {} |\n| {} |\n", header.join(" | "), divider.join(" | "));
    for row in selected_rows(input) {
        let cells: Vec<String> = row
            .iter()
            .map(|cell| match cell {
                CellValue::Null => "NULL".to_string(),
                other => markdown_escape(&text_of(other)),
            })
            .collect();
        output.push_str(&format!("| {} |\n", cells.join(" | ")));
    }
    output
}

/// A pipe would end the cell, and a line break would end the row, so both are escaped.
fn markdown_escape(text: &str) -> String {
    text.replace('|', "\\|")
        .replace("\r\n", "<br>")
        .replace(['\n', '\r'], "<br>")
}

/// One multi-row INSERT. Without a known source table the target is a marked placeholder.
fn sql_insert(input: &CopyInput<'_>) -> String {
    let rows = selected_rows(input);
    if input.columns.is_empty() || rows.is_empty() {
        return String::new();
    }
    let (prefix, table) = match input.source_table {
        Some((schema, table)) => (
            String::new(),
            format!("{}.{}", quote_identifier(schema), quote_identifier(table)),
        ),
        None => (
            "-- replace \"table_name\" with the target table\n".to_string(),
            quote_identifier("table_name"),
        ),
    };
    let names: Vec<String> = input
        .columns
        .iter()
        .map(|column| quote_identifier(&column.name))
        .collect();
    let values: Vec<String> = rows
        .iter()
        .map(|row| {
            let literals: Vec<String> = row.iter().map(sql_literal).collect();
            format!("    ({})", literals.join(", "))
        })
        .collect();
    format!(
        "{prefix}INSERT INTO {table} ({})\nVALUES\n{};\n",
        names.join(", "),
        values.join(",\n")
    )
}

/// The non-NULL values of the chosen column as a parenthesised list, for `column IN (...)`.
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

/// The display text of a non-NULL value. Floats use PostgreSQL's spellings, not Rust's.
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

/// Only plain decimals go unquoted. Anything else (NaN, Infinity, exponents) is quoted so the
/// server parses it as a string literal rather than a column reference.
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

/// A PostgreSQL array literal. Elements are double-quoted with `\` and `"` escaped, and nested
/// arrays keep their braces. Null and Unsupported elements become the unquoted NULL.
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
        let copied = format_rows(CopyFormat::Csv, &input(&columns, &rows, &[0, 1]));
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
        let copied = format_rows(CopyFormat::Tsv, &input(&columns, &rows, &[0, 1]));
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
            format_rows(CopyFormat::Tsv, &input(&columns, &rows, &[0])),
            "a\tb\n\tx\n"
        );
        assert_eq!(
            format_rows(CopyFormat::Csv, &input(&columns, &rows, &[0])),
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
        let copied = format_rows(CopyFormat::Markdown, &input(&columns, &rows, &[0, 1]));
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
        let copied = format_rows(CopyFormat::Json, &input(&columns, &rows, &[0]));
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
        let copied = format_rows(CopyFormat::Json, &input(&columns, &rows, &[0, 1]));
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
        let copied = format_rows(CopyFormat::Json, &input(&columns, &rows, &[0]));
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
        let copied = format_rows(CopyFormat::Json, &input(&columns, &rows, &[0]));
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
        let copied = format_rows(CopyFormat::Json, &input(&columns, &rows, &[0]));
        let parsed: serde_json::Value = serde_json::from_str(&copied).expect("valid JSON");
        assert_eq!(parsed, serde_json::json!([{"tags": [1, null, "x"]}]));
    }

    #[test]
    fn bytea_is_hex_in_text_formats_and_a_bytea_cast_in_sql() {
        let columns = [column("bin")];
        let rows = vec![vec![CellValue::Bytes(vec![0xde, 0xad])]];
        assert_eq!(
            format_rows(CopyFormat::Csv, &input(&columns, &rows, &[0])),
            "bin\r\n\\xdead\r\n"
        );
        assert_eq!(
            format_rows(CopyFormat::Tsv, &input(&columns, &rows, &[0])),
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
            format_rows(CopyFormat::Tsv, &input(&columns, &rows, &[0, 1])),
            "text\nhéllo 🦀\n日本, \"語\"\n"
        );
        assert_eq!(
            format_rows(CopyFormat::Csv, &input(&columns, &rows, &[0, 1])),
            "text\r\nhéllo 🦀\r\n\"日本, \"\"語\"\"\"\r\n"
        );
    }

    #[test]
    fn empty_selection_writes_headers_only_and_no_statements() {
        let columns = [column("a"), column("b")];
        let rows = vec![vec![text("x"), text("y")]];
        assert_eq!(
            format_rows(CopyFormat::Tsv, &input(&columns, &rows, &[])),
            "a\tb\n"
        );
        assert_eq!(
            format_rows(CopyFormat::Csv, &input(&columns, &rows, &[])),
            "a,b\r\n"
        );
        assert_eq!(
            format_rows(CopyFormat::Markdown, &input(&columns, &rows, &[])),
            "| a | b |\n| --- | --- |\n"
        );
        assert_eq!(
            format_rows(CopyFormat::Json, &input(&columns, &rows, &[])),
            "[]"
        );
        assert_eq!(
            format_rows(CopyFormat::SqlInsert, &input(&columns, &rows, &[])),
            ""
        );
        assert_eq!(
            format_rows(CopyFormat::SqlInList, &input(&columns, &rows, &[])),
            ""
        );
        assert_eq!(
            format_rows(CopyFormat::Tsv, &input(&columns, &rows, &[7])),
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
            format_rows(CopyFormat::SqlInsert, &copy),
            "INSERT INTO \"public\".\"people\" (\"id\", \"name\")\nVALUES\n    (1, 'o''brien'),\n    (NULL, 'x');\n"
        );
    }

    #[test]
    fn sql_insert_marks_a_placeholder_table_when_the_source_is_unknown() {
        let columns = [column("id"), column("name")];
        let rows = vec![vec![CellValue::Integer(1), text("x")]];
        assert_eq!(
            format_rows(CopyFormat::SqlInsert, &input(&columns, &rows, &[0])),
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
            format_rows(CopyFormat::Tsv, &input(&columns, &rows, &[0])),
            format!("n\n{precise}\n")
        );
        assert_eq!(
            format_rows(CopyFormat::Csv, &input(&columns, &rows, &[0])),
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
        assert_eq!(format_rows(CopyFormat::SqlInList, &by_id), "(1, 3)");
        let by_name = CopyInput {
            column: Some(1),
            ..input(&columns, &rows, &[0, 1, 2])
        };
        assert_eq!(
            format_rows(CopyFormat::SqlInList, &by_name),
            "('a', 'b', 'o''x')"
        );
    }

    #[test]
    fn sql_in_list_without_a_column_or_values_is_empty() {
        let columns = [column("id")];
        let rows = vec![vec![CellValue::Null]];
        let no_column = input(&columns, &rows, &[0]);
        assert_eq!(format_rows(CopyFormat::SqlInList, &no_column), "");
        let all_null = CopyInput {
            column: Some(0),
            ..input(&columns, &rows, &[0])
        };
        assert_eq!(format_rows(CopyFormat::SqlInList, &all_null), "");
    }

    #[test]
    fn cell_text_is_the_raw_value_and_null_is_empty() {
        assert_eq!(cell_text(&text("line\nbreak")), "line\nbreak");
        assert_eq!(cell_text(&CellValue::Null), "");
        assert_eq!(cell_text(&CellValue::Integer(12)), "12");
        assert_eq!(cell_text(&CellValue::Bytes(vec![0xab])), "\\xab");
    }
}
