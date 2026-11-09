//! Column widths for the grid: the bounds, the auto-fit measure, the drag arithmetic, and the rule
//! that keeps or resets widths when a grid is replaced.

use gpui::{Pixels, px};
use pgblade_core::result::ColumnMeta;

pub(crate) const MIN_COLUMN_WIDTH: f32 = 48.0;
pub(crate) const MAX_COLUMN_WIDTH: f32 = 480.0;
/// Dragging may go past the auto-fit cap, so a wide column the user asked for is not cut short.
pub(crate) const MAX_DRAGGED_COLUMN_WIDTH: f32 = 2000.0;
pub(crate) const ROW_NUMBER_COLUMN_WIDTH: f32 = 56.0;
/// Advance of one character in the XSmall label font. Text is measured by character count so the
/// width rules stay pure and need no text system.
pub(crate) const CELL_CHAR_WIDTH: f32 = 6.5;
const CELL_PADDING: f32 = 16.0;
/// The header label gets a " ^" or " v" suffix while its column is the sort column.
const SORT_INDICATOR_CHARS: usize = 2;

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

/// Both pointer positions must be in the same coordinate space. The delta cancels any offset, so
/// a scrolled grid drags the same as an unscrolled one.
pub(crate) fn width_from_pointer_delta(
    start_width: Pixels,
    start_pointer_x: Pixels,
    pointer_x: Pixels,
) -> Pixels {
    (start_width + (pointer_x - start_pointer_x))
        .clamp(px(MIN_COLUMN_WIDTH), px(MAX_DRAGGED_COLUMN_WIDTH))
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
    fn drag_follows_the_pointer_delta_when_the_grid_is_scrolled() {
        // The handle sat at x=500 when the drag began. The grid had scrolled, so the same
        // 60px drag must give the same width as it would unscrolled (x=100 to x=160).
        let scrolled = width_from_pointer_delta(px(120.0), px(500.0), px(560.0));
        let unscrolled = width_from_pointer_delta(px(120.0), px(100.0), px(160.0));
        assert_eq!(scrolled, px(180.0));
        assert_eq!(unscrolled, px(180.0));
    }

    #[test]
    fn drag_may_widen_past_the_auto_fit_cap() {
        assert_eq!(
            width_from_pointer_delta(px(120.0), px(0.0), px(1000.0)),
            px(1120.0)
        );
    }

    #[test]
    fn drag_is_clamped_to_the_minimum_and_the_dragged_maximum() {
        let far_left = width_from_pointer_delta(px(120.0), px(500.0), px(0.0));
        let far_right = width_from_pointer_delta(px(120.0), px(0.0), px(100_000.0));
        assert_eq!(far_left, px(MIN_COLUMN_WIDTH));
        assert_eq!(far_right, px(MAX_DRAGGED_COLUMN_WIDTH));
    }
}
