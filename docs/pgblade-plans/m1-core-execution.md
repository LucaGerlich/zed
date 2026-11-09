# M1 — Core execution

Spec: `docs/pgblade-ide-spec.md` (binding). Branch: `pgblade-ide`.

Outcome: every statement a user runs from an editor executes correctly (reads, writes, DDL, scripts), values render with their real types, large results page from a server-side cursor, production connections ask before writes, and the grid stays fast.

## Global Constraints

- Follow repo-root `CLAUDE.md`: no `unwrap()`/`expect()` outside tests, no `let _ =` on fallible calls, no `mod.rs`, full-word identifiers, comments only for non-obvious "why".
- No injected SQL rewriting of user statements (no appended `LIMIT`). The only wrapping allowed is the `DECLARE pgblade_cursor NO SCROLL CURSOR FOR <statement>` defined in Task 4.
- Introspection, health checks and canned admin queries use the metadata connection; user statements use the user connection.
- New dependencies only if not already in `Cargo.lock`; `postgres-protocol` (already a transitive dependency) may be added as a direct workspace dependency.
- Integration tests need `script/pgblade-test-db start` (127.0.0.1:15432, user/password/db `pgblade_test`). Seeded objects you may rely on: `public.users` (1000 rows), `public.big_table` (200,000 rows, `id` 1..200000), `public.no_pk_log`, `sales.orders`, `sales.order_status` enum, `inventory.products`, role `pgblade_readonly` (password `pgblade_readonly`, SELECT only).
- Verification before each commit: `cargo fmt -p <crate>`, `cargo clippy -p <crates you touched> --all-targets -- --deny warnings`, `cargo test -p <crates you touched>` with the test DB running. Report exact commands and results.
- Commits: conventional prefix (`feat:`, `fix:`, `test:`, `refactor:`), English, imperative, NO `Co-Authored-By` lines, never mention AI tools. Never push. Small logical commits are fine.

---

### Task 1: Make the pgblade-postgres integration tests compile and run

Files: `crates/pgblade-postgres/tests/integration.rs`

1. `test_profile()` is missing the `ssh` field added to `ConnectionProfile`; add `ssh: SshConfig::default()` (import from `pgblade_core::connection`; check `SshConfig` implements `Default`, it should).
2. Update the header comment and the skip message to say `script/pgblade-test-db start`.
3. `require_test_db`: if the environment variable `PGBLADE_REQUIRE_TEST_DB` is set (any non-empty value) and the database is unreachable, `panic!` with a clear message instead of skipping. Otherwise keep the current skip behavior.
4. Run `PGBLADE_REQUIRE_TEST_DB=1 cargo test -p pgblade-postgres` with the test DB running. All tests must pass. If an existing test fails for reasons unrelated to compilation, fix the test only if the test itself is wrong; if the product code is wrong, report it as a concern instead of changing product code.

Commit: `test: fix pgblade-postgres integration tests after SSH config field`.

---

### Task 2: Decode every Postgres value with its real type

Problem: `crates/pgblade-postgres/src/row_convert.rs` falls back to `row.try_get::<String>` for unhandled types. tokio-postgres only accepts text-like types for `String`, so numeric, date, timestamp(tz), time, interval, inet, enum, array, money … all render as **NULL** today. A non-NULL value must never render as NULL.

Files: `crates/pgblade-core/src/result.rs`, `crates/pgblade-postgres/src/row_convert.rs`, `crates/pgblade-postgres/Cargo.toml` (+ workspace `Cargo.toml` if adding `postgres-protocol`), `crates/pgblade-postgres/tests/integration.rs`. Update any `match` on `CellValue` in `crates/database_panel` so it still compiles (render new variants like the closest existing one; numeric right-aligned like numbers if the code distinguishes).

