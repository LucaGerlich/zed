# M4 — Transactions & results

Spec: `docs/pgblade-ide-spec.md` (binding, workflows 3, 5, 9). Branch `pgblade-ide`. Builds on M1–M3 (session API with cursor tokens, apply_changes, data grid, editor/connection binding, confirmations).

Outcome: manual-commit mode with a visible open-transaction indicator and Commit/Rollback, a cell viewer for large/JSON/binary values, rich copy formats, streaming export of full results to files, and resizable grid columns.

## Global Constraints

- Same as M1–M3 (`CLAUDE.md` rules; no `unwrap`/`expect`/`let _ =` outside tests; fmt + clippy `--deny warnings` + tests with RED evidence; conventional commits, no `Co-Authored-By`, never push).
- Transaction state shown to the user always comes from the session's tracked state (`in_transaction`), never from a UI-side guess.
- Closing a connection, a tab, or the app with an open user transaction asks: Commit / Rollback / Cancel (never silently rolls back or commits).
- Exports stream: never hold the whole result in memory; write incrementally to the file; cancellable; partial files are deleted on cancel/error (or clearly reported).
- File paths come from Zed's save dialog (`cx.prompt_for_new_path` or the current upstream equivalent); no hard-coded `~/Downloads`.
- All generated text formats escape correctly (CSV RFC 4180 quoting, JSON via serde_json, SQL via the shared literal/identifier helpers, Markdown pipes escaped).

---

### Task 1: Manual commit mode

Files: `crates/pgblade-core/src/driver.rs`, `crates/pgblade-postgres/src/session.rs`, `crates/pgblade-postgres/tests/integration.rs`, `crates/database_panel/src/{connection_panel.rs,database_status.rs,lib.rs,result_panel.rs}`.

1. Session: `set_auto_commit(&self, enabled: bool)` (default true) and `commit()` / `rollback()` on the user connection (serialized like other user operations; close an open cursor first). When auto-commit is off and no transaction is open, the next `execute_user` / `apply_changes` sends `BEGIN` first (apply_changes then uses its savepoint path). `in_transaction()` reflects it. Transaction-control statements typed by the user (COMMIT/ROLLBACK/BEGIN) keep working and keep the tracked state correct.
2. UI: per-connection toggle "Auto-commit" in the status bar item (and an action `ToggleAutoCommit`); when a transaction is open the status bar shows a clear marker ("● Transaction") with Commit and Rollback buttons and actions `CommitTransaction` / `RollbackTransaction` (no default keybindings; palette). Production connections default to manual? NO — default auto-commit everywhere; the user decides.
3. Guards: disconnecting, deleting, or closing the last editor bound to a connection with an open transaction asks Commit / Rollback / Cancel; app quit with any open transaction asks the same (use Zed's `on_app_quit` or workspace close hooks).
4. Integration tests: manual mode — two INSERTs then rollback → nothing persisted; then commit path persists; typed COMMIT ends it; apply_changes in manual mode uses a savepoint and leaves the transaction open. gpui tests for the guard decision (pure fn).

Commit: `feat: manual commit mode with transaction indicator and guards`.

---

### Task 2: Cell viewer

Files: new `crates/database_panel/src/cell_viewer.rs`, `data_grid.rs`, `result_panel.rs`, `table_data_editor.rs`, `lib.rs`.

1. Action `ViewCell` (Enter on a selected cell in the result grid; Shift+Enter or context menu in the data editor where Enter edits) opens a viewer (a modal or right-dock item; pick the simpler GPUI-native option) showing the FULL value (no 500-char truncation): Text as-is (monospace, wrapping toggle), Json pretty-printed (serde_json), Bytes as hex dump plus "as UTF-8 text" when valid, Array as one element per line, Null clearly marked.
2. Copy value button; in the data editor the viewer can edit the value (writes into PendingChanges via the same set_cell path as inline editing).
3. Large values: the grid keeps truncating display; the viewer reads the full CellValue from the grid rows (the decoder already returns full values).
4. Tests: pure formatting functions (pretty JSON, hex dump, array lines) + a gpui test that opening the viewer for a long text shows the full value.

Commit: `feat: view and edit full cell values in a cell viewer`.

---

### Task 3: Copy formats

Files: `data_grid.rs`, `result_panel.rs`, `table_data_editor.rs`, new `crates/database_panel/src/copy_formats.rs`.

1. Selection: the grid supports selecting a cell, a row, or a range of rows (shift-click); Cmd+C copies the selection as TSV with header; context menu "Copy as" → CSV, TSV, JSON (array of objects), Markdown table, SQL INSERT (with the result's source table when known, else `INSERT INTO "table_name"` placeholder clearly marked), SQL `IN (...)` list of the selected column's values.
2. All formats are pure functions over (columns, rows, selection) with tests for quoting/escaping (commas, quotes, newlines, pipes, NULL, json, bytea, unicode).
3. Replace the old export-to-clipboard buttons with these where they duplicate.

Commit: `feat: copy grid selections in common formats`.

---

### Task 4: Streaming export to file

Files: new `crates/database_panel/src/export.rs`, `result_panel.rs`, `connection_panel.rs` (navigator "Export data…"), `lib.rs`; session API only if needed.

1. "Export…" on a result tab (re-runs the tab's statement) and on a table in the navigator (`SELECT * FROM <qualified>`): pick format (CSV, TSV, JSON lines, JSON array, SQL INSERT, Markdown), then a save path via the save dialog.
2. Runs on the result's connection as a user operation: `execute_user` + repeated `fetch_more` in chunks of 5,000 with its own cursor token, writing each chunk to a buffered file writer on the background executor; progress (rows written) and Cancel in a status line/toast; on cancel or error the partial file is deleted and the error shown; on success "Exported N rows to <file>" with "Reveal".
3. Only Read statements can be exported (classifier); writes are refused.
4. Tests: format writers are pure (chunk-wise writing produces identical output to one-shot), integration test exporting `public.big_table` (200,000 rows) to a temp file and checking line count + first/last rows; cancel test deletes the file.

Commit: `feat: stream full query results and tables to files`.

---

### Task 5: Resizable columns

Files: `data_grid.rs` (+ tests).

1. Column widths are resizable by dragging header borders (use the upstream `ui` table/data-table resize support if available after the merge; otherwise implement minimal drag handles in the header); double-click a border auto-fits to the visible content (bounded).
2. Widths are kept per grid (per result tab / data editor tab) and reset on a new query with different columns.
3. Tests for the pure width logic (auto-fit measurement bounds, reset on column change).

Commit: `feat: resizable and auto-fit grid columns`.
