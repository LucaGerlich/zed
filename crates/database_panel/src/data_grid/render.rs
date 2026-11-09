use super::*;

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

pub(super) fn fitted_widths(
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

pub(super) fn display_texts<'a>(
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
