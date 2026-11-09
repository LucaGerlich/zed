use super::*;

fn sort_by(column: usize, ascending: bool) -> Option<SortSpec> {
    Some(SortSpec { column, ascending })
}

#[test]
fn numeric_sort_compares_values_with_nulls_last_ascending() {
    let rows = vec![
        vec![CellValue::Integer(10)],
        vec![CellValue::Null],
        vec![CellValue::Integer(9)],
        vec![CellValue::Integer(100)],
    ];
    assert_eq!(
        visible_row_indices(&rows, "", sort_by(0, true)),
        vec![2, 0, 3, 1]
    );
}

#[test]
fn descending_sort_puts_nulls_first() {
    let rows = vec![
        vec![CellValue::Integer(10)],
        vec![CellValue::Null],
        vec![CellValue::Integer(9)],
        vec![CellValue::Integer(100)],
    ];
    assert_eq!(
        visible_row_indices(&rows, "", sort_by(0, false)),
        vec![1, 3, 0, 2]
    );
}

#[test]
fn numeric_ties_fall_back_to_text_and_keep_original_order() {
    let rows = vec![
        vec![CellValue::Numeric("1.0".to_string())],
        vec![CellValue::Numeric("1".to_string())],
        vec![CellValue::Numeric("0.5".to_string())],
    ];
    assert_eq!(
        visible_row_indices(&rows, "", sort_by(0, true)),
        vec![2, 1, 0]
    );
}

#[test]
fn boolean_sort_puts_false_before_true() {
    let rows = vec![
        vec![CellValue::Boolean(true)],
        vec![CellValue::Boolean(false)],
        vec![CellValue::Null],
    ];
    assert_eq!(
        visible_row_indices(&rows, "", sort_by(0, true)),
        vec![1, 0, 2]
    );
    assert_eq!(
        visible_row_indices(&rows, "", sort_by(0, false)),
        vec![2, 0, 1]
    );
}

#[test]
fn filter_is_case_insensitive_and_combines_with_sort() {
    let rows = vec![
        vec![CellValue::Text("Beta".to_string()), CellValue::Integer(3)],
        vec![CellValue::Text("alpha".to_string()), CellValue::Integer(1)],
        vec![CellValue::Text("gamma".to_string()), CellValue::Integer(2)],
        vec![CellValue::Text("BETA-2".to_string()), CellValue::Integer(5)],
    ];
    assert_eq!(visible_row_indices(&rows, "ALPHA", None), vec![1]);
    assert_eq!(
        visible_row_indices(&rows, "beta", sort_by(1, false)),
        vec![3, 0]
    );
}

#[test]
fn edit_row_picks_the_underlying_row_after_sorting() {
    let rows = vec![
        vec![CellValue::Integer(1), CellValue::Text("a".to_string())],
        vec![CellValue::Integer(3), CellValue::Text("b".to_string())],
        vec![CellValue::Integer(2), CellValue::Text("c".to_string())],
    ];
    let visible = visible_row_indices(&rows, "", sort_by(0, false));
    let row = row_at_visible_position(&rows, &visible, 0).expect("first visible row");
    assert!(matches!(row.first(), Some(CellValue::Integer(3))));
    assert!(row_at_visible_position(&rows, &visible, 3).is_none());
}

#[test]
fn numeric_order_is_total_when_integers_and_decimals_share_a_value() {
    let rows = vec![
        vec![CellValue::Numeric("100000000000000000.5".to_string())],
        vec![CellValue::Integer(99_999_999_999_999_999)],
        vec![CellValue::Integer(100_000_000_000_000_000)],
    ];
    assert_eq!(
        visible_row_indices(&rows, "", sort_by(0, true)),
        vec![1, 2, 0]
    );
    assert_eq!(
        visible_row_indices(&rows, "", sort_by(0, false)),
        vec![0, 2, 1]
    );
}

