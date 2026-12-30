# PgBlade Development Log

## Project History

PgBlade started as a standalone Rust/GPUI application (pgblade-standalone), then pivoted to a Zed editor fork for access to Zed's mature editor, git, search, themes, and UI infrastructure.

### Phase 1: Standalone App (pgblade-standalone, archived)
- M1: GPUI window shell, 5-crate workspace, domain types
- M2: PostgreSQL engine (tokio-postgres, async driver, integration tests)
- M3: Query pad (TextInput, connection modal, result grid)
- M4: Workbench MVP (schema browser, saved connections, keychain, SQL classifier)
- M5: Public alpha polish (command palette, tabs, syntax highlighting)
- M6: Editor overhaul (ropey buffer, selection model, undo, mouse support)
- Decision: forked Zed instead of continuing standalone

### Phase 2: Zed Fork (current, 45 commits)

#### Foundation (commits 1-4)
- Forked zed-industries/zed
- Copied pgblade-core, pgblade-postgres, pgblade-security into Zed workspace
- Created database_panel crate with ConnectionPanel (left dock) and ResultPanel (bottom dock)
- Registered in Zed's main.rs init

#### Core Database IDE (commits 5-10)
- Connection form with Zed Editor inputs (host, port, db, user, password)
- Execute Query (Cmd+Enter) reading from active editor buffer
- Result grid with column headers, row numbers, timing
- DBeaver-style schema tree (Database > Schemas > Tables/Views/Functions/Sequences)
- Per-table sub-nodes: Columns, Constraints, Foreign Keys, Indexes, Triggers
- Table preview on double-click

#### Export & Analysis (commits 11-15)
- CSV, JSON, INSERT, UPDATE, DELETE export (clipboard + file)
- EXPLAIN ANALYZE with plan tree visualization
- View Sessions (pg_stat_activity), Kill Backend
- SQL formatting via sqlformat crate
- Generate SELECT/INSERT/UPDATE from schema tree

#### DBA Tooling (commits 16-25)
- 30+ system query actions: Database Info, Table Sizes, Index Usage, Unused/Missing/Duplicate Indexes
- Table Bloat, Vacuum Progress, Autovacuum Status, Maintenance Recommendations
- View Locks, Slow Queries, Active Queries, Cache Hit Ratio
- WAL Status, Replication, Tablespaces, Roles, Privileges, Settings
- Connection Stats, Connection Limits, pg_stat_statements, Table Access Stats
- Column Stats, View Dependencies, Partitions, Foreign Tables, Extensions

#### Editor Integration (commits 26-30)
- Inline SQL auto-completion via CompletionProvider trait (merges with LSP)
- Schema-aware completions: tables, columns, functions, keywords
- Execute selected text only (highlight + Cmd+Enter)
- Column sorting (click header), row selection + edit/delete generation
- Multiple result tabs with smart labels

#### UI Polish (commits 31-38)
- Zed native components: ListItem, Icon, Label, Button, IconButton throughout
- Schema tree with disclosure triangles and proper icons
- Quick action toolbar (Sessions, Locks, Sizes, Slow, Bloat)
- Load More pagination (500 rows, expandable)
- Column filtering (type to filter results)
- Right-click context menu on connections (Connect/Edit/Delete)
- Single-click expand, double-click preview
- Connection test button, uptime display

#### Features & Templates (commits 39-43)
- SSH tunnel support (system ssh binary, agent + key file auth)
- SSL mode selector (Disable/Prefer/Require)
- Query bookmarks (save/view from command palette)
- SQL snippets: CTE, Window Function, Upsert, Pivot, Recursive CTE, JSON, LATERAL JOIN
- CREATE FUNCTION/TRIGGER templates, ALTER TABLE templates, GRANT/REVOKE
- ER Diagram (Mermaid), Schema DDL Dump, CSV Import & Execute
- Database Health Check (11 metrics in one query)

