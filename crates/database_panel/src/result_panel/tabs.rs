use super::*;

impl ResultPanel {
    /// Generate a concise, meaningful tab label from a SQL statement.
    pub(super) fn smart_label(sql: &str) -> String {
        let trimmed = sql.trim();
        // ASCII-only uppercasing keeps byte offsets aligned with `trimmed`; full Unicode
        // uppercasing can change byte lengths (e.g. `ǰ`) and make the slice below panic.
        let upper = trimmed.to_ascii_uppercase();

        if upper.starts_with("SELECT") {
            // Try to extract table name after FROM
            if let Some(from_pos) = upper.find(" FROM ") {
                let after_from = &trimmed[from_pos + 6..];
                let table: String = after_from
                    .split_whitespace()
                    .next()
                    .unwrap_or("?")
                    .trim_matches('"')
                    .to_string();
                return format!("SELECT {table}");
            }
            return "SELECT".to_string();
        }
        if upper.starts_with("INSERT") {
            return "INSERT".to_string();
        }
        if upper.starts_with("UPDATE") {
            return "UPDATE".to_string();
        }
        if upper.starts_with("DELETE") {
            return "DELETE".to_string();
        }
        if upper.starts_with("EXPLAIN") {
            return "EXPLAIN".to_string();
        }
        if upper.starts_with("CREATE") {
            return "CREATE".to_string();
        }

        trimmed.chars().take(25).collect()
    }

    pub(super) fn allocate_tab_id(&mut self) -> u64 {
        let tab_id = self.tab_id_counter;
        self.tab_id_counter += 1;
        tab_id
    }

    pub(super) fn push_tab(&mut self, tab: ResultTab) {
        self.clear_active_selection();
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
    }

    pub(super) fn reset_view(&mut self) {
        self.clear_active_selection();
        self.filter_text.clear();
    }

    /// Selection belongs to the active grid, so it is dropped whenever the active tab changes.
    pub(super) fn clear_active_selection(&mut self) {
        if let Some(grid) = self.active_grid_mut() {
            grid.clear_selection();
        }
    }

    /// Makes `index` the active tab, dropping the selection of the tab being left.
    pub(super) fn activate_tab(&mut self, index: usize) {
        self.clear_active_selection();
        self.active_tab = index;
    }

    pub(super) fn active_grid(&self) -> Option<&DataGrid> {
        match &self.tabs.get(self.active_tab)?.state {
            ResultState::Success { grid, .. } => Some(grid),
            _ => None,
        }
    }

    pub(super) fn active_grid_mut(&mut self) -> Option<&mut DataGrid> {
        match &mut self.tabs.get_mut(self.active_tab)?.state {
            ResultState::Success { grid, .. } => Some(grid),
            _ => None,
        }
    }

    pub(super) fn tab_mut(&mut self, tab_id: u64) -> Option<&mut ResultTab> {
        self.tabs.iter_mut().find(|tab| tab.id == tab_id)
    }

    pub(super) fn set_tab_state(&mut self, tab_id: u64, mut state: ResultState) {
        let previous = self
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| &tab.state);
        if let (
            ResultState::Success { grid, .. },
            Some(ResultState::Success { grid: previous, .. }),
        ) = (&mut state, previous)
        {
            grid.keep_widths_from(previous);
        }
        if let Some(tab) = self.tab_mut(tab_id) {
            tab.state = state;
        }
    }

    pub(super) fn begin_column_drag(
        &mut self,
        column: usize,
        pointer_x: Pixels,
        cx: &mut Context<Self>,
    ) {
        if let Some(grid) = self.active_grid_mut() {
            grid.begin_column_drag(column, pointer_x);
            cx.notify();
        }
    }

    pub(super) fn resize_column(
        &mut self,
        column: usize,
        pointer_x: Pixels,
        cx: &mut Context<Self>,
    ) {
        if let Some(grid) = self.active_grid_mut() {
            grid.drag_column(column, pointer_x);
            cx.notify();
        }
    }

    pub(super) fn fit_column(&mut self, column: usize, cx: &mut Context<Self>) {
        let filter = self.filter_text.clone();
        if let Some(grid) = self.active_grid_mut() {
            grid.fit_column(column, &filter);
            cx.notify();
        }
    }

    pub(super) fn cursor_tab(&self) -> Option<&ResultTab> {
        let owner = self.cursor_owner?;
        self.tabs.iter().find(|tab| tab.id == owner)
    }

    pub(super) fn tab_exists(&self, tab_id: u64) -> bool {
        self.tabs.iter().any(|tab| tab.id == tab_id)
    }

    /// Close a tab by index. Pinned tabs are skipped.
    pub(super) fn close_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        if tab.pinned {
            return;
        }
        let tab_id = tab.id;
        self.release_cursor_of(tab_id, cx);
        self.clear_active_selection();
        self.tabs.remove(index);
        self.filter_text.clear();
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len().saturating_sub(1);
        }
        cx.notify();
    }

    /// Clear all unpinned result tabs. Pinned tabs are retained.
    pub(super) fn clear_all(&mut self, cx: &mut Context<Self>) {
        let closing: Vec<u64> = self
            .tabs
            .iter()
            .filter(|tab| !tab.pinned)
            .map(|tab| tab.id)
            .collect();
        for tab_id in closing {
            self.release_cursor_of(tab_id, cx);
        }
        self.clear_active_selection();
        self.tabs.retain(|tab| tab.pinned);
        self.filter_text.clear();
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len().saturating_sub(1);
        }
        cx.notify();
    }

    /// Toggle data masking for sensitive columns in query results.
    pub(super) fn toggle_data_masking(&mut self, cx: &mut Context<Self>) {
        self.data_masking_enabled = !self.data_masking_enabled;
        let enabled = self.data_masking_enabled;
        for tab in &mut self.tabs {
            if let ResultState::Success { grid, .. } = &mut tab.state {
                grid.set_masking(enabled);
            }
        }
        cx.notify();
    }
}
