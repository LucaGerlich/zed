//! The result grid: rows shared behind an `Arc`, with a typed sort, a text filter, a cache of
//! the visible row order, a selection, and the table that draws them. The result panel and the
//! table data editor both render through this module.

use std::cmp::Ordering;
use std::rc::Rc;
use std::sync::Arc;

mod column_widths;
mod menus;

use gpui::{
    AbsoluteLength, AnyElement, App, DefiniteLength, Empty, Entity, FontWeight, MouseButton,
    Pixels, SharedString, Window, div, px,
};
use ui::prelude::*;
use ui::table_row::IntoTableRow;
use ui::{
    ColumnWidthConfig, Label, LabelCommon, LabelSize, StaticColumnWidths, Table,
    TableInteractionState, right_click_menu,
};

use crate::copy_formats::{CopyFormat, CopyInput, cell_text, format_rows};
use column_widths::{
    CELL_CHAR_WIDTH, ROW_NUMBER_COLUMN_WIDTH, auto_fit_width, width_from_pointer_delta, widths_for,
};
use menus::build_cell_menu;

pub(crate) use menus::copy_as_popover;
use pgblade_core::result::{CellValue, ColumnMeta};

/// Longer cell text is cut to this many characters before it is drawn.
const MAX_CELL_DISPLAY_CHARS: usize = 500;

/// A cell drawn with replacement text and colour, such as a pending edit.
#[derive(Clone)]
pub(crate) struct CellOverride {
    pub(crate) text: String,
    pub(crate) color: Color,
    pub(crate) strikethrough: bool,
}

/// Returns the override for a cell, given its row index in `DataGrid::rows` and its column index.
pub(crate) type CellOverrides = Rc<dyn Fn(usize, usize) -> Option<CellOverride>>;

/// How a cell was clicked. The row click handler does not run for cell clicks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CellClick {
    pub(crate) double: bool,
    pub(crate) shift: bool,
}

/// Invoked from a cell click with the row index and the column index.
pub(crate) type CellCallback = Rc<dyn Fn(usize, usize, CellClick, &mut Window, &mut App)>;

/// Invoked from a header click with the column index, or from a row click with the row's index
/// into `rows`.
pub(crate) type GridCallback = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// Invoked with a column index and the pointer's x in window coordinates, when a border drag
/// starts and while it moves.
pub(crate) type ColumnPointerCallback = Rc<dyn Fn(usize, Pixels, &mut Window, &mut App)>;

/// The payload of a column border drag. It is read back by the table's drag-move listener.
#[derive(Clone)]
struct DraggedGridColumn(usize);

/// Width of the strip at a header's right edge that starts a drag or a double-click fit.
const RESIZE_HANDLE_WIDTH: f32 = 6.0;

/// A border drag in progress. Widths follow the pointer's movement from where the drag began.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ColumnDrag {
    column: usize,
    start_pointer_x: Pixels,
    start_width: Pixels,
}

/// A choice in a cell's context menu, with the cell's row index and column index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CellMenuAction {
    Copy,
    CopyAs(CopyFormat),
    ViewValue,
}

pub(crate) type CellMenuCallback = Rc<dyn Fn(usize, usize, CellMenuAction, &mut Window, &mut App)>;

/// What Cmd+C copies: whole rows, or the raw value of one cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CopyScope {
    Rows(Vec<usize>),
    Cell { row: usize, column: usize },
}

/// The selection, as indices into `rows`. `anchor` is where it started and `extent` is the row
/// it was extended to. `column` is set for a cell selection and None for a row selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GridSelection {
    anchor: usize,
    extent: usize,
    column: Option<usize>,
}

/// Rows shared behind an `Arc`, plus the view state over them. Cloning shares the rows.
#[derive(Clone)]
pub(crate) struct DataGrid {
    columns: Vec<ColumnMeta>,
    rows: Arc<Vec<Vec<CellValue>>>,
    sort: Option<SortSpec>,
    /// Indices into `rows`, so the selection follows its rows through sorting and filtering.
    selection: Option<GridSelection>,
    visible: Option<VisibleRows>,
    /// One width per data column, in pixels. Survives appended pages, sorts and filters.
    column_widths: Vec<Pixels>,
    /// Whether widths are fitted to masked text. Fitting to the raw value would reveal the length
    /// of a masked secret through its column width.
    masking_enabled: bool,
    column_drag: Option<ColumnDrag>,
}