#### Stabilization (commits 44-45)
- Audit: 13 panic fixes (unchecked indexing), 8 SQL injection hardenings
- Unicode-safe truncation, large cell value handling
- Clippy clean (zero warnings)
- Status bar connection indicator (database@host + uptime)
- PGBLADE.md documentation, icon suggestion

---

## Current Stats (as of commit 53)
- **53 commits** on the Zed fork
- **~15K lines** of database-specific code (measured, not estimated)
- **102 registered workspace actions**
- **4 crates**: database_panel (~10K), pgblade-core (~1.5K), pgblade-postgres (~500), pgblade-security (~70)
- **Zero clippy warnings**, all builds clean
- **8 schema tree admin nodes**, **10 table action buttons**, **8 toolbar buttons**
- **Status bar indicator** with environment color coding

---

## Phase 3: Smart Integrations (commits 47-49) -- COMPLETED
- [x] `.env` file integration — auto-detect DATABASE_URL from project .env files
- [x] Connection health ping — background SELECT 1 every 30s, auto-disconnect on failure
- [x] Query timeout configuration — SetTimeout action for statement_timeout
- [x] Schema change detection — auto-refresh tree after DDL, RefreshSchema action

## Phase 4: AI & Intelligence (commit 48) -- COMPLETED
- [x] SQL linting — 10 anti-patterns with severity levels (CRITICAL/HIGH/MEDIUM/LOW)
- [x] Query plan comparison — two queries separated by ---, side-by-side EXPLAIN
- [x] AI context builder — prepares query + schema for Zed's Claude assistant

## Phase 5: Unique Zed Features (commit 49) -- COMPLETED
- [x] SQL in any file — strips Python/JS/Rust/Go string delimiters on Cmd+Enter
- [x] Data masking — toggle masks password/token/email/phone columns at render time
- [x] Result set pinning — pinned tabs survive close and clear
- [x] Connection color indicator — red (production), yellow (staging), green (dev) in status bar
- [x] Migration file detection — scans 8 common directories
- [x] Migration template generation — timestamped UP/DOWN

## Phase 6: Server Administration (commits 50-53) -- COMPLETED
- [x] User/Role management — Create/Alter Role, Memberships, Permissions, Transfer Ownership
- [x] Database management — Create Database/Schema, Object Ownership
- [x] Security — RLS templates, View Policies, Security Audit
- [x] Backup — Generate pg_dump commands (connection-aware)
- [x] Monitoring — Connection Age, Checkpoint Stats, IO Stats, Database Activity
- [x] pg_hba.conf viewer, Config File Locations
- [x] Replication — Publications, Subscriptions, Event Triggers
- [x] Admin nodes in schema tree (8 clickable nodes)
- [x] Expanded toolbar (8 icon buttons in 2 rows)
- [x] Code generation — CRUD, Index Patterns, Connection Strings, Partition Templates
- [x] Performance analysis — 3-iteration query benchmark
- [x] Data profiling — schema-aware null/distinct analysis

## Phase 7: Stabilization (commits 44-45) -- COMPLETED
- [x] 13 panic fixes (unchecked array indexing)
- [x] 8 SQL injection points hardened with escape helpers
- [x] Unicode-safe tab label truncation
- [x] Large cell value truncation (500 chars)
- [x] Clippy clean (zero warnings)
- [x] Status bar connection indicator with environment color
- [x] Comprehensive documentation (PGBLADE.md)

## Remaining Ideas (not started)
- [ ] Multiple simultaneous connections (switch between dev/staging/prod)
- [ ] Query result diffing (same query on two connections)
- [ ] Git-aware schema tracking (show tables changed in current git diff)
- [ ] Slow query alerts (background monitor with notification)
- [ ] Saved query folders (organize bookmarks by project)
- [ ] Graphical query plan visualization (boxes + arrows, not text)
- [ ] Column resizing in result grid (drag column borders)
- [ ] PgBlade as a Zed extension (instead of fork, long-term)

