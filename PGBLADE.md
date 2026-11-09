# PgBlade User Guide

PgBlade is a PostgreSQL IDE built into a fork of [Zed](https://zed.dev), on the `pgblade-ide` branch. You connect to one or more PostgreSQL servers, write SQL in the editor, browse and edit data, and inspect or administer the server without leaving the editor.

Status: connections, query execution, the data editor, transactions, results and editor intelligence are implemented. Schema and polish work (M6) is in progress. This guide describes what the branch does today.

## Requirements

- **macOS.** The bundled keymap and build instructions target macOS.
- **Rust toolchain 1.98.1**, as pinned in `rust-toolchain.toml`. rustup selects it automatically.
- **Metal Toolchain.** If the build fails with `xcrun: error: unable to find utility "metal"`, run `xcodebuild -downloadComponent MetalToolchain`. If that fails, run `xcodebuild -runFirstLaunch` and try again. See `docs/src/development/macos.md`.
- **PostgreSQL 12 or newer** on every server you connect to. Older servers are refused at connect time with a clear error.
- **`ssh` on the PATH** if you use SSH tunnels.
- **Docker** only for the local test database (see [Test database](#test-database)).

## Build and run

```sh
cargo run              # debug build of the app
cargo run --release    # optimized build
./script/clippy        # lint the workspace (use this instead of cargo clippy)
```

## Opening the database panel

- **Ctrl+Shift+D** toggles the database panel. It holds the connection navigator and the connection list.
- **Cmd+Alt+Shift+O** opens Search Database Objects across all connected databases.
- The **status bar** shows the connection bound to the focused SQL editor. Click it to switch the binding. It also shows the manual-commit toggle and the transaction indicator.

## Connections

### Creating and editing

Create, edit, duplicate, test and delete connections from the navigator's context menu or the connection form. The form covers:

- name, host, port, database, user and password
- SSL mode and root certificate
- SSH tunnel settings
- environment (Local, Development, Staging, Production)
- read-only default

Deleting a connection asks for confirmation. Pasting a PostgreSQL URL into the form pre-fills it strictly and never echoes the password. A `DATABASE_URL` found in a project `.env` file only pre-fills the form. Nothing connects until you press Test or Save.

### SSL modes

| Mode | Behaviour |
|------|-----------|
| Disable | No TLS. New connections default to Prefer; the form warns when Disable is chosen for a host other than this machine. |
| Prefer | Uses TLS if the server offers it. The certificate is not verified, unless you supply a root certificate. With a root certificate the chain is verified. |
| Require | Requires TLS. The chain is verified only when a root certificate is set. |
| Verify CA | Requires TLS and verifies the chain against the root certificate, which is mandatory. The host name is not checked. |
| Verify Full | Requires TLS and verifies the chain and the host name, against the system roots or the supplied root certificate. |

A root certificate path that cannot be read fails the connection in every TLS mode. It is never silently ignored.

### SSH tunnels

The tunnel runs the system `ssh` with a local port forward, so `~/.ssh/config` applies. Authentication uses the SSH agent (default) or a private key file you point to. Tunnels start off the UI thread.

### Environments, read-only and production

- The environment drives the colour in the status bar and navigator (Production red, Staging yellow) and the `PROD` / `STG` labels.
- **Production** connections ask for confirmation before writes. See [Safety model](#safety-model).
- Unknown environment values load as Production.
- **Read-only** connections open every session with `READ ONLY` set on the server, for the metadata connection and the user connection alike. Writes are refused by PostgreSQL itself.

### Passwords

Passwords are stored in the operating-system keychain through Zed's credentials provider. They are not written to PgBlade's SQLite database. Passwords saved by older builds are migrated into the keychain and removed from the database.

### Several connections at once

Each connection has its own user session and its own metadata session, schema tree and SSH tunnel, if configured. A health check pings each connection every 30 seconds with a 10-second timeout. When a connection is lost, the navigator shows "Connection lost" and disconnects it. Click the saved connection to reconnect.

If the user connection drops, PgBlade resets it. An open transaction is rolled back and the message reads "Connection was reset — the open transaction was rolled back". The next statement reconnects automatically.

### Binding editors to connections

Each SQL editor is bound to one connection. The binding is saved per file. Use the status bar picker to change it. Every editor action, such as run, explain, format, and confirmation, uses the editor's connection. Queued actions run against the connection they resolved to when they were started.

### Other databases on the same server

From the navigator you can open another database on the same server. PgBlade creates a temporary derived connection for it. Derived connections are never saved, inherit the server's environment and credentials, and open read-only by default.

### Quitting with open transactions

If manual-commit transactions are open when you quit, PgBlade lists the connections and offers **Commit all**, **Rollback all** or **Cancel**. If a transaction has failed, it can only be rolled back, so **Commit all** is not offered.

## Query console

Open a `.sql` file, or a scratch buffer, and bind it to a connection.

### Running statements

| Action | Behaviour |
|--------|-----------|
| Run statement (Cmd+Enter) | Runs the statement under the cursor. If text is selected, runs the selection. |
| Run script (Ctrl+Cmd+Enter) | Runs every statement in order and stops at the first error. The Output tab shows each statement's result and timing. |
| Cancel | Cancel button in the results panel. The `CancelQuery` action has no default key. |

The statement splitter understands string literals, E-strings, dollar-quoted bodies, nested comments, `BEGIN ATOMIC` and `CREATE RULE` parentheses.

SQL files are executed exactly as written and never rewritten. Code files, such as Python or Rust with embedded SQL, need a selection before they run. Their triple-quoted strings, template literals and raw strings are unwrapped for you. A multi-statement batch from a code file always asks for confirmation.

PgBlade never adds a `LIMIT` to your SQL.

### Manual commit mode and transactions

Auto-commit is the default. Toggle **Manual commit** from the status bar, or use the `ToggleAutoCommit` action. In manual mode:

- A **● Transaction** indicator appears while a transaction is open, with **Commit** and **Rollback** buttons (`CommitTransaction`, `RollbackTransaction`).
- Savepoints and `COMMIT AND [NO] CHAIN` are tracked.
- A statement that fails puts the transaction in a failed state. Following statements are rejected until you roll back.
- A `COMMIT` on a failed transaction ends it as a rollback. PgBlade reports "The transaction had failed and was rolled back — nothing was committed".
- Statements that cannot run inside a transaction, such as `VACUUM` and `CREATE INDEX CONCURRENTLY`, are recognised in manual mode.

### Errors

Server errors are highlighted at the position the server reports. The highlight clears on the next edit or run. The results panel offers **Go to error** and **Copy Error**.

### Completion

Completion appears while you type in SQL editors. **Ctrl+Space** (`SqlComplete`) opens it on demand. It is context-aware:

- relations after `FROM`, `JOIN`, `UPDATE`, `INTO` and in comma joins
- columns after `alias.`, including aliases defined later in the statement
- schema members after `schema.`
- CTEs, functions and keywords

Nothing is suggested inside strings, comments, quoted identifiers or `$$` bodies. Names are quoted only when needed. The schema comes from the editor's own connection and is read live.

### Formatting

**Format SQL** (`FormatSql`, no default key) formats the selection, or the current statement if nothing is selected. It refuses when formatting would change a literal, a `$$` body, a quoted identifier, a comment, or the number of statements. Statements with `$$` bodies are always refused.

### Explain

- **Cmd+Alt+X** (`ExplainAnalyze`) runs `EXPLAIN (ANALYZE, COSTS, BUFFERS, FORMAT JSON)`. It executes the statement, so writes are confirmed first.
- **Explain** (`Explain`, no default key) runs an estimate-only `EXPLAIN (COSTS, VERBOSE, FORMAT JSON)` and does not execute the statement.

Both show the plan as an interactive tree. Hint badges mark the slowest node, row-estimate misses, filters that remove many rows, spills to disk, nested-loop inner sides and disk reads. Switch to a text view or copy the plan.

## Results

- **Typed values.** Numerics are exact. Timestamps, intervals, network types, enums, arrays, ranges, JSON and bytea render with their PostgreSQL types. NULL is shown distinctly from the empty string.
- **Paging.** Results come from a server-side cursor. The first 500 rows load immediately. **Load 500 more** fetches the next page, and **Load All** drains the cursor up to 1,000,000 rows.
- **Sort and filter.** Click a column header to sort. Type in the filter box to filter rows across all loaded values. Escape clears the filter.
- **Selection and copy.** Click a cell, or shift-click to select a range. **Cmd+C** copies the selection as TSV, or a single cell's value. **Copy as** offers CSV, TSV, JSON, Markdown, SQL INSERT and SQL IN list. It copies the selected rows, or every visible row if nothing is selected.
- **Cell viewer.** **Enter** opens the full value. JSON is pretty-printed exactly, without changing numbers or key order. Binary values show a hex dump with a UTF-8 view. Arrays appear one element per line.
- **Export to file.** The full export offers CSV, TSV, JSON lines, JSON array, SQL INSERT and Markdown. It streams from a server-side cursor in 5,000-row chunks, with progress and Cancel. A cancelled or failed export deletes its partial file and leaves existing files untouched. Only read statements can be exported. The default folder is the project root, or your home directory if no project is open. A **Reveal** button shows the file afterwards.
- **Generated statements.** **UPD** and **DEL** copy UPDATE or DELETE statements for the visible rows to the clipboard.
- **Columns.** Drag header borders to resize (up to 2,000 px). Double-click a border to fit the visible rows. Widths are kept across paging, sorting, filtering and re-runs of the same column.
- **Data masking.** A toggle hides values in sensitive columns (names containing `password`, `token`, `secret`, `api_key` and similar) and partially masks personal-data columns (`email`, `phone`, `address`, `dob` and similar). Masking is for display only. It does not change query results or exports.
- **Tabs.** Pin a result tab to keep it through close and clear. **Refresh** re-runs the query.

## Data editor

Open a table's data with a double-click in the navigator, the **Open data** action, or **Edit data** on a result.

- Each connection and table gets one tab. Filtering (WHERE) and sorting (ORDER BY) run on the server. Rows load by cursor.
- Edit cells inline. Set NULL, set DEFAULT, or set an empty string. Add and delete rows.
- **Revert** discards the change for a cell, the selection or all pending changes.
- Pending changes are highlighted, with a counter. **SQL preview** shows the exact statements.
- **Save** applies all changes in one transaction. Updates and deletes are keyed by primary key. Each must match exactly one row, or the whole save rolls back. In manual-commit mode the save runs inside your open transaction, using a savepoint. Saving to a production connection asks for confirmation.
- Unchanged cells are never written. Edits stay on their rows when the data reloads.
- If a save's outcome is uncertain, for example after a connection loss, further saves are blocked until you discard the pending changes.

Read-only cases:

- Tables without a primary key open read-only.
- Views and materialized views open read-only.
- Generated columns and `GENERATED ALWAYS` identity columns cannot be edited.

Press **Shift+Enter** on a cell to open the cell viewer for editing. See [Results](#results) for the viewer's behaviour.

## Intelligence

- **Completion.** See [Completion](#completion).
- **Search Database Objects** (Cmd+Alt+Shift+O). A fuzzy search over tables, views, materialized views, functions (with argument lists) and sequences, across all connected connections. From a match, open the object's data, source or DDL on its own connection, or reveal it in the navigator.
- **Go to Database Object** (`GoToDatabaseObject`, no default key). Shows the DDL or source of the object under the cursor. It resolves aliases, schema-qualified and quoted names, and columns (to their table). CTE names and unknown names are explained rather than guessed.

## Schema tools

### Navigator

The navigator shows every saved connection and, under each connected one, its databases, schemas and objects: tables, views, materialized views, functions and sequences. Expanding a table shows its columns (with primary-key and nullable markers), constraints, foreign keys, indexes and triggers. The schema loads from one consistent snapshot. The metadata connection runs at `REPEATABLE READ` and `READ ONLY`, so the tree never mixes states from different moments.

Right-click a table for its context menu, which includes **Structure** (the structure view). Table rows also have a **DDL** button. The `TableStructure` action opens the structure view from the command palette. `RefreshSchema` reloads a connection's tree. The tree refreshes automatically after DDL statements (`CREATE`, `ALTER`, `DROP`).

### Action groups

Every action lives in the command palette, and the groups below are a map, not an exhaustive list:

- **Server administration:** sessions (`ViewSessions`, `KillBackend`), locks, database activity, settings, HBA rules, configuration files, replication and WAL status, connection limits, connection age, checkpoint and IO stats, vacuum progress, autovacuum status.
- **Performance:** `pg_stat_statements` (`StatStatements`), table access stats, active and slow queries, cache hit ratio, index usage, unused, missing and duplicate indexes, table bloat, maintenance recommendations, `AnalyzePerformance` (a three-run benchmark), `HealthCheck`.
- **Roles and security:** create and alter roles, role memberships and permissions, ownership transfer, privileges, row-level security policies and the RLS template, a security audit, grant templates.
- **Schema and DDL:** schema dump (`DumpSchema`), ER diagram, schema comparison, view definitions and dependencies, comments, extensions, tablespaces, partitions, event triggers, publications and subscriptions, foreign tables, column statistics, sequence values, object ownership.
- **Generators and snippets:** CRUD, ALTER TABLE, index patterns, migrations, data profile, connection strings in several languages, `pg_dump` commands, SQL snippets (CTE, window function, upsert, pivot, recursive CTE, JSON query, lateral join, joins from foreign keys, group summary).
- **Import:** CSV from the clipboard (`ImportCsv`), and CSV import that also runs the inserts (`ImportCsvExecute`).
- **Bookmarks and history:** save a selection as a bookmark, view bookmarks and query history.
- **Session settings:** `SetTimeout` sets the statement timeout for the session.

## Safety model

Every statement is classified before it runs as Read, Write, Destructive or Unknown. The classifier is syntactic and runs on the statement text.

- `SELECT … INTO` and row-locking reads (`FOR UPDATE`, `FOR SHARE`) count as writes.
- `EXPLAIN ANALYZE` takes the classification of the statement it runs.
- Text that does not parse counts as Unknown.

Confirmation is required:

- **On every connection:** `TRUNCATE`, and `UPDATE` or `DELETE` without a `WHERE` clause.
- **On Production:** any write, destructive or unknown statement, and any data-editor save.
- **Other cases:** `EXPLAIN ANALYZE` of a write, multi-statement SQL from a code file, table actions, and CSV import.

Read-only connections refuse writes at the server, because the session is `READ ONLY`. Exports run only read statements, so a write or a row lock is never repeated.

Limits of the classifier:

- It does not inspect functions. A `SELECT` that calls a function with side effects, such as `nextval()`, is classified as a read. On a Production connection that is not read-only, such a statement runs without confirmation. A read-only connection rejects it at the server.
- Statements that fail to parse are Unknown. On Production they are confirmed. On other environments they are not.

## Keyboard shortcuts

Bindings from the bundled macOS keymap:

| Shortcut | Action | Where |
|----------|--------|-------|
| Cmd+Enter | `ExecuteQuery`: run statement at cursor or selection | Full SQL editors |
| Ctrl+Cmd+Enter | `ExecuteScript`: run the whole script | Full SQL editors |
| Cmd+Alt+X | `ExplainAnalyze`: run `EXPLAIN ANALYZE` | Full SQL editors |
| Ctrl+Space | Zed's completion menu, which includes the SQL suggestions in SQL files | Editors |
| Cmd+Alt+Shift+O | `SearchDatabaseObjects` | Workspace |
| Ctrl+Shift+D | Toggle the database panel | Workspace |
| Enter | `ViewCell`: open the cell viewer | Result grid |
| Shift+Enter | `ViewCell`: open the cell viewer | Data editor |
| Cmd+C | `CopySelection`: copy the selection | Result grid, data editor |

On Linux and Windows the same actions use Ctrl in place of Cmd, with these differences: run statement is Ctrl+Enter in `.sql`, `.psql` and `.pgsql` files only (elsewhere Ctrl+Enter keeps the editor's "newline below"), run script is Ctrl+Shift+Alt+Enter, and toggling the database panel has no default key because Ctrl+Shift+D opens the debug panel there.

Actions without a default key, such as `Explain`, `FormatSql`, `CancelQuery`, `ToggleAutoCommit`, `CommitTransaction`, `RollbackTransaction` and `GoToDatabaseObject`, are in the command palette. Bind them in your keymap if you want a shortcut.

## Test database

`script/pgblade-test-db` manages a local PostgreSQL container for the integration tests and for manual testing. It needs Docker and the `postgres:16-alpine` image.

```sh
script/pgblade-test-db start       # start or create the container on 127.0.0.1:15432 (seeds on first creation)
script/pgblade-test-db seed        # load the seed file again (idempotent)
script/pgblade-test-db reset       # drop, recreate and seed
script/pgblade-test-db psql        # interactive psql session
script/pgblade-test-db stop
script/pgblade-test-db start-ssl   # TLS server on 127.0.0.1:15433
script/pgblade-test-db stop-ssl
```

Connection details:

- **Plain:** `postgresql://pgblade_test:pgblade_test@127.0.0.1:15432/pgblade_test`
- **TLS:** the same credentials on port 15433. The self-signed CA is written to `target/pgblade-test-ssl/ca.crt`. Use it as the root certificate with Verify CA or Verify Full.
- **Second database:** `pgblade_test_2`. A read-only role, `pgblade_readonly`, is also seeded.

The seed contains schemas `sales`, `inventory` and `audit`, enum, JSONB and array columns, partitioned tables, a 200,000-row table and `$$`-bodied functions.

Run the test suites with:

```sh
PGBLADE_REQUIRE_TEST_DB=1 cargo test -p pgblade-core -p pgblade-postgres -p database_panel
```

With `PGBLADE_REQUIRE_TEST_DB=1`, tests that need the database fail when it is unreachable. Without it, they skip.

## Known limitations

- Foreign tables and custom types are not shown in the navigator, completion or object search.
- With several windows open, completion uses the connections of the most recently opened window.
- Format SQL refuses statements that contain `$$` bodies.
- A connection deleted while it is still connecting can still open a session.
- The safety classifier does not inspect functions. See [Safety model](#safety-model).
- The fork has merged upstream Zed once (`d2a4fb6ded`, merge commit `45166a9aad`). No second merge has been made.