/// The visible row order for one sort and filter. Valid until the rows change.
#[derive(Clone)]
struct VisibleRows {
    sort: Option<SortSpec>,
    filter: String,
    indices: Arc<Vec<usize>>,
}

impl DataGrid {
    pub(crate) fn new(columns: Vec<ColumnMeta>, rows: Vec<Vec<CellValue>>) -> Self {
        let column_widths = fitted_widths(&columns, &rows, false);
        Self {
            columns,
            rows: Arc::new(rows),
            sort: None,
            selection: None,
            visible: None,
            column_widths,
            masking_enabled: false,
            column_drag: None,
        }
    }

    pub(crate) fn with_masking(mut self, masking_enabled: bool) -> Self {
        self.set_masking(masking_enabled);
        self
    }

    /// Refits every column, since its width must match the masking now in effect. Drags are lost.
    pub(crate) fn set_masking(&mut self, masking_enabled: bool) {
        self.masking_enabled = masking_enabled;
        self.column_widths = fitted_widths(&self.columns, &self.rows, masking_enabled);
        self.column_drag = None;
    }

    /// Takes the widths of `previous` when both grids have the same columns, so a re-run keeps
    /// the layout the user set. See `widths_for`.
    pub(crate) fn keep_widths_from(&mut self, previous: &DataGrid) {
        let fitted = std::mem::take(&mut self.column_widths);
        self.column_widths = widths_for(
            &self.columns,
            Some((&previous.columns, &previous.column_widths)),
            move || fitted,
        );
    }

    pub(crate) fn column_widths(&self) -> &[Pixels] {
        &self.column_widths
    }

    pub(crate) fn begin_column_drag(&mut self, column: usize, pointer_x: Pixels) {
        self.column_drag = self
            .column_widths
            .get(column)
            .map(|&start_width| ColumnDrag {
                column,
                start_pointer_x: pointer_x,
                start_width,
            });
    }

    pub(crate) fn drag_column(&mut self, column: usize, pointer_x: Pixels) {
        let Some(drag) = self.column_drag.filter(|drag| drag.column == column) else {
            return;
        };
        let width = width_from_pointer_delta(drag.start_width, drag.start_pointer_x, pointer_x);
        if let Some(slot) = self.column_widths.get_mut(column) {
            *slot = width;
        }
    }

    pub(crate) fn fit_column(&mut self, column: usize, filter: &str) {
        let Some(column_meta) = self.columns.get(column) else {
            return;
        };
        let visible = self.visible_indices(filter);
        let cells = visible
            .iter()
            .filter_map(|&row| self.rows.get(row))
            .filter_map(|cells| cells.get(column));
        let texts = display_texts(column_meta, cells, self.masking_enabled);
        let fitted = auto_fit_width(
            &column_meta.name,
            texts.iter().map(String::as_str),
            px(CELL_CHAR_WIDTH),
        );
        if let Some(slot) = self.column_widths.get_mut(column) {
            *slot = fitted;
        }
    }

    /// Keeps a sort across a re-fetch that replaces the grid.
    pub(crate) fn with_sort(mut self, sort: Option<SortSpec>) -> Self {
        self.sort = sort;
        self
    }

    pub(crate) fn columns(&self) -> &[ColumnMeta] {
        &self.columns
    }

    pub(crate) fn rows(&self) -> &[Vec<CellValue>] {
        &self.rows
    }

    pub(crate) fn rows_handle(&self) -> Arc<Vec<Vec<CellValue>>> {
        Arc::clone(&self.rows)
    }

    pub(crate) fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub(crate) fn sort_spec(&self) -> Option<SortSpec> {
        self.sort
    }

    /// The selected row's index into `rows`, when exactly one row is selected.
    pub(crate) fn selected(&self) -> Option<usize> {
        let selection = self.selection?;
        (selection.anchor == selection.extent).then_some(selection.anchor)
    }

    /// The cell that started the selection, when the selection is a cell selection.
    pub(crate) fn selected_cell(&self) -> Option<(usize, usize)> {
        let selection = self.selection?;
        Some((selection.anchor, selection.column?))
    }

