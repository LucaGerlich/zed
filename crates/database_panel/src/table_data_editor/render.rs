//! The table data editor's toolbar, action bar, grid body and root layout.

use std::rc::Rc;

use editor::Editor;
use gpui::{App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, Window, div};
use ui::prelude::*;
use ui::{Button, ButtonStyle, Label, LabelSize};

use crate::CopySelection;
use crate::copy_formats::CopyFormat;
use crate::data_grid::{
    CellCallback, CellClick, CellMenuAction, CellMenuCallback, ColumnPointerCallback, DataGrid,
    GridCallback, TableOptions, copy_as_popover, render_table,
};

use super::TableDataEditor;
use super::pending::off_page_note;

impl TableDataEditor {
    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .px_2()
            .py_1()
            .gap_1()
            .items_center()
            .child(input_field(
                &self.where_editor,
                cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "enter" {
                        this.request_reload(window, cx);
                    }
                }),
                cx,
            ))
            .child(input_field(
                &self.order_editor,
                cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "enter" {
                        this.request_reload(window, cx);
                    }
                }),
                cx,
            ))
            .child(
                Button::new("data-editor-apply", "Apply")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .disabled(self.busy || !self.can_load())
                    .on_click(cx.listener(|this, _, window, cx| this.request_reload(window, cx))),
            )
            .child(
                Button::new("data-editor-refresh", "Refresh")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.request_refresh(window, cx))),
            )
    }

    fn render_actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let editable = self.editable();
        let has_pending = !self.pending.is_empty();
        let has_selection = self.grid.as_ref().and_then(DataGrid::selected).is_some();
        let idle = !self.busy && self.can_load();
        let mut status = self.row_count_label();
        if self.has_more {
            status.push_str(", more available");
        }
        if has_pending {
            status = format!(
                "{} pending changes \u{b7} {status}",
                self.pending.change_count()
            );
        }
        let action = |id: &'static str, label: &'static str, enabled: bool| {
            Button::new(id, label)
                .style(ButtonStyle::Subtle)
                .label_size(LabelSize::XSmall)
                .disabled(!enabled)
        };
        h_flex()
            .px_2()
            .py_1()
            .gap_1()
            .items_center()
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .child(
                action("data-editor-add", "Add row", editable)
                    .on_click(cx.listener(|this, _, _window, cx| this.add_row(cx))),
            )
            .child(
                action("data-editor-delete", "Delete", editable && has_selection)
                    .on_click(cx.listener(|this, _, _window, cx| this.delete_selected_row(cx))),
            )
            .child(
                action("data-editor-revert", "Revert", has_pending && has_selection)
                    .on_click(cx.listener(|this, _, _window, cx| this.revert_selected_row(cx))),
            )
            .child(
                action("data-editor-revert-all", "Revert all", has_pending)
                    .on_click(cx.listener(|this, _, _window, cx| this.revert_all(cx))),
            )
            .child(
                action("data-editor-preview", "Preview SQL", has_pending)
                    .on_click(cx.listener(|this, _, window, cx| this.preview_sql(window, cx))),
            )
            .child(
                action("data-editor-save", "Save", has_pending && idle)
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            )
            .child(copy_as_popover(
                "data-editor-copy-as",
                cx.entity().downgrade(),
                |editor: &mut TableDataEditor, format: CopyFormat, cx| {
                    editor.copy_as(format, None, cx);
                },
            ))
            .child(div().flex_1())
            .child(
                Label::new(status)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .when(self.has_more, |row| {
                // Without an open cursor, paging cannot continue until the page is reloaded.
                let can_page = self.cursor.get().is_some();
                let label = if can_page {
                    "Load more"
                } else {
                    "Refresh to load more"
                };
                row.child(
                    Button::new("data-editor-load-more", label)
                        .style(ButtonStyle::Subtle)
                        .label_size(LabelSize::XSmall)
                        .disabled(self.busy || !self.can_load() || !can_page)
                        .on_click(cx.listener(|this, _, _window, cx| this.load_next_page(cx))),
                )
            })
    }

    fn row_count_label(&self) -> String {
        let rows = self.grid.as_ref().map_or(0, DataGrid::row_count);
        let key = if self.meta.primary_key.is_empty() {
            "no key".to_string()
        } else {
            format!("key: {}", self.meta.primary_key.join(", "))
        };
        let mut label = format!(
            "{rows} rows \u{b7} {} columns \u{b7} {key}",
            self.meta.columns.len()
        );
        if self.truncated {
            label.push_str(" (truncated)");
        }
        label
    }

    fn render_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(error) = &self.error {
            return Label::new(error.clone())
                .size(LabelSize::XSmall)
                .color(Color::Error)
                .into_any_element();
        }
        let Some(grid) = self.grid.as_ref() else {
            let message = if self.busy {
                "Loading..."
            } else {
                "No rows loaded"
            };
            return Label::new(message)
                .size(LabelSize::XSmall)
                .color(Color::Muted)
                .into_any_element();
        };
        let visible = grid.visible_indices("");
        let weak = cx.entity().downgrade();
        let on_sort: GridCallback = {
            let weak = weak.clone();
            Rc::new(move |column: usize, _window: &mut Window, cx: &mut App| {
                if let Err(error) = weak.update(cx, |editor, cx| editor.sort_column(column, cx)) {
                    tracing::warn!(%error, "table editor closed before a sort");
                }
            })
        };
        let on_begin_column_drag: ColumnPointerCallback = {
            let weak = weak.clone();
            Rc::new(
                move |column: usize, pointer_x: Pixels, _window: &mut Window, cx: &mut App| {
                    if let Err(error) = weak.update(cx, |editor, cx| {
                        editor.begin_column_drag(column, pointer_x, cx)
                    }) {
                        tracing::warn!(%error, "table editor closed before a column drag");
                    }
                },
            )
        };
        let on_resize_column: ColumnPointerCallback = {
            let weak = weak.clone();
            Rc::new(
                move |column: usize, pointer_x: Pixels, _window: &mut Window, cx: &mut App| {
                    if let Err(error) =
                        weak.update(cx, |editor, cx| editor.resize_column(column, pointer_x, cx))
                    {
                        tracing::warn!(%error, "table editor closed before a column resize");
                    }
                },
            )
        };
        let on_fit_column: GridCallback = {
            let weak = weak.clone();
            Rc::new(move |column: usize, _window: &mut Window, cx: &mut App| {
                if let Err(error) = weak.update(cx, |editor, cx| editor.fit_column(column, cx)) {
                    tracing::warn!(%error, "table editor closed before a column fit");
                }
            })
        };
        let on_select: GridCallback = Rc::new(
            move |row_index: usize, _window: &mut Window, cx: &mut App| {
                if let Err(error) = weak.update(cx, |editor, cx| editor.select_row(row_index, cx)) {
                    tracing::warn!(%error, "table editor closed before a row selection");
                }
            },
        );
        let weak_cells = cx.entity().downgrade();
        let on_cell_click: CellCallback = Rc::new(
            move |row_index: usize,
                  column: usize,
                  click: CellClick,
                  window: &mut Window,
                  cx: &mut App| {
                let clicked = weak_cells.update(cx, |editor, cx| {
                    editor.cell_clicked(row_index, column, click, window, cx);
                });
                if let Err(error) = clicked {
                    tracing::warn!(%error, "table editor closed before a cell click");
                }
            },
        );
        let weak_menu = cx.entity().downgrade();
        let on_cell_menu: CellMenuCallback = Rc::new(
            move |row_index: usize,
                  column: usize,
                  action: CellMenuAction,
                  window: &mut Window,
                  cx: &mut App| {
                let chosen = weak_menu.update(cx, |editor, cx| {
                    editor.cell_menu_action(row_index, column, action, window, cx);
                });
                if let Err(error) = chosen {
                    tracing::warn!(%error, "table editor closed before a cell menu choice");
                }
            },
        );
        render_table(
            grid,
            visible,
            TableOptions {
                interaction: self.table_interaction.clone(),
                // Editing needs the real values, so masking stays off in the editor.
                masking_enabled: false,
                overrides: self.grid_overrides(),
                on_sort,
                on_begin_column_drag,
                on_resize_column,
                on_fit_column,
                on_select,
                on_cell_click: Some(on_cell_click),
                on_cell_menu: Some(on_cell_menu),
            },
            cx,
        )
        .into_any_element()
    }
}

