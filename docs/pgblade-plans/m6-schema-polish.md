# M6 — Schema & polish

Spec: `docs/pgblade-ide-spec.md` (binding, workflows 7, 10 and the global constraints). Branch `pgblade-ide`. Builds on M1–M5.

Outcome: an interactive explain plan with hot-spot hints, a structure view per table, no silent transaction loss on quit or after a crash in a user operation, files within the size limit, the parked review items closed, and user documentation.

Already done earlier (do not redo): keychain credentials (M2), upstream Zed merge (M1, 2026-11-08 — no second merge in this milestone), CSV import (M1), admin activity/locks queries (existing DBA actions).

## Global Constraints

- Same as M1–M5 (`CLAUDE.md` rules; no `unwrap`/`expect`/`let _ =` outside tests; fmt + clippy `--deny warnings` + tests with RED evidence; conventional commits, no `Co-Authored-By`, never push).
- Refactors move code without changing behaviour: every existing test stays green and unchanged except for `use` paths; no logic edits inside a move commit.
- Non-test code per file ≤ 800 lines after Task 4 (user rule); submodules as `foo/bar.rs` with `foo.rs` as the module root (no `mod.rs`).
- Catalog queries for the structure view run on the metadata connection.

---

### Task 1: Explain plan tree with hot-spot hints

Files: new `crates/database_panel/src/explain_plan.rs` (pure model + analysis), `result_panel.rs` (render), `lib.rs` (actions).

1. Pure model: parse `EXPLAIN (FORMAT JSON …)` output (serde_json) into `PlanNode { node_type, relation, alias, index, startup_cost, total_cost, plan_rows, actual_rows, actual_loops, actual_total_time, self_time, shared_hit_blocks, shared_read_blocks, sort_method, sort_space_type, rows_removed_by_filter, children }`; self time = total × loops − Σ children's total × loops (never negative). Works for EXPLAIN without ANALYZE (estimates only).
2. Hints (pure, each with a short reason): slowest node by self time (≥ 20% of the plan); row misestimate ≥ 10× either way (with loops); Seq Scan whose filter removed ≥ 90% of ≥ 10,000 rows ("consider an index on …"); sort or hash spilled to disk; nested loop with ≥ 1,000 inner loops; heavy disk reads (read ≫ hit).
3. Render: collapsible tree (expand/collapse per node, all expanded by default) with per-node columns: node, relation/index, actual time (self/total), rows (est → actual), loops, buffers; hint badges; header with planning/execution time; a "Raw JSON" toggle keeps the old text view.
4. Actions: existing ExplainAnalyze keeps its confirmation for writes; add `Explain` (no ANALYZE, never executes) on the editor's connection.
5. Tests: parse fixtures (simple, nested with loops, no-ANALYZE, parallel workers), self-time math, each hint fires/does not fire at the boundaries.

Commit: `feat: explain plan tree with hot-spot hints`.

---

### Task 2: Table structure view

Files: new `crates/database_panel/src/structure_view.rs`, `connection_panel.rs` (open hook), `lib.rs`; `pgblade-postgres` only if a new metadata query is needed.

1. A workspace item tab per (connection, table): sections Columns (name, type, nullable, default, identity/generated, comment), Constraints (PK, FK with referenced table and ON DELETE/UPDATE, unique, check, exclusion — `pg_get_constraintdef`), Indexes (`pg_get_indexdef`, unique/primary, valid, size), Triggers, Partitions (parent/children with bounds), plus a DDL section reusing the existing DDL generation.
2. Opened from the navigator (context menu "Structure", and the existing TableStructure action, which becomes this view) and from object search (M5) via secondary action. One tab per (connection, table); Refresh reloads.
3. Data comes from the schema tree where present, the rest from one metadata query batch (no N+1 per column).
4. Tests: pure section building from fixture rows; integration test for the new metadata query against the seeded database (FK, check, partitioned table, expression index).

Commit: `feat: table structure view`.

---

### Task 3: Transaction safety on quit and after crashes

Files: `crates/database_panel/src/{lib.rs,connection_panel.rs,database_status.rs}`, `crates/pgblade-postgres/src/session.rs`, `crates/pgblade-core/src/driver.rs`, integration tests.

1. App quit with any connection in an open user transaction asks Commit all / Rollback all / Cancel (use the workspace's quit/close hooks available after the merge — `cx.on_app_quit` cannot cancel; use `Workspace::prepare_to_close`-style hooks or an item `can_close`/save prompt mechanism); Cancel keeps the app running.
2. A runtime panic or JoinError inside a user operation (execute_user, apply_changes, commit/rollback) marks the user connection broken: the session drops it, clears in_transaction/aborted, reconnects on the next operation, and the UI shows "Connection was reset — the open transaction was rolled back". (M3 item 7 / audit invariant 3.)
3. Tests: pure guard decision for quit; integration test that a broken user connection reconnects and reports the reset; gpui test that the status bar shows the notice.

Commit: `fix: never lose an open transaction silently on quit or after a crash`.

---

### Task 4: Split oversized files (move-only)

Files: `crates/database_panel/src/{connection_panel.rs,lib.rs,result_panel.rs}`, `crates/pgblade-postgres/src/session.rs` → submodules.

1. Move cohesive blocks into submodules (e.g. `connection_panel/{navigator.rs,schema_rows.rs,actions.rs,form_flow.rs}`, `lib.rs` actions grouped by domain into `actions/{editor.rs,admin.rs,generators.rs,import_export.rs}`, `result_panel/{explain.rs,render.rs,…}`, `session/{user_connection.rs,cursor.rs}`), each ≤ 800 non-test lines.
2. One commit per file being split; each commit builds and passes all tests on its own.
3. No behaviour change; tests only adjust `use` paths.

Commits: `refactor: split <file> into submodules` (one per file).

---

### Task 5: Parked review items

Files: as listed per item (one commit per item; skip an item only with a ledger ruling).

1. Introspection: run the 9 schema queries inside one `REPEATABLE READ READ ONLY` transaction on the metadata connection (consistent snapshot); expression-only indexes shown with their expression.
2. Storage: undecodable legacy password rows logged once per row (not every launch); tests for `user_written_connection_ids`.
3. Editor binding: navigator-initiated connects guarded like editor ones; `pending_actions` cleared when a connection is removed; Untitled buffers re-keyed after save-as.
4. TLS tests: VerifyFull test asserts the hostname check; bad root-cert path in Prefer mode fails with a clear error.
5. Data editor: test for the uncertain-state prompt; busy check re-validated after the confirmation dialog.
6. Remove dead code (`fetch_triggers` if unused).

Commits: `fix: …` / `test: …` per item.

---

### Task 6: Documentation, release lint and handoff

Files: `PGBLADE.md`, `docs/DEVELOPMENT_LOG.md`.

1. `PGBLADE.md`: user guide — connections (SSL, SSH, environments, read-only), query console and shortcuts, results (paging, copy formats, export, cell viewer), data editor, transactions (manual mode, indicator), intelligence (completion, errors, object search, go to DDL), schema tools (structure, explain), admin, test database script; requirements (PostgreSQL 12+, macOS Metal toolchain for building).
2. `docs/DEVELOPMENT_LOG.md`: M4, M5, M6 entries.
3. `./script/clippy -p database_panel -p pgblade-core -p pgblade-postgres` (release) clean; full test run of the three crates with the test database.

Commit: `docs: PgBlade user guide and milestone log`.