    pub(crate) fn visible_selected_cell(&self, filter: &str) -> Option<(usize, usize)> {
        let (row, column) = self.selected_cell()?;
        self.visible_indices(filter)
            .contains(&row)
            .then_some((row, column))
    }

    pub(crate) fn select_cell(&mut self, row_index: usize, column_index: usize) {
        self.selection = Some(GridSelection {
            anchor: row_index,
            extent: row_index,
            column: Some(column_index),
        });
    }

    /// The selected row's index into `rows` when the row is visible under `filter`, else None.
    pub(crate) fn visible_selection(&self, filter: &str) -> Option<usize> {
        let row = self.selected()?;
        self.visible_indices(filter).contains(&row).then_some(row)
    }

    /// Extends the selection from its anchor to `row_index`, over the visible rows between them.
    /// Without a usable anchor under `filter`, the clicked cell starts a new selection.
    pub(crate) fn extend_selection(&mut self, row_index: usize, column_index: usize, filter: &str) {
        let visible = self.refresh_visible_indices(filter);
        let anchor = self
            .selection
            .map(|selection| selection.anchor)
            .filter(|anchor| visible.contains(anchor));
        let Some(anchor) = anchor else {
            self.select_cell(row_index, column_index);
            return;
        };
        let column = self.selection.and_then(|selection| selection.column);
        self.selection = Some(GridSelection {
            anchor,
            extent: row_index,
            column,
        });
    }

    /// The visible span `(first, last)` of positions in `visible` that the selection covers.
    fn selected_span(&self, visible: &[usize]) -> Option<(usize, usize)> {
        let selection = self.selection?;
        let anchor = visible.iter().position(|&row| row == selection.anchor)?;
        let extent = visible.iter().position(|&row| row == selection.extent)?;
        Some((anchor.min(extent), anchor.max(extent)))
    }

    /// The selected rows in visible order, under `filter`.
    fn selected_rows(&self, filter: &str) -> Vec<usize> {
        let visible = self.visible_indices(filter);
        match self.selected_span(&visible) {
            Some((first, last)) => visible[first..=last].to_vec(),
            None => Vec::new(),
        }
    }

    /// What Cmd+C copies: a range of two or more rows copies those rows, and a single cell copies
    /// its value. Rows at or past `loaded_rows` are left out, as they have no loaded values.
    pub(crate) fn copy_scope(&self, filter: &str, loaded_rows: usize) -> Option<CopyScope> {
        let rows: Vec<usize> = self
            .selected_rows(filter)
            .into_iter()
            .filter(|&row| row < loaded_rows)
            .collect();
        match (rows.as_slice(), self.selection.and_then(|s| s.column)) {
            ([], _) => None,
            ([row], Some(column)) => Some(CopyScope::Cell { row: *row, column }),
            _ => Some(CopyScope::Rows(rows)),
        }
    }

    /// The text Cmd+C puts on the clipboard for the current selection. `None` when nothing is
    /// selected or the selection is hidden by the filter.
    pub(crate) fn copy_selection_text(
        &self,
        filter: &str,
        loaded_rows: usize,
    ) -> anyhow::Result<Option<String>> {
        match self.copy_scope(filter, loaded_rows) {
            None => Ok(None),
            Some(CopyScope::Rows(rows)) => self
                .format_indices(CopyFormat::Tsv, &rows, None, None)
                .map(Some),
            Some(CopyScope::Cell { row, column }) => Ok(self
                .rows
                .get(row)
                .and_then(|cells| cells.get(column))
                .map(cell_text)),
        }
    }

    /// The text a "Copy as" choice puts on the clipboard. When the selected rows are hidden by
    /// the filter, or nothing is selected, every visible row is copied. `column` matters only for
    /// `CopyFormat::SqlInList`.
    pub(crate) fn copy_as_text(
        &self,
        format: CopyFormat,
        column: Option<usize>,
        filter: &str,
        source_table: Option<&(String, String)>,
        loaded_rows: usize,
    ) -> anyhow::Result<Option<String>> {
        let selected = match self.selection {
            Some(_) => self.selected_rows(filter),
            None => Vec::new(),
        };
        let rows: Vec<usize> = if selected.is_empty() {
            self.visible_indices(filter).to_vec()
        } else {
            selected
        }
        .into_iter()
        .filter(|&row| row < loaded_rows)
        .collect();
        if rows.is_empty() {
            return Ok(None);
        }
        self.format_indices(format, &rows, column, source_table)
            .map(Some)
    }