Requirements:
1. Add `CellValue` variants: `Numeric(String)` (exact decimal text), `Interval(String)`, `Unsupported { type_name: String }`. `display()`: Numeric/Interval show their string; Unsupported shows `<type_name>` e.g. `<tsvector>`.
2. Replace the per-type `try_get` code with one private type `PgCell(CellValue)` implementing `tokio_postgres::types::FromSql` with `accepts` returning `true` for every type, `from_sql_null` returning `CellValue::Null`, and `from_sql` dispatching on the type. Use `row.try_get::<_, PgCell>(idx)`; on a decode error, log with `tracing::warn!` and produce `Unsupported { type_name }` — never `Null`.
3. Decoding table (binary wire format):
   - bool → Boolean; int2/int4/int8/oid → Integer; float4/float8 → Float.
   - numeric → `Numeric` exact text, honoring display scale (`12.50` for `numeric(12,2)` value 12.5), negative numbers, zero, values < 1 (`0.001`), large values, `NaN`, `Infinity`, `-Infinity`. Write the binary numeric decoder yourself (ndigits i16, weight i16, sign u16 [0x0000 pos, 0x4000 neg, 0xC000 NaN, 0xD000 +inf, 0xF000 -inf], dscale u16, then base-10000 digits i16).
   - money → `Numeric` with exactly 2 fraction digits (i64 cents).
   - text, varchar, bpchar, name, citext (by name), unknown, xml → Text. json → Json (raw text). jsonb → Json (skip the leading version byte 1).
   - bytea → Bytes. uuid → Uuid.
   - date → Date `YYYY-MM-DD`; time → Time `HH:MM:SS[.fraction]`; timetz → Time with offset `HH:MM:SS[.fraction]+HH[:MM]` (wire: i64 micros, i32 offset seconds WEST of UTC); timestamp → Timestamp `YYYY-MM-DD HH:MM:SS[.fraction]`; timestamptz → Timestamp in UTC with `+00` suffix. Fraction: microseconds with trailing zeros trimmed, omitted when zero. `infinity`/`-infinity` (i64::MAX / i64::MIN for timestamps, i32::MAX / i32::MIN for dates) → Text `infinity` / `-infinity`. Using chrono (already a dependency) or `postgres-protocol` helpers is fine.
   - interval → `Interval` in Postgres default output style, e.g. `1 year 2 mons 3 days 04:05:06.5`, `-00:00:01`, `00:00:00` for zero, `3 days` when time part is zero (wire: i64 micros, i32 days, i32 months).
   - inet/cidr → Text: inet omits the prefix when it is the full host length (`192.168.0.1`, `192.168.0.1/24`), cidr always shows it (`10.0.0.0/8`); IPv6 supported.
   - macaddr / macaddr8 → Text lowercase colon-separated.
   - enum kinds → Text (label bytes are UTF-8). Domain kinds → decode as the underlying type.
   - array kinds → `Array` decoded recursively with the member type; multi-dimensional arrays become nested `Array`s; NULL elements → `Null`.
   - range kinds → Text in Postgres syntax, e.g. `[1,10)`, `empty`, `(,5]`, `["2026-01-01 00:00:00","2026-02-01 00:00:00")` style is acceptable as long as bounds/inclusivity are right.
   - anything else → `Unsupported { type_name }`.
4. `extract_columns`: show array type names as `text[]` instead of `_text`.
5. Unit tests in `row_convert.rs` for the numeric decoder (hand-built byte buffers: 0, 12.50 with dscale 2, -0.001, 123456789.123, NaN, Infinity), the interval formatter, and the inet formatter.
6. Integration test `typed_values_decode` using the existing `session.execute(sql)` that selects one row of literals and asserts each `CellValue`:
   `12.50::numeric(12,2)`, `'NaN'::numeric`, `NULL::numeric` (→ Null), `''::text` (→ Text("")), `'2026-01-15'::date`, `'2026-01-15 10:23:45.123+01'::timestamptz` (→ `2026-01-15 09:23:45.123+00`), `'2026-01-15 10:23:45'::timestamp`, `'infinity'::timestamp`, `'04:05:06.5'::time`, `'1 year 2 mons 3 days 04:05:06.5'::interval`, `'192.168.0.1/24'::inet`, `'10.0.0.0/8'::cidr`, `'08:00:2b:01:02:03'::macaddr`, `12.34::money`, `ARRAY[1,NULL,3]`, `'{{1,2},{3,4}}'::int[]`, `'paid'::sales.order_status`, `'[1,10)'::int4range`, `'a b'::tsvector` (→ Unsupported `tsvector`), `'{"a":1}'::jsonb`.
   Plus: `SELECT balance, created_at, last_login, tags, born_on FROM public.users WHERE balance IS NOT NULL AND last_login IS NOT NULL AND tags IS NOT NULL AND born_on IS NOT NULL LIMIT 1` returns no `Null` cells.

