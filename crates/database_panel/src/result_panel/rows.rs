use super::*;

impl ResultPanel {
    /// Select a row by index for inline editing.
    /// `row_index` indexes the grid's rows, so the selection survives sorting and filtering.
    pub(super) fn select_row(&mut self, row_index: usize, cx: &mut Context<Self>) {
        if let Some(grid) = self.active_grid_mut() {
            grid.toggle_selection(row_index);
        }
        cx.notify();
    }

    /// The request for the selected cell of the active result, read from the grid's full values.
    pub(crate) fn cell_viewer_request(&self) -> Result<CellViewerRequest, String> {
        let grid = self
            .active_grid()
            .ok_or_else(|| "Open a query result to view a cell".to_string())?;
        let (row_index, column_index) = grid
            .visible_selected_cell(&self.filter_text)
            .ok_or_else(|| "Select a cell first".to_string())?;
        grid_cell_request(grid, row_index, column_index)
    }

    pub(super) fn sort_active_column(&mut self, column: usize, cx: &mut Context<Self>) {
        if let Some(grid) = self.active_grid_mut() {
            grid.toggle_sort(column);
        }
        cx.notify();
    }

    /// The active tab's visible row indices, cached on the tab and refreshed when stale.
    pub(super) fn refresh_active_visible_rows(&mut self) -> Arc<Vec<usize>> {
        let filter_text = &self.filter_text;
        match self.tabs.get_mut(self.active_tab).map(|tab| &mut tab.state) {
            Some(ResultState::Success { grid, .. }) => grid.refresh_visible_indices(filter_text),
            _ => Arc::default(),
        }
    }

    /// Columns and the visible (filtered and sorted) rows of the active grid, for the UPDATE and
    /// DELETE generators.
    pub(super) fn active_visible_grid(&self) -> Option<(&[ColumnMeta], Vec<&Vec<CellValue>>)> {
        let grid = self.active_grid()?;
        Some((grid.columns(), grid.visible_rows(&self.filter_text)))
    }

    /// Cmd+C: the selected rows as TSV with a header, or the raw value of a single selected cell.
    pub(super) fn copy_selection(&mut self, cx: &mut Context<Self>) {
        let outcome = match self.active_grid() {
            Some(grid) => grid.copy_selection_text(&self.filter_text, grid.row_count()),
            None => return,
        };
        self.finish_copy(outcome, cx);
    }

    /// "Copy as": the selected rows, or every visible row when nothing is selected.
    pub(super) fn copy_as(
        &mut self,
        format: CopyFormat,
        column: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let outcome = match self
            .tabs
            .get(self.active_tab)
            .map(|tab| (&tab.state, &tab.source_table))
        {
            Some((ResultState::Success { grid, .. }, source_table)) => grid.copy_as_text(
                format,
                column,
                &self.filter_text,
                source_table.as_ref(),
                grid.row_count(),
            ),
            _ => return,
        };
        self.finish_copy(outcome, cx);
    }

    fn finish_copy(&mut self, outcome: anyhow::Result<Option<String>>, cx: &mut Context<Self>) {
        match outcome {
            Ok(Some(text)) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.copy_error = None;
            }
            Ok(None) => {}
            Err(error) => self.copy_error = Some(format!("{error:#}")),
        }
        cx.notify();
    }

    /// A click selects the cell. Shift-click extends the selection from its anchor instead.
    pub(super) fn click_cell(
        &mut self,
        row_index: usize,
        column_index: usize,
        shift: bool,
        cx: &mut Context<Self>,
    ) {
        let filter = self.filter_text.clone();
        if let Some(grid) = self.active_grid_mut() {
            if shift {
                grid.extend_selection(row_index, column_index, &filter);
            } else {
                grid.select_cell(row_index, column_index);
            }
        }
        cx.notify();
    }

    /// A context-menu choice on a cell. A cell outside the selection becomes the selection, so the
    /// choice applies to it alone. Viewing always targets the clicked cell.
    pub(super) fn cell_menu_action(
        &mut self,
        row_index: usize,
        column_index: usize,
        action: CellMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let filter = self.filter_text.clone();
        let keeps_selection = action != CellMenuAction::ViewValue
            && self
                .active_grid()
                .is_some_and(|grid| grid.is_cell_selected(row_index, column_index, &filter));
        if !keeps_selection {
            self.click_cell(row_index, column_index, false, cx);
        }
        match action {
            CellMenuAction::Copy => self.copy_selection(cx),
            CellMenuAction::CopyAs(format) => self.copy_as(format, Some(column_index), cx),
            CellMenuAction::ViewValue => window.dispatch_action(ViewCell.boxed_clone(), cx),
        }
    }
}