    /// Every visible row in `format`, ignoring the selection. Used by the file exports.
    pub(crate) fn format_visible(
        &self,
        format: CopyFormat,
        filter: &str,
    ) -> anyhow::Result<String> {
        let rows = self.visible_indices(filter);
        self.format_indices(format, &rows, None, None)
    }

    fn format_indices(
        &self,
        format: CopyFormat,
        row_indices: &[usize],
        column: Option<usize>,
        source_table: Option<&(String, String)>,
    ) -> anyhow::Result<String> {
        format_rows(
            format,
            &CopyInput {
                columns: &self.columns,
                rows: &self.rows,
                row_indices,
                column,
                source_table,
            },
        )
    }

    /// Whether a click on this cell falls inside the selection under `filter`. A row selection
    /// covers every column, and a range of rows covers every column of its rows.
    pub(crate) fn is_cell_selected(
        &self,
        row_index: usize,
        column_index: usize,
        filter: &str,
    ) -> bool {
        let rows = self.selected_rows(filter);
        if !rows.contains(&row_index) {
            return false;
        }
        if rows.len() > 1 {
            return true;
        }
        match self.selection.and_then(|selection| selection.column) {
            Some(column) => column == column_index,
            None => true,
        }
    }

    /// Sorts by `column`, or flips the direction when it already is the sort column.
    pub(crate) fn toggle_sort(&mut self, column: usize) {
        self.sort = Some(match self.sort {
            Some(current) if current.column == column => SortSpec {
                column,
                ascending: !current.ascending,
            },
            _ => SortSpec {
                column,
                ascending: true,
            },
        });
    }

    /// Selects the row at `row_index` in `rows`, or clears the selection when it is already
    /// selected.
    pub(crate) fn toggle_selection(&mut self, row_index: usize) {
        if self.selected() == Some(row_index) {
            self.clear_selection();
        } else {
            self.selection = Some(GridSelection {
                anchor: row_index,
                extent: row_index,
                column: None,
            });
        }
    }

    pub(crate) fn clear_selection(&mut self) {
        self.selection = None;
    }

    /// Replaces the rows and keeps the sort and selection.
    pub(crate) fn replace_rows(&mut self, rows: Vec<Vec<CellValue>>) {
        self.rows = Arc::new(rows);
        self.visible = None;
    }

    /// Appends a fetched page. Appends in place when this grid holds the only handle to its rows.
    pub(crate) fn append_rows(&mut self, rows: Vec<Vec<CellValue>>) {
        Arc::make_mut(&mut self.rows).extend(rows);
        self.visible = None;
    }

    /// Moves the rows out, without copying when this grid holds the only handle. The grid keeps
    /// its columns, sort and selection but no rows.
    pub(crate) fn take_rows(&mut self) -> Vec<Vec<CellValue>> {
        self.visible = None;
        Arc::unwrap_or_clone(std::mem::take(&mut self.rows))
    }

    /// Indices into `rows` in visible order for `filter`, reusing the cache when it is valid.
    pub(crate) fn visible_indices(&self, filter: &str) -> Arc<Vec<usize>> {
        self.cached_visible_indices(filter)
            .unwrap_or_else(|| Arc::new(visible_row_indices(&self.rows, filter, self.sort)))
    }

    /// Like `visible_indices`, but stores a fresh result for the next call.
    pub(crate) fn refresh_visible_indices(&mut self, filter: &str) -> Arc<Vec<usize>> {
        if let Some(indices) = self.cached_visible_indices(filter) {
            return indices;
        }
        let indices = Arc::new(visible_row_indices(&self.rows, filter, self.sort));
        self.visible = Some(VisibleRows {
            sort: self.sort,
            filter: filter.to_string(),
            indices: Arc::clone(&indices),
        });
        indices
    }

    fn cached_visible_indices(&self, filter: &str) -> Option<Arc<Vec<usize>>> {
        let cached = self.visible.as_ref()?;
        (cached.sort == self.sort && cached.filter == filter).then(|| Arc::clone(&cached.indices))
    }