Commit: `fix: decode numeric, temporal, network, enum and array values instead of showing NULL`.

---

### Task 3: Postgres-aware statement splitter

Files: new `crates/pgblade-core/src/sql_split.rs`, register in `crates/pgblade-core/src/lib.rs`.

API (exact):
```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementSpan {
    /// Byte range of the statement in the source, trimmed of surrounding
    /// whitespace, excluding the terminating `;`.
    pub range: std::ops::Range<usize>,
}

impl StatementSpan {
    pub fn text<'a>(&self, source: &'a str) -> &'a str;
}

pub fn split_statements(source: &str) -> Vec<StatementSpan>;
pub fn statement_at(source: &str, offset: usize) -> Option<StatementSpan>;
/// Uppercased first keyword, skipping whitespace, comments and opening parentheses.
pub fn leading_keyword(statement: &str) -> Option<String>;
```

Lexing rules (outside these constructs a `;` ends a statement):
- `'…'` strings with `''` escapes; `E'…'`/`e'…'` strings where a backslash escapes the next character (so `E'it\'s'` stays one string).
- `"…"` identifiers with `""` escapes.
- Dollar quotes `$tag$…$tag$` where `tag` is empty or matches `[A-Za-z_][A-Za-z0-9_]*`; `$1` (digit after `$`) is a positional parameter, not a dollar quote. Inner `$$` inside `$body$…$body$` does not close it.
- `--` comments to end of line; `/* … */` comments, nested.
- SQL-standard function bodies: after the keyword pair `BEGIN ATOMIC` (case-insensitive, outside strings/comments) semicolons do not terminate until the matching `END`; inside the block `CASE` increments and `END` decrements nesting.
- Statements that contain only whitespace and/or comments are dropped. `;;` produces no empty statement.
- An unterminated string/comment/dollar quote at end of input makes the rest of the input part of the last statement; never panic.
- All offsets are byte offsets; must be correct for multi-byte UTF-8 text.

`statement_at(source, offset)` (clamp offset to `source.len()`):
1. If `offset` lies within a span's range, or at its end, or on its terminating `;` → that span.
2. Else the closest span ending before `offset` if the text between its end (after its `;`) and `offset` contains no blank line (two newlines with only spaces/tabs between).
3. Else the first span starting after `offset` if the text between `offset` and its start contains no blank line.
4. Else `None`.

Unit tests (≥ 20) covering every rule above, including: semicolon inside each construct; `$body$` containing `$$`; `$1`; `BEGIN ATOMIC … CASE … END … END;`; `;;`; comment-only statement; emoji before a statement (byte offsets); `statement_at` inside, right after `;`, at end of line, on the line directly above a statement, on a blank line between two statements (→ None); `leading_keyword` for `-- c\n  (SELECT 1)`, `with x as (select 1) select * from x` → `WITH`, `/* c */ insert …` → `INSERT`; unterminated string.

Commit: `feat: add Postgres-aware SQL statement splitter`.

---

### Task 4: Session execution model — metadata + user connection, server-side cursors

Files: `crates/pgblade-core/src/driver.rs`, `crates/pgblade-core/src/result.rs`, `crates/pgblade-postgres/src/{driver.rs,session.rs,error_map.rs,row_convert.rs}`, `crates/pgblade-postgres/tests/integration.rs`, and only the minimal compile fixes needed in `crates/database_panel` (no UI redesign here).

