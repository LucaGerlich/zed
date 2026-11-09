use super::column_widths::{MAX_COLUMN_WIDTH, MIN_COLUMN_WIDTH};
use super::render::cell_view;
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
fn selection_follows_its_row_through_sorting() {
    let mut grid = DataGrid::new(vec![integer_column("id")], integer_rows(&[3, 1, 2]));
    grid.toggle_selection(0);
    grid.toggle_sort(0);
    assert_eq!(grid.selected(), Some(0));
    assert_eq!(grid.visible_selection(""), Some(0));
    assert!(matches!(
        grid.rows()[0].first(),
        Some(CellValue::Integer(3))
    ));
    assert_eq!(*grid.visible_indices(""), vec![1, 2, 0]);
}

#[test]
fn selection_is_hidden_when_its_row_is_filtered_out() {
    let rows = vec![
        vec![CellValue::Text("alpha".to_string())],
        vec![CellValue::Text("beta".to_string())],
    ];
    let mut grid = DataGrid::new(vec![text_column("name")], rows);
    grid.toggle_selection(1);
    assert_eq!(grid.visible_selection("beta"), Some(1));
    assert_eq!(grid.visible_selection("alpha"), None);
    assert_eq!(grid.selected(), Some(1));
}

#[test]
fn filter_change_invalidates_the_cached_visible_order() {
    let rows = vec![
        vec![CellValue::Text("alpha".to_string())],
        vec![CellValue::Text("beta".to_string())],
        vec![CellValue::Text("alphabet".to_string())],
    ];
    let mut grid = DataGrid::new(vec![text_column("name")], rows);
    assert_eq!(*grid.refresh_visible_indices("alpha"), vec![0, 2]);
    assert_eq!(*grid.refresh_visible_indices("beta"), vec![1]);
    assert_eq!(*grid.visible_indices("alpha"), vec![0, 2]);
}