    /// The visible rows in display order, for copy and export.
    pub(crate) fn visible_rows(&self, filter: &str) -> Vec<&Vec<CellValue>> {
        visible_row_refs(&self.rows, &self.visible_indices(filter))
    }
}

/// The text and colour a cell is drawn with. NULL is dimmed, long text is cut, and masking
/// applies to the column's name.
pub(crate) fn cell_view(
    cell: &CellValue,
    column: Option<&ColumnMeta>,
    masking_enabled: bool,
) -> (String, Color) {
    if matches!(cell, CellValue::Null) {
        return ("NULL".to_string(), Color::Disabled);
    }
    let display = truncate_display(cell.display());
    let column_name = column.map_or("", |column| column.name.as_str());
    let display = mask_cell_display(&display, column_name, masking_enabled);
    let type_name = column.map_or("", |column| column.type_name.as_str());
    (display, type_color(type_name))
}

fn truncate_display(raw: String) -> String {
    if raw.chars().count() > MAX_CELL_DISPLAY_CHARS {
        let truncated: String = raw.chars().take(MAX_CELL_DISPLAY_CHARS).collect();
        format!("{truncated}...")
    } else {
        raw
    }
}

fn type_color(type_name: &str) -> Color {
    match type_name {
        "int4" | "int8" | "float4" | "float8" | "numeric" => Color::Accent,
        "bool" => Color::Warning,
        _ => Color::Default,
    }
}

fn fitted_widths(
    columns: &[ColumnMeta],
    rows: &[Vec<CellValue>],
    masking_enabled: bool,
) -> Vec<Pixels> {
    columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let cells = rows.iter().filter_map(|row| row.get(index));
            let texts = display_texts(column, cells, masking_enabled);
            auto_fit_width(
                &column.name,
                texts.iter().map(String::as_str),
                px(CELL_CHAR_WIDTH),
            )
        })
        .collect()
}

fn display_texts<'a>(
    column: &ColumnMeta,
    cells: impl Iterator<Item = &'a CellValue>,
    masking_enabled: bool,
) -> Vec<String> {
    cells
        .map(|cell| cell_view(cell, Some(column), masking_enabled).0)
        .collect()
}

/// What `render_table` needs beyond the grid itself.
pub(crate) struct TableOptions {
    pub(crate) interaction: Entity<TableInteractionState>,
    pub(crate) masking_enabled: bool,
    pub(crate) overrides: Option<CellOverrides>,
    pub(crate) on_sort: GridCallback,
    /// Called while a header border is dragged.
    pub(crate) on_begin_column_drag: ColumnPointerCallback,
    pub(crate) on_resize_column: ColumnPointerCallback,
    /// Called when a header border is double-clicked, to fit that column to the visible rows.
    pub(crate) on_fit_column: GridCallback,
    pub(crate) on_select: GridCallback,
    /// When set, cells are clickable and a click on a cell does not select its row.
    pub(crate) on_cell_click: Option<CellCallback>,
    /// When set, each cell has a context menu that reports its choice through this callback.
    pub(crate) on_cell_menu: Option<CellMenuCallback>,
}

