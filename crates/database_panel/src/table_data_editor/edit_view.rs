//! Rendering of the edit strip, the overlay panels, and the cell overrides for the grid.

use std::rc::Rc;

use gpui::{AnyElement, Context, KeyDownEvent, div};
use ui::prelude::*;
use ui::{Button, ButtonStyle, Label, LabelSize};

use pgblade_core::data_edit::{CellEdit, CellTarget};

use super::TableDataEditor;
use super::editing::Overlay;
use super::pending::{OverlayView, cell_overrides};
use super::render::input_field;
use crate::data_grid::CellOverrides;

impl TableDataEditor {
    /// The row and column editing state drawn as a strip above the grid.
    pub(super) fn render_edit_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(edit) = self.inline_edit.as_ref() {
            let column_name = self.column_name(edit.column).unwrap_or_default();
            return Some(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .items_center()
                    .child(
                        Label::new(format!("Editing {column_name}"))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(input_field(
                        &edit.input,
                        cx.listener(|this, event: &KeyDownEvent, window, cx| {
                            // The grid body handles Enter to start an edit; keep it from
                            // starting a new one right after this input commits.
                            cx.stop_propagation();
                            match event.keystroke.key.as_str() {
                                "enter" => this.commit_inline_edit(window, cx),
                                "escape" => this.cancel_inline_edit(cx),
                                _ => {}
                            }
                        }),
                        cx,
                    ))
                    .child(
                        Label::new("Enter commits \u{b7} Esc cancels")
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .into_any_element(),
            );
        }
        let is_insert = matches!(self.active_cell.as_ref()?.target, CellTarget::Inserted(_));
        Some(
            h_flex()
                .px_2()
                .py_1()
                .gap_1()
                .items_center()
                .child(
                    Button::new("data-editor-cell-edit", "Edit cell")
                        .style(ButtonStyle::Subtle)
                        .label_size(LabelSize::XSmall)
                        .disabled(!self.editable())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.begin_inline_edit(window, cx);
                        })),
                )
                .child(
                    Button::new("data-editor-cell-null", "Set NULL")
                        .style(ButtonStyle::Subtle)
                        .label_size(LabelSize::XSmall)
                        .disabled(!self.editable())
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.edit_active_cell(CellEdit::Null, cx);
                        })),
                )
                .child(
                    Button::new("data-editor-cell-empty", "Set empty string")
                        .style(ButtonStyle::Subtle)
                        .label_size(LabelSize::XSmall)
                        .disabled(!self.editable())
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.edit_active_cell(CellEdit::Value(String::new()), cx);
                        })),
                )
                .when(is_insert, |row| {
                    row.child(
                        Button::new("data-editor-cell-default", "Set DEFAULT")
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::XSmall)
                            .disabled(!self.editable())
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.edit_active_cell(CellEdit::Default, cx);
                            })),
                    )
                })
                .child(
                    Button::new("data-editor-cell-revert", "Revert cell")
                        .style(ButtonStyle::Subtle)
                        .label_size(LabelSize::XSmall)
                        .on_click(cx.listener(|this, _, _window, cx| this.revert_active_cell(cx))),
                )
                .child(div().flex_1())
                .child(
                    Label::new(if is_insert { "Added row" } else { "Table row" })
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
                .into_any_element(),
        )
    }

    /// The preview or viewer panel that replaces the grid, if one is open.
    pub(super) fn render_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (editor, title) = match self.overlay.as_ref()? {
            Overlay::Preview { editor } => (editor.clone(), "SQL that Save would run"),
            Overlay::Viewer { editor, .. } => (editor.clone(), "Edit value"),
        };
        let is_viewer = matches!(self.overlay, Some(Overlay::Viewer { .. }));
        let mut panel = v_flex()
            .size_full()
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .items_center()
                    .child(
                        Label::new(title)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(div().flex_1())
                    .when(is_viewer, |row| {
                        row.child(
                            Button::new("data-editor-viewer-apply", "Apply")
                                .style(ButtonStyle::Subtle)
                                .label_size(LabelSize::XSmall)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit_viewer(window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("data-editor-overlay-close", "Close")
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::XSmall)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_overlay(window, cx);
                            })),
                    ),
            )
            .child(div().flex_1().overflow_hidden().child(editor));
        if is_viewer {
            panel = panel.child(
                div().px_2().py_1().child(
                    Label::new("Edits here are staged, like inline edits. Apply to keep them.")
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                ),
            );
        }
        Some(panel.into_any_element())
    }

    /// Cell overrides that draw the pending changes over the grid rows.
    pub(super) fn grid_overrides(&self) -> Option<CellOverrides> {
        let grid = self.grid.as_ref()?;
        let overrides = cell_overrides(
            &OverlayView {
                pending: &self.pending,
                rows: grid.rows(),
                columns: grid.columns(),
                failed: self.failed_target.as_ref(),
            },
            |target| self.resolve_row(target),
        );
        let lookup: CellOverrides = Rc::new(move |row_index, column_index| {
            overrides.get(&(row_index, column_index)).cloned()
        });
        Some(lookup)
    }
}
