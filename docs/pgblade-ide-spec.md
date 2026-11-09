# PgBlade IDE — Product Spec

Status: binding authority for the `pgblade-ide` branch. Plans in `docs/pgblade-plans/` argue from this file.

## Goal

A full PostgreSQL IDE inside the Zed fork that can replace DBeaver and DataGrip for daily work: manage and edit many connections, write and run SQL with schema-aware intelligence, browse and edit data, and inspect/alter schema — at Zed speed.

## Users and workflows that must work end-to-end

1. **Connect**: create, edit, duplicate, delete, test connections (host/port/db/user/password, SSL modes incl. verify-full, SSH tunnel, environment color, read-only flag). Several connections open at the same time.
2. **Query console**: open a `.sql` file or scratch console bound to a connection, put the caret in one of many statements, Cmd+Enter runs exactly that statement. Selection runs the selection. "Execute Script" runs all statements in order and stops at the first error.
3. **Results**: typed, correctly rendered values (numeric, timestamps, json, arrays, enums, NULL distinct from empty string), fast scrolling over 100k+ fetched rows, page-wise fetching from a server-side cursor, sort, filter, copy cell/rows in several formats, view large values.
4. **Data editing**: open a table as a tab, filter (WHERE) and order server-side, edit cells inline, add/delete rows, see pending changes highlighted, preview the generated SQL, Save applies all changes in one transaction keyed by primary key, Revert discards.
5. **Transactions**: auto-commit by default; manual mode with Commit/Rollback; visible "transaction open" indicator; cancel a running query.
6. **Safety**: production connections confirm writes/destructive statements; read-only connections refuse writes; UPDATE/DELETE without WHERE always asks.
7. **Schema**: navigator tree per connection (databases → schemas → tables/views/matviews/functions/sequences/types → columns/keys/indexes/triggers), DDL view, structure view, quick search for objects.
8. **Intelligence (DataGrip parity targets)**: completion for keywords, schemas, tables, columns including alias resolution (`u.` after `FROM users u`), functions; server errors highlighted at the reported position; formatting.
9. **Import/export**: export full results/tables to CSV/JSON/SQL INSERT files (not capped at the grid page), import CSV into a table.
10. **Admin**: sessions/locks/activity, explain plans (tree with hot-spot hints), the existing DBA actions keep working.

## Global constraints

- Rust, edition per workspace; follow `CLAUDE.md` in the repo root (no `unwrap()` in non-test code, no `let _ =` on fallible calls, no `mod.rs`, full-word identifiers, comments only for non-obvious "why").
- All database I/O is async and off the UI thread; the UI never blocks on the network.
- Every user-visible statement execution goes through the shared execution path (splitter → safety check → session) — no ad-hoc string rewriting of user SQL (no injected `LIMIT`).
- Introspection, health checks and canned admin queries run on a separate metadata connection, never inside the user's transaction.
- Minimum server version is PostgreSQL 12. The driver refuses older servers at connect time, before the schema tree loads (the loader reads `pg_attribute.attgenerated`).
- Result rendering is virtualized and must not clone the full result set per frame.
- Credentials never stored in plaintext or reversible encoding in SQLite once M6 lands; until then keep the existing behavior but do not spread it.
- New crates/dependencies only when no installed workspace dependency covers the need.
- Tests: pure logic gets unit tests; anything touching Postgres gets an integration test in `crates/pgblade-postgres/tests/` against `script/pgblade-test-db` (127.0.0.1:15432, user/password/db `pgblade_test`).
- Per-task verification: `cargo fmt -p <crate>`, `cargo clippy -p <crates> --all-targets -- --deny warnings`, `cargo test -p <crates>`; `./script/clippy -p <crate>` (release) once per milestone.
- Commits: conventional prefix (`feat:`, `fix:`, `test:`, `refactor:`, `docs:`), English, no `Co-Authored-By` lines, never mention AI tooling in messages. Never push. Never commit `.env` files.
- Record every user-visible change in `docs/DEVELOPMENT_LOG.md` at the end of each milestone (this repo's audit log).

## Milestones

| # | Name | Outcome |
|---|------|---------|
| M1 | Core execution | Correct typed values, statement splitter, cursor paging, writes/DDL work, safety confirmation, fast grid |
| M2 | Connections | Multiple simultaneous connections, per-editor binding, connection editing/duplication, TLS, database switching |
| M3 | Data editor | Table tab with server-side filter/sort/paging, inline edit, pending changes, SQL preview, transactional save |
| M4 | Transactions & results | Manual commit mode, cancel, cell viewer, copy formats, full export to file, column resize |
| M5 | Intelligence | Alias-aware completion, error position highlighting, object search, go-to-DDL |
| M6 | Schema & polish | Keychain credentials, explain tree, structure view, rebase on current Zed, docs |