/// Draws the header and the visible rows of `grid`. `visible` must be the grid's visible indices
/// for the current filter.
pub(crate) fn render_table(
    grid: &DataGrid,
    visible: Arc<Vec<usize>>,
    options: TableOptions,
    cx: &App,
) -> impl IntoElement + use<> {
    let TableOptions {
        interaction,
        masking_enabled,
        overrides,
        on_sort,
        on_begin_column_drag,
        on_resize_column,
        on_fit_column,
        on_select,
        on_cell_click,
        on_cell_menu,
    } = options;
    let columns = grid.columns();
    let sort = grid.sort_spec();
    let selected_span = grid.selected_span(&visible);
    let selected_cell = grid.selected_cell();
    let selection_bg = cx.theme().colors().element_selected;

    let mut header_cells: Vec<AnyElement> = vec![
        Label::new("#")
            .size(LabelSize::XSmall)
            .color(Color::Disabled)
            .into_any_element(),
    ];
    for (column_index, column) in columns.iter().enumerate() {
        let sort_indicator = match sort {
            Some(spec) if spec.column == column_index => {
                if spec.ascending {
                    " ^"
                } else {
                    " v"
                }
            }
            _ => "",
        };
        header_cells.push(header_cell(
            column_index,
            format!("{}{sort_indicator}", column.name),
            Rc::clone(&on_sort),
            Rc::clone(&on_begin_column_drag),
            Rc::clone(&on_fit_column),
        ));
    }

    let row_count = visible.len();
    let col_count = columns.len() + 1; // +1 for row number column
    let visible_for_clicks = Arc::clone(&visible);
    let width_config = table_width_config(grid.column_widths());

    let table = Table::new(col_count)
        .width_config(width_config)
        .header(header_cells)
        .striped()
        .uniform_list("result-data", row_count, {
            let columns = columns.to_vec();
            let rows = grid.rows_handle();
            let on_cell_click = on_cell_click.clone();
            let on_cell_menu = on_cell_menu.clone();
            move |range, _window, _cx| {
                visible
                    .get(range.clone())
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|&row_index| rows.get(row_index).map(|row| (row_index, row)))
                    .enumerate()
                    .map(|(local_index, (row_index, row))| {
                        let mut cells: Vec<AnyElement> = vec![
                            Label::new((range.start + local_index + 1).to_string())
                                .size(LabelSize::XSmall)
                                .color(Color::Disabled)
                                .into_any_element(),
                        ];
                        for (column_index, cell) in row.iter().enumerate() {
                            let (text, color, strikethrough) = overrides
                                .as_ref()
                                .and_then(|overrides| overrides(row_index, column_index))
                                .map_or_else(
                                    || {
                                        let (text, color) = cell_view(
                                            cell,
                                            columns.get(column_index),
                                            masking_enabled,
                                        );
                                        (text, color, false)
                                    },
                                    |view| (view.text, view.color, view.strikethrough),
                                );
                            let label = Label::new(text).size(LabelSize::XSmall).color(color);
                            let label = if strikethrough {
                                label.strikethrough()
                            } else {
                                label
                            };
                            let highlighted = selected_cell == Some((row_index, column_index));
                            let cell_element = match &on_cell_click {
                                Some(on_click) => {
                                    let on_click = Rc::clone(on_click);
                                    div()
                                        .id(SharedString::from(format!(
                                            "cell-{row_index}-{column_index}"
                                        )))
                                        .cursor_pointer()
                                        .on_click(move |event, window, cx| {
                                            let click = CellClick {
                                                double: event.click_count() >= 2,
                                                shift: event.modifiers().shift,
                                            };
                                            on_click(row_index, column_index, click, window, cx);
                                            cx.stop_propagation();
                                        })
                                        .child(label)
                                        .when(highlighted, |cell| cell.bg(selection_bg))
                                        .into_any_element()
                                }
                                None => div()
                                    .child(label)
                                    .when(highlighted, |cell| cell.bg(selection_bg))
                                    .into_any_element(),
                            };
                            cells.push(match &on_cell_menu {
                                Some(on_menu) => {
                                    let on_menu = Rc::clone(on_menu);
                                    right_click_menu(SharedString::from(format!(
                                        "cell-menu-{row_index}-{column_index}"
                                    )))
                                    .trigger(move |_, _, _| cell_element)
                                    .menu(move |window, cx| {
                                        build_cell_menu(
                                            Rc::clone(&on_menu),
                                            row_index,
                                            column_index,
                                            window,
                                            cx,
                                        )
                                    })
                                    .into_any_element()
                                }
                                None => cell_element,
                            });
                        }
                        cells
                    })
                    .collect()
            }
        })
        .interactable(&interaction)
        .map_row({
            move |(position, row_div), _window, _cx| {
                let Some(&row_index) = visible_for_clicks.get(position) else {
                    return row_div.into_any_element();
                };
                let on_select = Rc::clone(&on_select);
                let in_selection =
                    selected_span.is_some_and(|(first, last)| (first..=last).contains(&position));
                row_div
                    .when(in_selection, |row| row.bg(selection_bg))
                    .cursor_pointer()
                    .on_click(move |_, window, cx| on_select(row_index, window, cx))
                    .into_any_element()
            }
        });

    div()
        .id("grid-body")
        .size_full()
        .on_drag_move::<DraggedGridColumn>(move |event, window, cx| {
            let column = event.drag(cx).0;
            on_resize_column(column, event.event.position.x, window, cx);
        })
        .child(table)
}

