use std::rc::Rc;

use gpui::{App, Context, Entity, IntoElement, WeakEntity, Window};
use ui::prelude::*;
use ui::{ContextMenu, PopoverMenu, Tooltip};

use super::{CellMenuAction, CellMenuCallback};
use crate::copy_formats::{COPY_AS_CHOICES, CopyFormat};

pub(super) fn build_cell_menu(
    on_action: CellMenuCallback,
    row_index: usize,
    column_index: usize,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    ContextMenu::build(window, cx, move |menu, _window, _cx| {
        let copy_action = Rc::clone(&on_action);
        let view_action = Rc::clone(&on_action);
        let copy_as_action = on_action;
        menu.entry("Copy", None, move |window, cx| {
            copy_action(row_index, column_index, CellMenuAction::Copy, window, cx);
        })
        .submenu("Copy as", move |submenu, _window, _cx| {
            COPY_AS_CHOICES
                .iter()
                .fold(submenu, |submenu, &(label, format)| {
                    let on_action = Rc::clone(&copy_as_action);
                    submenu.entry(label, None, move |window, cx| {
                        on_action(
                            row_index,
                            column_index,
                            CellMenuAction::CopyAs(format),
                            window,
                            cx,
                        );
                    })
                })
        })
        .separator()
        .entry("View value", None, move |window, cx| {
            view_action(
                row_index,
                column_index,
                CellMenuAction::ViewValue,
                window,
                cx,
            );
        })
    })
}

/// A "Copy as" button whose menu runs `copy` on `owner` with the chosen format. The SQL IN list
/// needs a column, so it is left out of this menu.
pub(crate) fn copy_as_popover<T: 'static>(
    id: &'static str,
    owner: WeakEntity<T>,
    copy: fn(&mut T, CopyFormat, &mut Context<T>),
) -> impl IntoElement {
    PopoverMenu::new(id)
        .trigger(
            Button::new(format!("{id}-trigger"), "Copy as")
                .style(ButtonStyle::Subtle)
                .label_size(LabelSize::XSmall)
                .tooltip(Tooltip::text(
                    "Copy the selected rows, or every visible row, as text",
                )),
        )
        .menu(move |window, cx| {
            let owner = owner.clone();
            Some(ContextMenu::build(window, cx, move |menu, _window, _cx| {
                COPY_AS_CHOICES
                    .iter()
                    .filter(|(_, format)| *format != CopyFormat::SqlInList)
                    .fold(menu, |menu, &(label, format)| {
                        let owner = owner.clone();
                        menu.entry(label, None, move |_window, cx| {
                            owner.update(cx, |this, cx| copy(this, format, cx)).ok();
                        })
                    })
            }))
        })
}
