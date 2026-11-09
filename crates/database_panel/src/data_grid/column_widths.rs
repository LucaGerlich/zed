//! Column widths for the grid: the bounds, the auto-fit measure, the drag arithmetic, and the rule
//! that keeps or resets widths when a grid is replaced.

use gpui::{Pixels, px};
use pgblade_core::result::ColumnMeta;

/// Narrowest a column is drawn, so its header stays readable.
pub(crate) const MIN_COLUMN_WIDTH: f32 = 48.0;
/// Widest a column is drawn, whether auto-fitted or dragged.
pub(crate) const MAX_COLUMN_WIDTH: f32 = 480.0;
/// The fixed row-number column on the left edge of the grid.
pub(crate) const ROW_NUMBER_COLUMN_WIDTH: f32 = 56.0;
/// Advance of one character in the XSmall label font. Text is measured by character count so the
/// width rules stay pure and need no text system.
pub(crate) const CELL_CHAR_WIDTH: f32 = 6.5;
const CELL_PADDING: f32 = 16.0;
/// The header label gets a " ^" or " v" suffix while its column is the sort column.
const SORT_INDICATOR_CHARS: usize = 2;

/// The width that fits the longest of the header and the cells, within the bounds.
pub(crate) fn auto_fit_width<'a>(
    header: &str,
    cells: impl IntoIterator<Item = &'a str>,
    char_width: Pixels,
) -> Pixels {
    let header_chars = header.chars().count() + SORT_INDICATOR_CHARS;
    let longest = cells
        .into_iter()
        .map(|cell| cell.chars().count())
        .fold(header_chars, usize::max);
    clamp_width(char_width * longest as f32 + px(CELL_PADDING))
}

pub(crate) fn clamp_width(width: Pixels) -> Pixels {
    width.clamp(px(MIN_COLUMN_WIDTH), px(MAX_COLUMN_WIDTH))
}

/// The width a column border dragged to `pointer_x` gives its column. `pointer_x` is measured from
/// the left edge of the table, the same space the row-number column starts in.
pub(crate) fn width_from_drag(widths: &[Pixels], column: usize, pointer_x: Pixels) -> Pixels {
    let left_edge = widths
        .iter()
        .take(column)
        .copied()
        .fold(px(ROW_NUMBER_COLUMN_WIDTH), |acc, width| acc + width);
    clamp_width(pointer_x - left_edge)
}

/// Keeps the previous widths when the columns have the same names and types, since a re-run of
/// the same query should not lose the user's layout. Otherwise the widths come from `fit`.
pub(crate) fn widths_for(
    columns: &[ColumnMeta],
    previous: Option<(&[ColumnMeta], &[Pixels])>,
    fit: impl FnOnce() -> Vec<Pixels>,
) -> Vec<Pixels> {
    match previous {
        Some((previous_columns, previous_widths))
            if same_column_shape(columns, previous_columns)
                && previous_widths.len() == columns.len() =>
        {
            previous_widths.to_vec()
        }
        _ => fit(),
    }
}

fn same_column_shape(left: &[ColumnMeta], right: &[ColumnMeta]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| left.name == right.name && left.type_name == right.type_name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const CHAR: Pixels = px(CELL_CHAR_WIDTH);

    fn column(name: &str, type_name: &str) -> ColumnMeta {
        ColumnMeta {
            name: name.to_string(),
            type_name: type_name.to_string(),
            nullable: true,
        }
    }

    #[test]
    fn auto_fit_of_an_empty_column_is_the_minimum() {
        assert_eq!(
            auto_fit_width("", std::iter::empty(), CHAR),
            px(MIN_COLUMN_WIDTH)
        );
    }

    #[test]
    fn auto_fit_of_very_long_text_is_the_maximum() {
        let long = "x".repeat(1000);
        assert_eq!(
            auto_fit_width("id", [long.as_str()], CHAR),
            px(MAX_COLUMN_WIDTH)
        );
    }

    #[test]
    fn auto_fit_uses_the_longest_of_header_and_cells() {
        // Ten characters at 6.5px plus 16px of padding.
        assert_eq!(auto_fit_width("id", ["abcdefghij", "abc"], CHAR), px(81.0));
    }

    #[test]
    fn auto_fit_counts_characters_not_bytes() {
        let accented = "é".repeat(10);
        assert_eq!(auto_fit_width("", [accented.as_str()], CHAR), px(81.0));
    }

    #[test]
    fn auto_fit_reserves_room_for_the_sort_indicator() {
        // Header alone: 8 characters plus the 2-character indicator, so 10 characters.
        assert_eq!(
            auto_fit_width("12345678", std::iter::empty(), CHAR),
            px(81.0)
        );
    }

    #[test]
    fn widths_are_kept_when_the_columns_are_unchanged() {
        let columns = [column("id", "int4"), column("name", "text")];
        let previous = [px(120.0), px(300.0)];
        let fit_called = Cell::new(false);
        let widths = widths_for(&columns, Some((&columns, &previous)), || {
            fit_called.set(true);
            vec![px(1.0), px(1.0)]
        });
        assert_eq!(widths, previous.to_vec());
        assert!(!fit_called.get());
    }

    #[test]
    fn widths_reset_when_a_column_type_changes() {
        let previous_columns = [column("id", "int4")];
        let columns = [column("id", "text")];
        let widths = widths_for(&columns, Some((&previous_columns, &[px(300.0)])), || {
            vec![px(90.0)]
        });
        assert_eq!(widths, vec![px(90.0)]);
    }

    #[test]
    fn widths_reset_when_a_column_name_changes() {
        let previous_columns = [column("id", "int4")];
        let columns = [column("key", "int4")];
        let widths = widths_for(&columns, Some((&previous_columns, &[px(300.0)])), || {
            vec![px(90.0)]
        });
        assert_eq!(widths, vec![px(90.0)]);
    }

    #[test]
    fn widths_reset_when_the_column_count_changes() {
        let previous_columns = [column("id", "int4")];
        let columns = [column("id", "int4"), column("name", "text")];
        let widths = widths_for(&columns, Some((&previous_columns, &[px(300.0)])), || {
            vec![px(90.0), px(70.0)]
        });
        assert_eq!(widths, vec![px(90.0), px(70.0)]);
    }

    #[test]
    fn widths_fit_when_there_is_no_previous_grid() {
        let columns = [column("id", "int4")];
        let widths = widths_for(&columns, None, || vec![px(90.0)]);
        assert_eq!(widths, vec![px(90.0)]);
    }

    #[test]
    fn drag_sets_the_column_to_the_pointer_distance_from_its_left_edge() {
        let widths = [px(120.0), px(120.0)];
        let pointer = px(ROW_NUMBER_COLUMN_WIDTH + 120.0 + 200.0);
        assert_eq!(width_from_drag(&widths, 1, pointer), px(200.0));
    }

    #[test]
    fn drag_is_clamped_to_the_bounds() {
        let widths = [px(120.0)];
        let far_left = px(ROW_NUMBER_COLUMN_WIDTH);
        let far_right = px(MAX_COLUMN_WIDTH * 4.0);
        assert_eq!(width_from_drag(&widths, 0, far_left), px(MIN_COLUMN_WIDTH));
        assert_eq!(width_from_drag(&widths, 0, far_right), px(MAX_COLUMN_WIDTH));
    }
}