/// A click on the header sorts. The strip at its right edge drags the width, and a double-click
/// on that strip fits the column to the visible rows.
fn header_cell(
    column_index: usize,
    label: String,
    on_sort: GridCallback,
    on_begin_drag: ColumnPointerCallback,
    on_fit: GridCallback,
) -> AnyElement {
    let resize_handle = div()
        .id(SharedString::from(format!("col-resize-{column_index}")))
        .absolute()
        .top_0()
        .right_0()
        .h_full()
        .w(px(RESIZE_HANDLE_WIDTH))
        .cursor_col_resize()
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            on_begin_drag(column_index, event.position.x, window, cx);
        })
        .on_click(move |event, window, cx| {
            if event.click_count() >= 2 {
                on_fit(column_index, window, cx);
            }
            // Keeps a border click from also sorting the column.
            cx.stop_propagation();
        })
        .on_drag(DraggedGridColumn(column_index), |_, _, _, cx| {
            cx.new(|_| Empty)
        });
    div()
        .id(SharedString::from(format!("col-h-{column_index}")))
        .relative()
        .cursor_pointer()
        .on_click(move |_, window, cx| on_sort(column_index, window, cx))
        .child(
            Label::new(label)
                .size(LabelSize::XSmall)
                .weight(FontWeight::SEMIBOLD),
        )
        .child(resize_handle)
        .into_any_element()
}

/// The table's width is the sum of the columns, so it scrolls sideways when they are wider than
/// the panel.
fn table_width_config(column_widths: &[Pixels]) -> ColumnWidthConfig {
    let widths: Vec<Pixels> = std::iter::once(px(ROW_NUMBER_COLUMN_WIDTH))
        .chain(column_widths.iter().copied())
        .collect();
    let total: Pixels = widths.iter().copied().sum();
    let column_count = widths.len();
    let definite = widths
        .into_iter()
        .map(|width| DefiniteLength::Absolute(AbsoluteLength::Pixels(width)))
        .collect::<Vec<_>>();
    ColumnWidthConfig::Static {
        widths: StaticColumnWidths::Explicit(definite.into_table_row(column_count)),
        table_width: Some(DefiniteLength::Absolute(AbsoluteLength::Pixels(total))),
    }
}

/// Mask a cell's display value when data masking is enabled.
/// Fully masks sensitive columns (passwords, tokens, etc.) and partially masks PII columns.
fn mask_cell_display(value: &str, column_name: &str, masking_enabled: bool) -> String {
    if !masking_enabled {
        return value.to_string();
    }

    let name_lower = column_name.to_lowercase();

    let is_sensitive = [
        "password",
        "passwd",
        "pwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "access_key",
        "private_key",
        "credit_card",
        "card_number",
        "cvv",
        "ssn",
        "social_security",
    ]
    .iter()
    .any(|p| name_lower.contains(p));

    let is_pii = ["email", "phone", "mobile", "address", "birth", "dob"]
        .iter()
        .any(|p| name_lower.contains(p));

    if is_sensitive {
        "****".to_string()
    } else if is_pii && value.len() > 4 {
        let end = value
            .char_indices()
            .nth(2)
            .map(|(i, _)| i)
            .unwrap_or(value.len());
        format!("{}***", &value[..end])
    } else {
        value.to_string()
    }
}

/// Which column the grid is ordered by, and in which direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SortSpec {
    pub(crate) column: usize,
    pub(crate) ascending: bool,
}

/// Row indices in display order: the rows matching `filter` (case-insensitive substring of any
/// cell), sorted by `sort`. Ties keep their original order in both directions.
fn visible_row_indices(
    rows: &[Vec<CellValue>],
    filter: &str,
    sort: Option<SortSpec>,
) -> Vec<usize> {
    let needle = filter.to_lowercase();
    let matching: Vec<(usize, &Vec<CellValue>)> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| needle.is_empty() || row_matches(row, &needle))
        .collect();
    let Some(SortSpec { column, ascending }) = sort else {
        return matching.into_iter().map(|(index, _)| index).collect();
    };

    // Keys are built once per row, so the comparator does no parsing or allocation.
    let mut keyed: Vec<(SortKey, usize)> = matching
        .into_iter()
        .map(|(index, row)| (sort_key(row.get(column)), index))
        .collect();
    keyed.sort_by(|(left, _), (right, _)| {
        let ordering = compare_sort_keys(left, right);
        if ascending {
            ordering
        } else {
            ordering.reverse()
        }
    });
    keyed.into_iter().map(|(_, index)| index).collect()
}

