# M3 — Data editor

Spec: `docs/pgblade-ide-spec.md` (binding, workflow 4). Branch `pgblade-ide`. Builds on M1 (cursor paging, safety confirmation, literal/identifier helpers) and M2 (multiple connections, editor/connection resolution).

Outcome: open any table as a tab, filter and order it server-side, page through it, edit cells inline, add and delete rows, see pending changes highlighted, preview the generated SQL, and save everything in one transaction keyed by primary key — or revert.

## Global Constraints

- Same as M1/M2 (`CLAUDE.md` rules, no `unwrap`/`expect`/`let _ =` in non-test code, metadata vs user connection, fmt + clippy `--deny warnings` + tests, conventional commits, no `Co-Authored-By`, never push).
- Editing requires a primary key. Tables/views without one open read-only with a banner "No primary key — read-only". (No ctid or all-column matching.)
- Every generated statement quotes identifiers with the shared identifier helpers and literals with the shared complete-literal helper; user-entered cell text is sent as `<literal>::<column type>` (server-side parsing of the type's text input), NULL as `NULL`.
- Save runs all statements in ONE transaction on the table's connection (user connection), checks each UPDATE/DELETE affected exactly 1 row, and rolls back on any error or mismatch, keeping pending changes. If the user already has an explicit transaction open, use a savepoint instead of BEGIN/COMMIT.
- Save goes through the existing confirmation rules (production writes prompt; the statements are listed).
- The server-side WHERE/ORDER BY inputs are user SQL fragments: wrap as `WHERE (<filter>)` / `ORDER BY <order>`; the whole SELECT goes through `execute_user`, which rejects multi-statement input.

---

### Task 1: Edit model and SQL generation (pure)

Files: new `crates/pgblade-core/src/data_edit.rs` (+ `lib.rs` registration).

1. Types: `TableRef { schema, name }`, `EditableColumn { name, type_name, nullable, has_default }`, `RowKey(Vec<CellValue>)` (PK values in PK column order), `CellEdit { Value(String) /* text input */, Null, Default }`, `PendingChanges { updates: Vec<(RowKey, Vec<(column_name, CellEdit)>)>, inserts: Vec<Vec<(column_name, CellEdit)>>, deletes: Vec<RowKey> }` with methods to set/clear an edit, add/remove an insert row, mark/unmark a delete (a deleted row's updates are dropped; editing an inserted row edits the insert), `is_empty`, `change_count`.
2. `generate_statements(table, columns, primary_key: &[String], changes) -> Result<Vec<PlannedStatement>, DataEditError>` where `PlannedStatement { sql: String, expected_rows: Option<u64> }` (Some(1) for UPDATE/DELETE, None for INSERT). Order: deletes, updates, inserts. UPDATE `SET "c" = '<text>'::<type>` / `NULL` / `DEFAULT`; WHERE on PK columns using the ORIGINAL key values (literal of the CellValue, with `::<type>` cast; NULL PK values are an error). INSERT lists only columns with an edit (all-default insert → `INSERT INTO t DEFAULT VALUES`). Errors: no primary key; unknown column; empty changes.
3. Type names come from the catalog (`format_type` output, e.g. `numeric(12,2)`, `text[]`, `sales.order_status`) and are inserted as-is after validating them against `^[A-Za-z0-9_ ."\[\](),]+$` (reject anything else with an error) — they are catalog output, but never trust strings that reach SQL unchecked.
4. Unit tests: composite PK; NULL/DEFAULT edits; json/array/enum/date text; hostile column/table names (`we"ird`), hostile values (`'`, `\`, `*/`, newline); a row both updated and deleted → only DELETE; insert then edit → single INSERT; no-PK error; NULL PK value error; type-name validation rejects `text; DROP`.

Commit: `feat: add table data edit model and SQL generation`.

---

### Task 2: Transactional apply on the session

Files: `crates/pgblade-core/src/driver.rs`, `crates/pgblade-postgres/src/session.rs`, `crates/pgblade-postgres/tests/integration.rs`.

1. `DatabaseSession::apply_changes(&self, statements: Vec<PlannedStatement>) -> Result<Vec<u64>, ApplyError>` on the USER connection (same serialization/cancellation-safety as `execute_user`; closes any open cursor first). `ApplyError { statement_index, statement, kind: Query(QueryError) | RowCountMismatch { expected, actual } }`.
2. If no explicit user transaction: `BEGIN` … each statement via the extended protocol … `COMMIT`; on error/mismatch `ROLLBACK`. If the user is inside a transaction: `SAVEPOINT pgblade_apply` … `RELEASE SAVEPOINT pgblade_apply`; on failure `ROLLBACK TO SAVEPOINT pgblade_apply` then `RELEASE` (the user's transaction stays usable). Transaction-state tracking stays correct in both paths.
3. Integration tests on a scratch table with a composite PK: update+insert+delete committed; UPDATE matching 0 rows → RowCountMismatch, nothing applied; failing INSERT (constraint violation) in the middle → nothing applied; inside a user BEGIN → savepoint path, user transaction still open and usable, ROLLBACK by the user undoes the applied changes; cancel during apply → nothing applied.

Commit: `feat: apply data edits atomically with row-count checks`.

---

### Task 3: Shared grid component

Files: `crates/database_panel/src/result_panel.rs`, new `crates/database_panel/src/data_grid.rs`.

Extract the result grid's rendering and its pure state (Arc-backed rows, columns, visible-row index cache, typed sort, filter, cell display/color, masking) into `data_grid.rs` as a reusable view model + render function, so both the result panel and the data editor use it. Behaviour of the result panel must not change: all existing result panel tests stay green, add none-to-few new tests for the extracted API. Keep the grid able to take per-cell overrides (display text + style) for later pending-change highlighting.

Commit: `refactor: extract the result grid into a reusable component`.

---

### Task 4: Table data editor tab (read path)

Files: new `crates/database_panel/src/table_data_editor.rs`, `crates/database_panel/src/{lib.rs,connection_panel.rs}`.

1. A workspace `Item` (center pane tab) `TableDataEditor` titled `schema.table — <connection name>` with a toolbar: WHERE input, ORDER BY input, Apply, Refresh, row count + "more available", Load more, and (disabled until Task 5) Add row / Delete / Save / Revert / Preview SQL.
2. Opened from the navigator (double-click a table/view/matview, and a context-menu "Open data") and from a result tab whose `source_table` is set ("Edit data"). One tab per (connection, table): reopening focuses the existing tab.
3. Loads via the table's connection with `execute_user("SELECT * FROM <qualified> [WHERE (<filter>)] [ORDER BY <order>]", 500)` + `fetch_more` for Load more; filter/order changes re-run; errors shown inline in the tab. Column metadata (types, nullability, defaults, PK) from that connection's schema tree; no PK (or a view) → read-only banner.
4. Closing the tab or the connection closes its cursor (no orphaned cursor; reuse the result panel's ownership rules or call `close_cursor`).
5. gpui tests with a fake session: open → rows shown; filter re-runs with the wrapped WHERE; reopening focuses the same tab; no-PK table read-only.

Commit: `feat: open tables in a data editor tab with server-side filter, order and paging`.

---

### Task 5: Inline editing, pending changes, save

Files: `crates/database_panel/src/table_data_editor.rs`, `data_grid.rs` (overrides only), `lib.rs` (actions/keybindings if any).

1. Double-click or Enter on a cell opens an inline single-line editor prefilled with the display text; Enter commits into `PendingChanges`, Escape cancels; context menu / shortcut: Set NULL, Set DEFAULT (insert rows), Revert cell. Multi-line/large values: show a message pointing to the cell viewer (M4) and allow editing the full text in a multi-line editor popover.
2. Add row (appends an insert row at the bottom, all columns DEFAULT), Delete selected rows (marks), Revert all, Revert selected.
3. Highlighting via grid overrides: edited cells, inserted rows, deleted rows (strikethrough), plus a "N pending changes" counter; closing the tab with pending changes asks Save / Discard / Cancel.
4. Preview SQL: shows the generated statements (Task 1) in a read-only editor/tab.
5. Save: `generate_statements` → `run_with_confirmation` (environment of the table's connection; statements listed) → `apply_changes` (Task 2) → on success clear pending changes and refresh the current page; on `ApplyError` keep changes, highlight the failing row, show the statement and error (row-count mismatch → "Row was changed or deleted by someone else — refresh and retry").
6. gpui tests with the fake session: edit + save sends the expected statements; mismatch keeps changes; revert clears; delete+save; production connection triggers confirmation.

Commits: `feat: edit table data inline with pending changes`, `feat: save table edits in one transaction with preview`.