pub(super) fn sql_input(
    placeholder: &'static str,
    window: &mut Window,
    cx: &mut Context<TableDataEditor>,
) -> Entity<Editor> {
    cx.new(|cx| {
        let mut editor = Editor::single_line(window, cx);
        editor.set_placeholder_text(placeholder, window, cx);
        editor
    })
}

pub(super) fn input_field(
    editor: &Entity<Editor>,
    on_key_down: impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static,
    cx: &Context<TableDataEditor>,
) -> impl IntoElement {
    div()
        .flex_1()
        .on_key_down(on_key_down)
        .h(px(28.))
        .px_1()
        .bg(cx.theme().colors().editor_background)
        .border_1()
        .border_color(cx.theme().colors().border)
        .rounded_sm()
        .child(editor.clone())
}

impl Focusable for TableDataEditor {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<()> for TableDataEditor {}

impl Render for TableDataEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let banner = self.banner();
        let message = self
            .save_error
            .clone()
            .map(|text| (text, Color::Error))
            .or_else(|| self.edit_message.clone().map(|text| (text, Color::Muted)));
        let body = match self.render_overlay(cx) {
            Some(overlay) => overlay,
            None => self.render_body(cx).into_any_element(),
        };
        v_flex()
            .size_full()
            .key_context("PgTableDataEditor")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &CopySelection, _window, cx| {
                this.copy_selection(cx);
            }))
            .child(self.render_toolbar(cx))
            .when_some(banner, |column, (text, color)| {
                column.child(
                    div()
                        .px_2()
                        .py_1()
                        .child(Label::new(text).size(LabelSize::XSmall).color(color)),
                )
            })
            .when_some(
                off_page_note(self.off_page_pending_rows()),
                |column, text| {
                    column.child(
                        div().px_2().py_1().child(
                            Label::new(text)
                                .size(LabelSize::XSmall)
                                .color(Color::Warning),
                        ),
                    )
                },
            )
            .when_some(self.render_edit_strip(cx), |column, strip| {
                column.child(strip)
            })
            .when_some(message, |column, (text, color)| {
                column.child(
                    div()
                        .px_2()
                        .py_1()
                        .child(Label::new(text).size(LabelSize::XSmall).color(color)),
                )
            })
            .child(
                div()
                    .id("data-editor-body")
                    .track_focus(&self.grid_focus)
                    .flex_1()
                    .overflow_hidden()
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        // Shift+Enter opens the cell viewer, so it must not start an edit.
                        if event.keystroke.key == "enter"
                            && !event.keystroke.modifiers.shift
                            && this.inline_edit.is_none()
                            && this.overlay.is_none()
                        {
                            this.begin_inline_edit(window, cx);
                        }
                    }))
                    .child(body),
            )
            .child(self.render_actions(cx))
    }
}