fn visible_row_refs<'a>(rows: &'a [Vec<CellValue>], visible: &[usize]) -> Vec<&'a Vec<CellValue>> {
    visible
        .iter()
        .filter_map(|&index| rows.get(index))
        .collect()
}

fn row_matches(row: &[CellValue], needle: &str) -> bool {
    row.iter()
        .any(|cell| cell.display().to_lowercase().contains(needle))
}

/// A cell reduced to what the grid sorts by.
enum SortKey {
    Boolean(bool),
    Integer(i64),
    /// Float and Numeric values. `text` breaks ties between equal numbers.
    Decimal {
        value: f64,
        text: String,
    },
    Text(String),
    /// Ranks after every other key, so NULLs come last ascending and first descending.
    Null,
}

fn sort_key(cell: Option<&CellValue>) -> SortKey {
    match cell {
        None | Some(CellValue::Null) => SortKey::Null,
        Some(CellValue::Boolean(value)) => SortKey::Boolean(*value),
        Some(CellValue::Integer(value)) => SortKey::Integer(*value),
        Some(CellValue::Float(value)) => SortKey::Decimal {
            value: *value,
            text: value.to_string(),
        },
        Some(CellValue::Numeric(text)) => match text.parse::<f64>() {
            Ok(value) => SortKey::Decimal {
                value,
                text: text.clone(),
            },
            Err(_) => SortKey::Text(text.clone()),
        },
        Some(other) => SortKey::Text(other.display()),
    }
}

fn compare_sort_keys(left: &SortKey, right: &SortKey) -> Ordering {
    match (left, right) {
        (SortKey::Null, SortKey::Null) => Ordering::Equal,
        (SortKey::Null, _) => Ordering::Greater,
        (_, SortKey::Null) => Ordering::Less,
        (SortKey::Boolean(a), SortKey::Boolean(b)) => a.cmp(b),
        (SortKey::Integer(a), SortKey::Integer(b)) => a.cmp(b),
        (SortKey::Text(a), SortKey::Text(b)) => a.cmp(b),
        (
            SortKey::Integer(_) | SortKey::Decimal { .. },
            SortKey::Integer(_) | SortKey::Decimal { .. },
        ) => compare_numbers(left, right),
        _ => sort_rank(left).cmp(&sort_rank(right)),
    }
}

/// Numbers order by value first. Equal values then order by variant (Integer before Decimal) and
/// exactly within the variant. An i64 and an f64 can round to the same value, so comparing by
/// value alone would not be a total order.
fn compare_numbers(left: &SortKey, right: &SortKey) -> Ordering {
    number_value(left)
        .total_cmp(&number_value(right))
        .then_with(|| number_rank(left).cmp(&number_rank(right)))
        .then_with(|| match (left, right) {
            (SortKey::Integer(a), SortKey::Integer(b)) => a.cmp(b),
            (SortKey::Decimal { text: a, .. }, SortKey::Decimal { text: b, .. }) => a.cmp(b),
            _ => Ordering::Equal,
        })
}

fn number_rank(key: &SortKey) -> u8 {
    match key {
        SortKey::Integer(_) => 0,
        _ => 1,
    }
}

fn sort_rank(key: &SortKey) -> u8 {
    match key {
        SortKey::Boolean(_) => 0,
        SortKey::Integer(_) | SortKey::Decimal { .. } => 1,
        SortKey::Text(_) => 2,
        SortKey::Null => 3,
    }
}

fn number_value(key: &SortKey) -> f64 {
    match key {
        SortKey::Integer(value) => *value as f64,
        SortKey::Decimal { value, .. } => *value,
        _ => f64::NAN,
    }
}

#[cfg(test)]
mod tests;