#[test]
fn numeric_text_orders_by_value_not_text() {
    let rows = vec![
        vec![CellValue::Numeric("10".to_string())],
        vec![CellValue::Numeric("9.5".to_string())],
    ];
    assert_eq!(visible_row_indices(&rows, "", sort_by(0, true)), vec![1, 0]);
}

fn integer_rows(values: &[i64]) -> Vec<Vec<CellValue>> {
    values
        .iter()
        .map(|&value| vec![CellValue::Integer(value)])
        .collect()
}

fn integer_column(name: &str) -> ColumnMeta {
    ColumnMeta {
        name: name.to_string(),
        type_name: "int4".to_string(),
        nullable: false,
    }
}

#[test]
fn sorting_the_same_column_again_flips_its_direction() {
    let mut grid = DataGrid::new(vec![integer_column("id")], integer_rows(&[1, 2]));
    grid.toggle_sort(0);
    assert_eq!(grid.sort_spec(), sort_by(0, true));
    grid.toggle_sort(0);
    assert_eq!(grid.sort_spec(), sort_by(0, false));
    grid.toggle_sort(0);
    assert_eq!(grid.sort_spec(), sort_by(0, true));
}

#[test]
fn sorting_another_column_starts_ascending() {
    let mut grid = DataGrid::new(
        vec![integer_column("a"), integer_column("b")],
        integer_rows(&[]),
    );
    grid.toggle_sort(0);
    grid.toggle_sort(0);
    grid.toggle_sort(1);
    assert_eq!(grid.sort_spec(), sort_by(1, true));
}

#[test]
fn appended_rows_invalidate_the_visible_order_and_keep_the_sort() {
    let mut grid = DataGrid::new(vec![integer_column("id")], integer_rows(&[1, 3, 2]));
    grid.toggle_sort(0);
    grid.toggle_sort(0);
    assert_eq!(*grid.refresh_visible_indices(""), vec![1, 2, 0]);

    grid.append_rows(integer_rows(&[5]));

    assert_eq!(grid.sort_spec(), sort_by(0, false));
    assert_eq!(*grid.visible_indices(""), vec![3, 1, 2, 0]);
}

#[test]
fn taking_rows_keeps_columns_and_sort_for_the_replacement() {
    let mut grid = DataGrid::new(vec![integer_column("id")], integer_rows(&[2, 1]));
    grid.toggle_sort(0);
    let rows = grid.take_rows();
    assert_eq!(rows.len(), 2);
    assert_eq!(grid.row_count(), 0);
    assert_eq!(grid.columns().len(), 1);

    grid.replace_rows(integer_rows(&[4, 3]));
    assert_eq!(*grid.visible_indices(""), vec![1, 0]);
}

#[test]
fn selecting_the_selected_position_clears_it() {
    let mut grid = DataGrid::new(vec![integer_column("id")], integer_rows(&[1]));
    grid.toggle_selection(0);
    assert_eq!(grid.selected(), Some(0));
    grid.toggle_selection(0);
    assert_eq!(grid.selected(), None);
}

#[test]
fn null_cells_are_dimmed_and_masking_hides_sensitive_columns() {
    let password = ColumnMeta {
        name: "password".to_string(),
        type_name: "text".to_string(),
        nullable: true,
    };
    let (null_text, _) = cell_view(&CellValue::Null, Some(&password), false);
    assert_eq!(null_text, "NULL");
    let (masked, _) = cell_view(
        &CellValue::Text("hunter2".to_string()),
        Some(&password),
        true,
    );
    assert_eq!(masked, "****");
    let (visible, _) = cell_view(
        &CellValue::Text("hunter2".to_string()),
        Some(&password),
        false,
    );
    assert_eq!(visible, "hunter2");
}

#[test]
fn long_cell_text_is_cut_for_display() {
    let long = "x".repeat(600);
    let (text, _) = cell_view(&CellValue::Text(long), None, false);
    assert_eq!(text.chars().count(), 503);
    assert!(text.ends_with("..."));
}