0. Hardening first, as its own commit `fix: bound array header sizes when decoding rows`: in `row_convert.rs` array decoding, reject a dimension count outside `0..=6` before allocating (Postgres' MAXDIM is 6), and reject element counts whose product exceeds the remaining byte length (each element needs at least 4 length bytes) before looping. Unit tests with hand-built malformed headers (dims = 1_000_000; dims = 1 with length 2^30 on a 20-byte buffer) must return an error, not allocate or loop.

1. `PostgresDriver::connect` opens **two** connections (concurrently): a metadata connection and a user connection. Both connection tasks run on the tokio runtime. If `profile.read_only_default` is true, run `SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY` on the user connection right after connecting.
2. Add to `pgblade_core::result`:
```rust
#[derive(Debug, Clone)]
pub enum ExecutionOutcome {
    Rows {
        columns: Vec<ColumnMeta>,
        rows: Vec<Vec<CellValue>>,
        /// More rows can be fetched with `fetch_more`.
        has_more: bool,
        /// Rows were dropped because a non-cursor statement exceeded the cap.
        truncated: bool,
    },
    Command { rows_affected: Option<u64> },
}
```
3. Extend `DatabaseSession` (keep existing methods; `execute` keeps its signature and 5,000-row cap but now runs on the **metadata** connection, as do all `list_*` introspection methods; `cancel` targets the **user** connection):
```rust
async fn execute_user(&self, sql: &str, page_size: usize) -> Result<ExecutionOutcome, QueryError>;
async fn fetch_more(&self, page_size: usize) -> Result<ExecutionOutcome, QueryError>;
async fn close_cursor(&self) -> Result<(), QueryError>;
fn in_transaction(&self) -> bool;
async fn ping(&self) -> Result<(), QueryError>; // SELECT 1 on the metadata connection
fn is_closed(&self) -> bool; // either client closed
```
4. `execute_user` semantics (serialize user operations with a `tokio::sync::Mutex` around user-connection state; `cancel` and `in_transaction` must not take that mutex — mirror the flag in an `AtomicBool`):
   - First close any open cursor (as in `close_cursor`).
   - Transaction tracking by `pgblade_core::sql_split::leading_keyword` (Task 3): after a successful `BEGIN`/`START` → in transaction; after `COMMIT`/`END`/`ROLLBACK`/`ABORT` (but not `ROLLBACK TO …`) or `PREPARE TRANSACTION` → not in transaction (a failed `COMMIT` also ends it).
   - **Cursor path** when the leading keyword is `SELECT`, `VALUES` or `TABLE`, or it is `WITH` and `sqlparser` (PostgreSqlDialect, already a pgblade-core dependency — put the eligibility check in pgblade-core, e.g. `classifier.rs`) parses it as a query with no data-modifying CTE; `SELECT … INTO` is not eligible. Steps: if not in a user transaction, send `BEGIN` and remember it is our own transaction; strip trailing whitespace and `;`; run `DECLARE pgblade_cursor NO SCROLL CURSOR FOR <statement>`; prepare and run `FETCH FORWARD <page_size + 1> FROM pgblade_cursor`; columns come from the prepared FETCH statement. Keep the extra lookahead row buffered so `has_more` is exact. When the cursor is exhausted, `CLOSE pgblade_cursor` and `COMMIT` our own transaction.
   - On any error in the cursor path: if it was our own transaction, `ROLLBACK`; clear cursor state; return the error.
   - **Other row-returning statements** (e.g. `UPDATE … RETURNING`, `SHOW`, `EXPLAIN`, `FETCH`): stream with `query_raw`, keep at most 10,000 rows, drain the rest, set `truncated` when rows were dropped, `has_more = false`.
   - **No-column statements**: `execute_raw`; `rows_affected = Some(n)` only when the leading keyword is `INSERT`, `UPDATE`, `DELETE`, `MERGE` or `COPY`, otherwise `None`.
5. `fetch_more(page_size)`: continue the open cursor with the same lookahead logic; if no cursor is open return `QueryError::Other { message: "no open result cursor" }`.
6. `close_cursor`: `CLOSE pgblade_cursor` and `COMMIT` if it was our own transaction; no-op when nothing is open.
7. Map SQLSTATE `57014` to `QueryError::Cancelled` in `error_map.rs` if not already.
8. Update the existing `database_panel` call sites only as needed to compile (they may keep using `execute`).

Integration tests (DB required), each self-contained (create/drop uniquely named scratch tables):
1. CREATE TABLE / INSERT 3 rows / UPDATE 2 / DELETE 1 / DROP TABLE via `execute_user` → `Command` with `None`, `Some(3)`, `Some(2)`, `Some(1)`, `None`.
2. `SELECT id FROM public.big_table ORDER BY id`, page 500 → ids 1..=500, `has_more`; `fetch_more(500)` → 501..=1000; then `execute_user("SELECT 1", 500)` succeeds and `in_transaction()` is false.
3. `SELECT 1` → one row, `has_more == false`, `in_transaction() == false`.
4. `BEGIN` → `in_transaction()`; INSERT into scratch; cursor SELECT sees it; `ROLLBACK` → not in transaction and the row is gone.
5. `UPDATE … RETURNING` on scratch → `Rows` and the change persists.
6. `VACUUM public.no_pk_log` → `Command`.
7. Cancel: spawn `execute_user("SELECT pg_sleep(10)", 500)`, call `cancel()` after ~300 ms → `QueryError::Cancelled` within 3 s; then `SELECT 1` works.
8. While a cursor over `big_table` is open, `list_tables("public")` works and `fetch_more` still returns the next page.
9. Profile with `read_only_default = true` (as `pgblade_test`) → INSERT fails with code `25006`.
10. `SELECT * FROM missing_table_xyz` → error; `in_transaction()` false; next statement works.
11. `WITH x AS (SELECT 1 AS a) SELECT * FROM x` works; `WITH d AS (DELETE FROM <scratch> RETURNING *) SELECT * FROM d` works and deletes.

Commits: `feat: separate metadata and user connections with cursor-based paging` (+ `test:` commit if you split).

---

### Task 5: Result panel execution pipeline on the new session API

Files: `crates/database_panel/src/result_panel.rs`, plus the call sites in `crates/database_panel/src/lib.rs` and `connection_panel.rs` that call `execute_query`, `execute_query_with_source`, or rely on the removed paging behavior.

1. New entry points on `ResultPanel`:
   - `run_statements(&mut self, statements: Vec<String>, session: Arc<dyn DatabaseSession>, runtime: Arc<Runtime>, source_table: Option<(String, String)>, cx)` — runs statements sequentially via `execute_user(statement, PAGE_SIZE)` with `const PAGE_SIZE: usize = 500`.
   - `run_metadata_query(&mut self, sql: String, label: Option<String>, session, runtime, cx)` — runs `session.execute(sql)` (metadata connection) and shows the rows in a new tab. Route `execute_system_query` and the other canned admin/DBA queries in `lib.rs` through this.
   - Keep `execute_query`/`execute_query_with_source` as thin wrappers over `run_statements` (single statement) so other callers keep working.
2. Each `Rows` outcome opens a new result tab labeled with `smart_label(statement)`. `Command` outcomes and per-statement timings are appended to a single **Output** tab (one line per statement: index, first 80 chars collapsed to one line, `N rows affected` or `OK`, duration ms). Create/refresh the Output tab only if at least one `Command` ran or the script has more than one statement.
3. On error: stop the script, show an error tab with `Statement i of n failed`, the statement text, and message/detail/hint/position from `QueryError::Postgres`.
4. After the run, emit `ResultPanelEvent::SchemaChanged` once if any successful statement's leading keyword is CREATE, ALTER, DROP, TRUNCATE, COMMENT, GRANT or REVOKE.
5. Remove every `" LIMIT "` injection and the re-execute-based `load_more`/`load_all`/`refresh` paging:
   - **Load more** → `fetch_more(PAGE_SIZE)` appending rows, allowed only for the tab that owns the open cursor (track it by tab id); other tabs show "re-run to load more".
   - **Load all** → loop `fetch_more(5_000)` until `!has_more` or the tab holds `MAX_GRID_ROWS = 1_000_000` rows (then show a truncated notice).
   - **Refresh** → re-run the tab's statement with `execute_user` and replace its rows.
6. Use a stable `u64` tab id for async updates instead of the captured index (closing a tab while a query runs must not update the wrong tab).
7. While a run is in progress show the loading state with a **Cancel** button calling `session.cancel()`; register a `database_panel::CancelQuery` action that does the same (no default keybinding). A new run while one is running is rejected with a visible message.
8. `#[gpui::test]` tests with a fake `DatabaseSession` (implement the trait in the test module) covering: two SELECTs → two result tabs; INSERT + SELECT → Output tab + result tab; script stops at the failing statement and later statements never execute; load more appends; SchemaChanged emitted after CREATE. Add `gpui = { workspace = true, features = ["test-support"] }` (and whatever else the tests need) to `[dev-dependencies]`, following how other Zed panel crates do it.

Commit: `feat: run statements through cursor-based session API with output log and cancel`.

---

### Task 6: Editor integration — statement at cursor, selection, script

Files: `crates/database_panel/src/lib.rs`, `assets/keymaps/default-macos.json` (and the Linux/Windows keymaps if they contain the database bindings).

1. Extract a pure, unit-tested function:
```rust
pub(crate) fn statements_to_run(
    text: &str,
    selection: Option<std::ops::Range<usize>>,
    cursor: usize,
    mode: RunMode, // RunMode::Current | RunMode::Script
    is_sql_buffer: bool,
) -> Vec<String>
```
   - `Current` with a non-empty selection → all statements inside the selection (via `split_statements` on the selected text); without selection → `statement_at(text, cursor)`; nothing found → empty vec.
   - `Script` → all statements of the selection if non-empty, else of the whole buffer.
   - When `!is_sql_buffer`, apply the existing `strip_string_delimiters` to the selected text/statement before splitting. When `is_sql_buffer`, never alter the text. Remove the unconditional `\n`/`\t`/`" +` replacements from SQL buffers (keep the concatenation cleanup for non-SQL buffers only).
   - A buffer counts as SQL when its language name is `SQL` (case-insensitive) or its file extension is `sql`, `pgsql` or `psql`, or it has no file and no language (scratch).
2. `ExecuteQuery` (Cmd+Enter) uses `RunMode::Current`; new `ExecuteScript` action uses `RunMode::Script`; both call `ResultPanel::run_statements`. Empty result → show "No SQL statement at cursor" in the result panel.
3. `ExplainAnalyze` uses the same `Current` resolution (single statement; if several, use the first).
4. Keybinding for `ExecuteScript`: search all keymaps in `assets/keymaps/` for conflicts and pick the first free of `cmd-alt-enter`, `ctrl-cmd-enter`, `alt-x`; record the choice in your report. Register `CancelQuery` (from Task 5) in the command palette only.
5. Unit tests for `statements_to_run` (≥ 8): cursor in second of three statements; selection spanning two statements; script mode; Python triple-quoted SQL in a non-SQL buffer; SQL buffer containing `'\n'` stays byte-identical; empty buffer; cursor on blank line between statements → empty.

Commit: `feat: execute statement at cursor, selection or whole script`.

---

### Task 7: Safety confirmation before risky statements

Files: `crates/pgblade-core/src/safety.rs`, `crates/pgblade-core/src/classifier.rs`, `crates/database_panel/src/lib.rs` (execution entry points from Task 6). Table actions in `connection_panel.rs` are rerouted in Task 9 using the helper from step 3.

1. In `classifier.rs`: `pub fn is_unbounded_write(sql: &str) -> bool` — true for `UPDATE`/`DELETE` without a `WHERE` clause (sqlparser AST), including inside a CTE.
2. In `safety.rs`:
```rust
pub struct ConfirmationRequest {
    pub reason: String,
    pub statements: Vec<String>,
}
pub fn confirmation_needed(statements: &[String], environment: Environment) -> Option<ConfirmationRequest>;
```
   Rules: (a) any unbounded write on any environment → reason "UPDATE/DELETE without WHERE affects every row"; (b) on `Environment::Production`, any statement classified `Write`, `Destructive` or `Unknown` (unparseable) → reason "Writing to a production database". `Read` and `TransactionControl` never require confirmation. `statements` lists only the offending ones.
3. Add one helper in `lib.rs` (e.g. `run_with_confirmation`) that takes the statements, session, runtime, environment and optional source table; if `confirmation_needed` returns `Some`, it shows `window.prompt(PromptLevel::Warning, reason, Some(<offending statements, each truncated to 200 chars>), &["Execute", "Cancel"], cx)` and only calls `ResultPanel::run_statements` on "Execute". Editor actions (`ExecuteQuery`, `ExecuteScript`) use it. Make it `pub(crate)` so Task 9 can reuse it from `connection_panel.rs`.
4. Unit tests for the policy: prod + SELECT → None; prod + INSERT → Some; dev + `DELETE FROM t` → Some; dev + `DELETE FROM t WHERE id = 1` → None; `WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d` on dev → Some; unparseable text on prod → Some; prod + `BEGIN`/`COMMIT` → None; mixed list returns only the offending statements.

Commit: `feat: confirm unbounded and production writes before executing`.

---

### Task 8: Fast, correct result grid

Files: `crates/database_panel/src/result_panel.rs`.

1. Per tab, keep `visible_rows: Vec<usize>` (indices into the tab's rows) recomputed only when rows, sort or filter change. Rendering, copy/export of visible rows, row selection, Edit Row and Delete Row use these indices. No `Vec<Vec<CellValue>>` clone anywhere in the render path.
2. Typed sort with precomputed sort keys (compute each row's key once per sort, not per comparison): NULLs last ascending (first descending); Integer/Float/Numeric compare numerically (Numeric parsed to f64 for ordering, ties fall back to text); Boolean false < true; everything else by display text.
3. Generated SQL in the result panel (Edit Row, Delete Row, INSERT/UPDATE/DELETE export): quote identifiers with the existing `escape_sql_identifier`; literals: text escapes `'`, Numeric/Integer/Float unquoted (`NaN`/`Infinity` quoted), Bytes `'\x…'::bytea`, Json `'…'::jsonb`, Array as `'{…}'` text literal with every element escaped (array-literal quoting for `"`/`\` and SQL quoting for `'`), Null `NULL`, Unsupported → bare `NULL` (never interpolate the server-supplied type name into generated SQL, not even inside a comment — quoted type names can contain `*/`). In generated WHERE clauses, skip columns whose value is Unsupported, Json or Bytes (equality on them is unreliable) and add a unit test that a value containing `'`, `*/` and `--` round-trips into a safe literal.
4. Extract the permutation logic into pure functions and unit-test them: sort by numeric column with NULLs, descending, filter + sort combined, filter matching is case-insensitive, Edit Row picks the right underlying row after sorting.

Commit: `perf: index-based sorting and filtering in the result grid`.

---

### Task 9: Health check and metadata routing

Files: `crates/database_panel/src/connection_panel.rs`, `crates/database_panel/src/lib.rs`.

1. Health check uses `session.ping()`. Mark the connection lost only if `session.is_closed()` is true or `ping` fails with a non-`QueryError::Postgres` error; a Postgres error (e.g. statement timeout) is logged and the check continues.
2. Schema tree loading and object details use the session's `list_*` methods (already metadata) — verify nothing in connection_panel runs introspection through `execute_user`.
3. In `connection_panel.rs` (lib.rs canned queries were already rerouted in Task 5): table preview (double-click / SEL) runs `SELECT * FROM <quoted schema>.<quoted table>` through `run_statements` with `source_table` set; DDL/COUNT/admin info panels use `run_metadata_query`; TRUNCATE/VACUUM and any other write action go through the Task 7 `run_with_confirmation` helper.
4. Manually exercise against the test DB is not possible headlessly — instead add a short checklist to your report of every action you rerouted.

Commit: `fix: route health checks and admin queries through the metadata connection`.