#[test]
fn sort_change_invalidates_the_cached_visible_order() {
    let mut grid = DataGrid::new(vec![integer_column("id")], integer_rows(&[3, 1, 2]));
    assert_eq!(*grid.refresh_visible_indices(""), vec![0, 1, 2]);
    grid.toggle_sort(0);
    assert_eq!(*grid.refresh_visible_indices(""), vec![1, 2, 0]);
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

fn text_column(name: &str) -> ColumnMeta {
    ColumnMeta {
        name: name.to_string(),
        type_name: "text".to_string(),
        nullable: false,
    }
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

#[test]
fn selecting_a_cell_selects_its_row_too() {
    let rows = vec![
        vec![CellValue::Integer(1), CellValue::Integer(2)],
        vec![CellValue::Integer(3), CellValue::Integer(4)],
    ];
    let mut grid = DataGrid::new(vec![integer_column("a"), integer_column("b")], rows);
    grid.select_cell(1, 0);
    assert_eq!(grid.selected_cell(), Some((1, 0)));
    assert_eq!(grid.selected(), Some(1));
}

#[test]
fn row_selection_clears_the_selected_cell() {
    let rows = vec![
        vec![CellValue::Integer(1), CellValue::Integer(2)],
        vec![CellValue::Integer(3), CellValue::Integer(4)],
    ];
    let mut grid = DataGrid::new(vec![integer_column("a"), integer_column("b")], rows);
    grid.select_cell(1, 1);
    grid.toggle_selection(0);
    assert_eq!(grid.selected_cell(), None);
    assert_eq!(grid.selected(), Some(0));
    grid.clear_selection();
    assert_eq!(grid.selected(), None);
}

#[test]
fn selected_cell_is_hidden_when_its_row_is_filtered_out() {
    let rows = vec![
        vec![CellValue::Text("alpha".to_string()), CellValue::Integer(1)],
        vec![CellValue::Text("beta".to_string()), CellValue::Integer(2)],
    ];
    let mut grid = DataGrid::new(vec![text_column("name"), integer_column("n")], rows);
    grid.select_cell(1, 0);
    assert_eq!(grid.visible_selected_cell("beta"), Some((1, 0)));
    assert_eq!(grid.visible_selected_cell("alpha"), None);
}

#[test]
fn selected_cell_follows_its_row_through_sorting() {
    let mut grid = DataGrid::new(vec![integer_column("id")], integer_rows(&[3, 1, 2]));
    grid.select_cell(0, 0);
    grid.toggle_sort(0);
    assert_eq!(grid.visible_selected_cell(""), Some((0, 0)));
    assert!(matches!(
        grid.rows()[0].first(),
        Some(CellValue::Integer(3))
    ));
}

fn id_grid(values: &[i64]) -> DataGrid {
    let rows = values
        .iter()
        .map(|&value| vec![CellValue::Integer(value)])
        .collect();
    let mut grid = DataGrid::new(vec![integer_column("id")], rows);
    grid.toggle_sort(0);
    grid
}

#[test]
fn shift_click_range_copies_the_visible_order_of_a_sorted_grid() {
    let mut grid = id_grid(&[3, 1, 2, 9]);
    grid.select_cell(0, 0);
    grid.extend_selection(1, 0, "");
    assert_eq!(
        grid.copy_selection_text("", 4).expect("copy").as_deref(),
        Some("id\n1\n2\n3\n")
    );
}

#[test]
fn a_single_selected_cell_copies_only_its_value() {
    let mut grid = id_grid(&[3, 1, 2, 9]);
    grid.select_cell(2, 0);
    assert_eq!(
        grid.copy_selection_text("", 4).expect("copy").as_deref(),
        Some("2")
    );
}

#[test]
fn copy_as_on_a_single_cell_covers_its_whole_row() {
    let rows = vec![
        vec![CellValue::Integer(1), CellValue::Text("a".to_string())],
        vec![CellValue::Integer(2), CellValue::Text("b".to_string())],
    ];
    let mut grid = DataGrid::new(vec![integer_column("id"), text_column("name")], rows);
    grid.select_cell(1, 1);
    assert_eq!(
        grid.copy_as_text(CopyFormat::Csv, None, "", None, 2)
            .expect("copy")
            .as_deref(),
        Some("id,name\r\n2,b\r\n")
    );
}

#[test]
fn nothing_selected_copies_nothing_but_copy_as_covers_every_visible_row() {
    let grid = id_grid(&[3, 1, 2]);
    assert_eq!(grid.copy_selection_text("", 3).expect("copy"), None);
    assert_eq!(
        grid.copy_as_text(CopyFormat::Tsv, None, "", None, 3)
            .expect("copy")
            .as_deref(),
        Some("id\n1\n2\n3\n")
    );
}

#[test]
fn extending_skips_rows_hidden_by_the_filter_and_restarts_from_a_hidden_anchor() {
    let rows = vec![
        vec![CellValue::Text("alpha".to_string())],
        vec![CellValue::Text("beta".to_string())],
        vec![CellValue::Text("alpha two".to_string())],
    ];
    let mut grid = DataGrid::new(vec![text_column("name")], rows);
    grid.select_cell(0, 0);
    grid.extend_selection(2, 0, "alpha");
    assert_eq!(
        grid.copy_scope("alpha", 3),
        Some(CopyScope::Rows(vec![0, 2]))
    );
    grid.extend_selection(1, 0, "beta");
    assert_eq!(
        grid.copy_scope("beta", 3),
        Some(CopyScope::Cell { row: 1, column: 0 })
    );
}

#[test]
fn rows_past_the_loaded_count_are_not_copied() {
    let mut grid = id_grid(&[1, 2, 3]);
    grid.select_cell(0, 0);
    grid.extend_selection(2, 0, "");
    assert_eq!(
        grid.copy_selection_text("", 2).expect("copy").as_deref(),
        Some("id\n1\n2\n")
    );
    assert_eq!(
        grid.copy_selection_text("", 1).expect("copy").as_deref(),
        Some("1")
    );
    assert_eq!(grid.copy_selection_text("", 0).expect("copy"), None);
}

#[test]
fn a_cell_selection_covers_only_its_own_column_of_its_row() {
    let rows = vec![vec![CellValue::Integer(1), CellValue::Integer(2)]];
    let mut grid = DataGrid::new(vec![integer_column("a"), integer_column("b")], rows);
    grid.select_cell(0, 0);
    assert!(grid.is_cell_selected(0, 0, ""));
    assert!(!grid.is_cell_selected(0, 1, ""));
}

#[test]
fn a_row_selection_covers_every_column_of_its_row() {
    let rows = vec![vec![CellValue::Integer(1), CellValue::Integer(2)]];
    let mut grid = DataGrid::new(vec![integer_column("a"), integer_column("b")], rows);
    grid.toggle_selection(0);
    assert!(grid.is_cell_selected(0, 1, ""));
}

#[test]
fn a_multi_row_range_covers_every_column_of_its_rows() {
    let rows = vec![
        vec![CellValue::Integer(1), CellValue::Integer(2)],
        vec![CellValue::Integer(3), CellValue::Integer(4)],
    ];
    let mut grid = DataGrid::new(vec![integer_column("a"), integer_column("b")], rows);
    grid.select_cell(0, 0);
    grid.extend_selection(1, 0, "");
    assert!(grid.is_cell_selected(1, 1, ""));
    assert!(grid.is_cell_selected(0, 0, ""));
}

#[test]
fn copy_as_falls_back_to_visible_rows_when_the_selection_is_filtered_out() {
    let rows = vec![
        vec![CellValue::Text("alpha".to_string())],
        vec![CellValue::Text("beta".to_string())],
    ];
    let mut grid = DataGrid::new(vec![text_column("name")], rows);
    grid.select_cell(0, 0);
    assert_eq!(grid.copy_selection_text("beta", 2).expect("copy"), None);
    assert_eq!(
        grid.copy_as_text(CopyFormat::Csv, None, "beta", None, 2)
            .expect("copy")
            .as_deref(),
        Some("name\r\nbeta\r\n")
    );
}

fn text_cell(value: &str) -> CellValue {
    CellValue::Text(value.to_string())
}

#[test]
fn new_grid_fits_each_column_to_its_first_page() {
    let rows = vec![vec![text_cell("1"), text_cell("abcdefghij")]];
    let grid = DataGrid::new(vec![text_column("id"), text_column("name")], rows);
    assert_eq!(
        grid.column_widths().to_vec(),
        vec![px(MIN_COLUMN_WIDTH), px(81.0)]
    );
}

#[test]
fn appended_pages_keep_the_widths() {
    let mut grid = DataGrid::new(vec![text_column("name")], vec![vec![text_cell("ab")]]);
    let before = grid.column_widths().to_vec();
    grid.append_rows(vec![vec![text_cell(&"x".repeat(400))]]);
    assert_eq!(grid.column_widths().to_vec(), before);
}

#[test]
fn rerun_with_the_same_columns_keeps_dragged_widths() {
    let mut previous = DataGrid::new(vec![text_column("name")], Vec::new());
    drag_to_width(&mut previous, 0, 300.0);
    let mut next = DataGrid::new(vec![text_column("name")], vec![vec![text_cell("ab")]]);
    next.keep_widths_from(&previous);
    assert_eq!(next.column_widths().to_vec(), vec![px(300.0)]);
}

#[test]
fn rerun_with_different_column_types_refits_the_widths() {
    let mut previous = DataGrid::new(vec![text_column("name")], Vec::new());
    drag_to_width(&mut previous, 0, 300.0);
    let mut next = DataGrid::new(vec![integer_column("name")], Vec::new());
    next.keep_widths_from(&previous);
    // Header "name" plus the sort indicator is six characters: 6 * 6.5 + 16.
    assert_eq!(next.column_widths().to_vec(), vec![px(55.0)]);
}

#[test]
fn fitting_a_column_uses_only_the_visible_rows() {
    let rows = vec![vec![text_cell("short")], vec![text_cell(&"y".repeat(300))]];
    let mut grid = DataGrid::new(vec![text_column("c")], rows);
    grid.fit_column(0, "short");
    // Five characters at 6.5px plus 16px of padding, just above the minimum. The 300-character
    // row is hidden by the filter, so it must not widen the column.
    assert_eq!(grid.column_widths().to_vec(), vec![px(48.5)]);
    grid.fit_column(0, "");
    assert_eq!(grid.column_widths().to_vec(), vec![px(MAX_COLUMN_WIDTH)]);
}

#[test]
fn sorting_and_filtering_keep_the_widths() {
    let mut grid = DataGrid::new(
        vec![text_column("name")],
        vec![vec![text_cell("b")], vec![text_cell("a")]],
    );
    drag_to_width(&mut grid, 0, 200.0);
    grid.toggle_sort(0);
    assert_eq!(grid.visible_indices("a").as_slice(), &[1]);
    assert_eq!(grid.column_widths().to_vec(), vec![px(200.0)]);
}

/// Drags a border so the column ends at `width`, starting from an arbitrary scrolled position.
fn drag_to_width(grid: &mut DataGrid, column: usize, width: f32) {
    let start = px(500.0);
    let start_width = grid.column_widths()[column];
    grid.begin_column_drag(column, start);
    grid.drag_column(column, start + px(width) - start_width);
}

#[test]
fn dragging_a_border_follows_the_pointer_when_the_grid_is_scrolled() {
    let mut grid = DataGrid::new(vec![text_column("name")], vec![vec![text_cell("ab")]]);
    let start_width = grid.column_widths()[0];
    grid.begin_column_drag(0, px(500.0));
    grid.drag_column(0, px(560.0));
    assert_eq!(grid.column_widths().to_vec(), vec![start_width + px(60.0)]);
}

#[test]
fn masked_column_fits_to_its_mask_not_the_secret() {
    let secret = "s".repeat(40);
    let rows = vec![vec![text_cell(&secret)]];
    let grid = DataGrid::new(vec![text_column("password")], rows).with_masking(true);
    // "****" with the 10-character header ("password" plus the sort indicator) gives 81px.
    assert_eq!(grid.column_widths().to_vec(), vec![px(81.0)]);
}

#[test]
fn unmasked_column_fits_to_the_real_value() {
    let secret = "s".repeat(40);
    let rows = vec![vec![text_cell(&secret)]];
    let grid = DataGrid::new(vec![text_column("note")], rows);
    assert_eq!(grid.column_widths().to_vec(), vec![px(276.0)]);
}

#[test]
fn double_click_fit_of_a_masked_column_measures_the_mask() {
    let secret = "s".repeat(40);
    let rows = vec![vec![text_cell(&secret)]];
    let mut grid = DataGrid::new(vec![text_column("password")], rows).with_masking(true);
    grid.fit_column(0, "");
    assert_eq!(grid.column_widths().to_vec(), vec![px(81.0)]);
}

#[test]
fn toggling_masking_refits_the_widths() {
    let secret = "s".repeat(40);
    let rows = vec![vec![text_cell(&secret)]];
    let mut grid = DataGrid::new(vec![text_column("password")], rows);
    assert_eq!(grid.column_widths().to_vec(), vec![px(276.0)]);
    grid.set_masking(true);
    assert_eq!(grid.column_widths().to_vec(), vec![px(81.0)]);
}