## Phase 8: PgBlade IDE — M1 Core execution (2026-11-09) -- COMPLETED
Spec: `docs/pgblade-ide-spec.md`, plan: `docs/pgblade-plans/m1-core-execution.md`. Branch `pgblade-ide`.
- [x] Upstream Zed merged (d2a4fb6ded, 2026-11-08; Rust 1.98.1); panel activation priorities made unique
- [x] Seeded local test database (`script/pgblade-test-db`): schemas, enums, jsonb, arrays, partitions, 200k-row table, `$$` functions, read-only role, second database
- [x] Correct values: numeric (exact), date/time/timestamp(tz)/interval, inet/cidr/macaddr, enums, arrays, ranges, "char", reg*, xid, pg_lsn, bit — never NULL for non-NULL values
- [x] Statement splitter (strings, E-strings, dollar quotes, nested comments, BEGIN ATOMIC, CREATE RULE parentheses)
- [x] Cmd+Enter runs the statement at the cursor or the selection; Ctrl+Cmd+Enter runs the script; SQL files are never rewritten; code files need a selection
- [x] Separate metadata and user connections; server-side cursor paging (Load more / Load all up to 1M rows); writes and DDL report rows affected; no injected LIMIT
- [x] Explicit transaction tracking; stacked statements rejected; cancellation-safe user operations; Cancel button + CancelQuery action
- [x] Output tab for scripts; stop at first error; per-statement timings
- [x] Confirmation before: production writes, UPDATE/DELETE without WHERE, TRUNCATE, EXPLAIN ANALYZE of writes, multi-statement SQL from code files, CSV import, table actions
- [x] Fast grid: Arc-backed rows, index-based typed sort/filter
- [x] Generated SQL: identifiers always quoted, literals safe under any `standard_conforming_strings`, no untrusted text in comments; exact-match WHERE (json text, bytea)
- [x] Health check via ping with timeouts; admin/catalog queries on the metadata connection with schema filters
- [x] CSV import: RFC 4180 parser, one atomic multi-row INSERT

