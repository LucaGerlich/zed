use gpui::TestAppContext;

use pgblade_core::result::{CellValue, ColumnMeta};
use workspace::AppState;

use super::*;

fn text_column(name: &str) -> ColumnMeta {
    ColumnMeta {
        name: name.to_string(),
        type_name: "text".to_string(),
        nullable: true,
    }
}

fn long_text() -> String {
    format!("{}END", "x".repeat(1200))
}

#[test]
fn pretty_json_indents_objects_and_arrays_and_keeps_key_order() {
    assert_eq!(
        pretty_json(r#"{"b":[true,null],"a":1}"#),
        "{\n  \"b\": [\n    true,\n    null\n  ],\n  \"a\": 1\n}"
    );
}

#[test]
fn pretty_json_keeps_big_integers_and_decimals_byte_for_byte() {
    assert_eq!(
        pretty_json(r#"{"big":12345678901234567890123,"dec":1.000000000000000000001}"#),
        "{\n  \"big\": 12345678901234567890123,\n  \"dec\": 1.000000000000000000001\n}"
    );
}

#[test]
fn pretty_json_keeps_strings_with_structural_characters_untouched() {
    let raw = r#"{"text":"a{b,c}[d]:\"quoted\" \\ end","n":[]}"#;
    assert_eq!(
        pretty_json(raw),
        "{\n  \"text\": \"a{b,c}[d]:\\\"quoted\\\" \\\\ end\",\n  \"n\": []\n}"
    );
}

#[test]
fn pretty_json_keeps_empty_containers_compact() {
    assert_eq!(
        pretty_json(r#"{"a":{},"b":[]}"#),
        "{\n  \"a\": {},\n  \"b\": []\n}"
    );
}

#[test]
fn pretty_json_leaves_text_that_is_not_json_unchanged() {
    assert_eq!(pretty_json("{not json"), "{not json");
}

#[test]
fn hex_dump_formats_offset_hex_and_ascii_columns() {
    let expected = format!("00000000  48 69 00 7f ff{}|Hi...|", " ".repeat(36));
    assert_eq!(hex_dump(b"Hi\x00\x7f\xff"), expected);
}

#[test]
fn hex_dump_starts_a_new_line_every_sixteen_bytes() {
    let mut bytes: Vec<u8> = (0u8..16).collect();
    bytes.push(0x41);
    let dump = hex_dump(&bytes);
    let lines: Vec<&str> = dump.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("00000000  00 01 02"));
    assert!(lines[1].starts_with("00000010  41 "));
    assert!(lines[1].ends_with("|A|"));
}

#[test]
fn hex_dump_of_no_bytes_is_empty() {
    assert_eq!(hex_dump(&[]), "");
}

#[test]
fn array_lines_put_one_element_per_line_and_mark_nulls() {
    let elements = vec![
        CellValue::Integer(1),
        CellValue::Null,
        CellValue::Text("a b".to_string()),
        CellValue::Array(vec![CellValue::Integer(2), CellValue::Integer(3)]),
    ];
    assert_eq!(array_lines(&elements), "1\nNULL\na b\n{2,3}");
}

#[test]
fn formatted_text_pretty_prints_json() {
    let value = CellValue::Json(r#"{"a":1}"#.to_string());
    assert_eq!(formatted_text(&value, false), "{\n  \"a\": 1\n}");
}

#[test]
fn formatted_text_shows_bytes_as_utf8_only_when_valid() {
    let valid = CellValue::Bytes("héllo".as_bytes().to_vec());
    assert_eq!(formatted_text(&valid, true), "héllo");
    let invalid = CellValue::Bytes(vec![0xff]);
    assert_eq!(formatted_text(&invalid, true), hex_dump(&[0xff]));
    assert_eq!(formatted_text(&valid, false), hex_dump("héllo".as_bytes()));
}

#[test]
fn formatted_text_marks_null() {
    assert_eq!(formatted_text(&CellValue::Null, false), "NULL");
}

#[test]
fn formatted_text_keeps_the_whole_text_beyond_the_grid_limit() {
    let value = CellValue::Text(long_text());
    assert_eq!(formatted_text(&value, false), long_text());
}

#[test]
fn value_size_counts_bytes_and_skips_null() {
    assert_eq!(
        value_size_label(&CellValue::Text("héllo".to_string())),
        Some("6 bytes".to_string())
    );
    assert_eq!(
        value_size_label(&CellValue::Bytes(vec![1, 2])),
        Some("2 bytes".to_string())
    );
    assert_eq!(value_size_label(&CellValue::Null), None);
}

#[test]
fn grid_cell_request_reads_the_full_value_not_the_display() {
    let rows = vec![vec![CellValue::Text(long_text())]];
    let grid = DataGrid::new(vec![text_column("body")], rows);
    let request = grid_cell_request(&grid, 0, 0).expect("a request for a loaded cell");
    assert_eq!(request.column_name, "body");
    assert_eq!(request.type_name, "text");
    assert!(matches!(request.value, CellValue::Text(ref text) if *text == long_text()));
    assert!(request.editing.is_none());
}

#[gpui::test]
async fn opening_the_viewer_for_long_text_shows_the_full_value(cx: &mut TestAppContext) {
    cx.update(|cx| {
        AppState::test(cx);
        editor::init(cx);
    });
    let grid = DataGrid::new(
        vec![text_column("body")],
        vec![vec![CellValue::Text(long_text())]],
    );
    let request = grid_cell_request(&grid, 0, 0).expect("a request for a loaded cell");
    let (viewer, cx) = cx.add_window_view(|window, cx| CellViewer::new(request, window, cx));
    viewer.read_with(cx, |viewer, cx| {
        assert_eq!(viewer.body_text(cx), long_text());
    });
}