## Phase 9: PgBlade IDE — M2 Connections (2026-11-09) -- COMPLETED
Plan: `docs/pgblade-plans/m2-connections.md`.
- [x] Connections built from a typed `tokio_postgres::Config` (passwords with `'`/`\` work); `application_name = PgBlade`, 10 s connect timeout
- [x] Real TLS (native-tls): Disable / Prefer / Require / Verify CA / Verify Full; supplied root certificate is pinned; verify-ca without a root certificate fails closed; TLS test container (`script/pgblade-test-db start-ssl`)
- [x] Passwords in the OS keychain (Zed credentials provider); base64 SQLite passwords migrated and cleared; `pgblade-security` removed
- [x] Several simultaneous connections, each with its own session, SSH tunnel (started off the UI thread, reaped without blocking), schema tree and health check
- [x] Navigator with all saved connections (unreadable rows shown and deletable), selection only from the header row, schema loaded with 9 bulk catalog queries (temp schemas hidden, matview columns, grouped triggers, PG18 NOT NULL)
- [x] Editors bound to connections (persisted per file, canonical paths, re-keyed on save-as); status bar picker; every editor action and confirmation uses the editor's connection; queued actions run against their resolved connection
- [x] Connection form: name, read-only, all SSL modes + root cert, URL paste (strict, password never echoed), validation, duplicate/edit/delete with confirmation; `.env` detection only pre-fills the form
- [x] Other databases on the same server as temporary derived connections (never persisted, inherit environment and credentials)
- [x] Robust storage loading: row-by-row, unreadable rows isolated, fail-closed SSH config, unknown environment → production

## Phase 10: PgBlade IDE — M3 Data editor (2026-11-09) -- COMPLETED
Plan: `docs/pgblade-plans/m3-data-editor.md`.
- [x] Pure edit model (`pgblade-core::data_edit`): pending updates/inserts/deletes with stable row ids, primary-key-keyed UPDATE/DELETE, catalog type names validated, hostile identifiers and values escaped
- [x] `apply_changes` on the user connection: one transaction (or a savepoint inside the user's transaction), every UPDATE/DELETE must hit exactly one row, rollback on any error or mismatch, cancellation-safe
- [x] Shared data grid extracted from the result panel (per-cell overrides for highlighting)
- [x] Table data editor tab (double-click / "Open data" / "Edit data" on a result): server-side WHERE and ORDER BY, cursor paging, one tab per connection and table, cursor closed with the tab
- [x] Inline editing, Set NULL / DEFAULT / empty string, add and delete rows, revert cell/selection/all, highlighted pending changes with a counter, SQL preview, save through the production confirmation
- [x] Tables without a primary key open read-only; generated and `GENERATED ALWAYS` identity columns are not editable
- [x] Unchanged cells are never written; edits stay on their rows across reloads; uncertain save outcomes block further saves until discarded
- [x] PostgreSQL 12 or newer required (refused at connect time with a clear error)

## Phase 11: PgBlade IDE — M4 Transactions & results (2026-11-09) -- COMPLETED
Plan: `docs/pgblade-plans/m4-transactions-results.md`.
- [x] Manual commit mode per connection (auto-commit stays the default): status bar toggle, "● Transaction" indicator with Commit / Rollback, actions `ToggleAutoCommit`, `CommitTransaction`, `RollbackTransaction`; disconnect, delete and closing the last bound editor ask Commit / Rollback / Cancel
- [x] Accurate transaction state: typed BEGIN/COMMIT/ROLLBACK, savepoints, `AND [NO] CHAIN`, commits the server turned into rollbacks ("nothing was committed"), failed chained commits, aborted transactions, non-transactional statements (VACUUM, CREATE INDEX CONCURRENTLY, REINDEX CONCURRENTLY …) in manual mode
- [x] Cell viewer (Enter in results, Shift+Enter in the data editor): full values, exact JSON pretty-printing (no number or key-order changes), hex dump with UTF-8 view, arrays one per line, NULL marked; edit + Apply / Set NULL / Set empty in the data editor; read-only for views, keyless tables, generated and identity columns
- [x] Cell and row-range selection (shift-click), Cmd+C, "Copy as" CSV (RFC 4180) / TSV / JSON (exact numbers, unique keys for joined columns) / Markdown / SQL INSERT / SQL IN list
- [x] Streaming export of results and tables to files (CSV, TSV, JSON lines, JSON array, SQL INSERT, Markdown): 5,000-row chunks from a server-side cursor, progress and Cancel, partial files deleted, existing files untouched when the query fails, reads only
- [x] Resizable columns: drag header borders (up to 2,000 px), double-click to fit the visible rows, auto-fit on load (masked columns fit to the mask), widths kept across paging, sort, filter and same-column re-runs
- [x] Safety: `SELECT … INTO` and row-locking reads (`FOR UPDATE` / `FOR SHARE`) are treated as writes
- [x] Navigator row actions always run on the connection of the clicked object

## Phase 12: PgBlade IDE — M5 Intelligence (2026-11-09) -- COMPLETED
Plan: `docs/pgblade-plans/m5-intelligence.md`.
- [x] Context-aware completion engine (`pgblade-core::completion`): relations after FROM/JOIN/UPDATE/INTO and comma joins, columns after `alias.` (aliases defined later in the statement too), schema members after `schema.`, CTEs, functions, keywords; nothing inside strings, `$$` bodies, quoted identifiers or comments; names quoted only when needed (incl. PostgreSQL's reserved and function-like words); bounded to the current statement
- [x] Completion in SQL editors uses the schema of the file's own bound connection, read live on every keystroke; language-server completions still merged for other files
- [x] Server errors highlighted at the reported position (cursor and EXPLAIN wrappers accounted for), cleared on the next edit or run; "Go to error" in the result panel
- [x] Search Database Objects (Cmd+Alt+Shift+O): fuzzy search over tables, views, materialized views, functions (with argument lists) and sequences of all connected connections; open data, source or DDL on the object's connection, or reveal it in the navigator
- [x] Go to Database Object: DDL/source of the object under the cursor (aliases, schema-qualified and quoted names, columns → their table); CTEs and unknown names explained instead of guessed
- [x] Editor commands run on the focused SQL editor's connection; navigator and panel commands on the navigator's; reruns after connecting a saved binding target the editor that started them
- [x] Function source and navigator DDL always use the clicked object's connection and exact function overload
- [x] Format SQL formats the selection or current statement only and refuses when it would change a literal, body, quoted identifier, comment or the statement count

## Phase 13: PgBlade IDE — M6 Schema & polish (2026-11-10) -- COMPLETED
Plan: `docs/pgblade-plans/m6-schema-polish.md`.
- [x] Interactive EXPLAIN plan tree (collapsible nodes, self/total time, estimated vs actual rows, loops, buffers) with hot-spot hints (slowest node, misestimates, filtering seq scans, disk spills, heavy nested loops, disk reads); time attribution verified against real CTE / InitPlan / SubPlan / parallel plans; estimate-only `Explain` action that never runs the statement
- [x] Table structure view per table: columns (identity/generated, comments), constraints incl. FK actions, indexes (definition, validity, size), triggers, partitions, DDL; from the navigator ("Structure") and the TableStructure action
- [x] Quit asks Commit all / Rollback all / Cancel when any connection has an open transaction
- [x] A lost or crashed user connection is closed at once (the server rolls back), reported as "Connection was reset", and reconnects on the next statement; failed rollbacks reset too; Cancel is checked against the running statement immediately before the signal is sent (the PostgreSQL protocol leaves a small race) and uses TLS when the connection does
- [x] Schema tree loads from one consistent read-only snapshot, with a bounded retry when concurrent DDL drops an object mid-load; expression indexes and INCLUDE columns shown correctly
- [x] Statements PostgreSQL refuses inside a transaction (DISCARD ALL, COMMIT/ROLLBACK PREPARED, subscriptions, ALTER SYSTEM, CLUSTER …) run outside the implicit transaction in manual mode
- [x] Security: SSH settings can't inject ssh options; new connections default to TLS (Prefer) with a warning for unencrypted remote hosts; Prefer with a root certificate verifies the chain; legacy passwords always erased, kept out of debug output, and old copies scrubbed from the SQLite file
- [x] Robustness: one completion wrapper per editor (language servers no longer cross-wired), status item never reads editors during an update and redraws only on change, file system work off the UI thread, exports replace files atomically (the old Save CSV/JSON buttons are gone)
- [x] Linux and Windows keymaps for the PgBlade actions
- [x] Oversized files split (move-only): no file in the PgBlade crates exceeds 800 non-test lines
- [x] User guide rewritten (`PGBLADE.md`); release `./script/clippy` clean; 907 tests passing

## Phase 14: Upstream Zed merge (2026-11-16) -- COMPLETED
- [x] Merged upstream Zed main (430a781076, 114 commits since d2a4fb6ded); Rust toolchain unchanged (1.98.1)
- [x] Only conflict was `Cargo.lock`: took upstream's and let cargo add the PgBlade dependencies (same versions as before)
- [x] Upstream added a test-only `Editor::completion_provider()`; ours is now compiled only outside test builds so the two never collide, and upstream's file stays untouched
- [x] 907 tests passing, release `./script/clippy` clean, app starts cleanly
- Known upstream log noise: starting Zed with a folder path logs "RefCell already borrowed … handling resize/move" once (new session-restore code, upstream #65463); the app keeps running

## Phase 15: Backup and handover (2026-12-30) -- COMPLETED
- [x] `pgblade-ide` and `development` pushed to `github.com/LucaGerlich/zed`
- [x] Decision ledgers of M1–M6 copied from the git-ignored `.superpowers/` folder to `docs/pgblade-plans/ledgers/`
- [x] Handoff extended with the setup on a new machine, the upstream merge steps and the open next step
