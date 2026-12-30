# PgBlade IDE — handoff (2026-11-10)

Branch `pgblade-ide`, pushed to `github.com/LucaGerlich/zed` on 2026-12-30. Spec: `docs/pgblade-ide-spec.md`. Plans: `docs/pgblade-plans/m1…m6`. What was built, milestone by milestone: `docs/DEVELOPMENT_LOG.md` phases 8–13. User guide: `PGBLADE.md`.

## State at handoff

- M1–M6 complete; every task went through an implementation, a review and fix rounds until approved.
- Tests: 907 passing, 0 failing (`PGBLADE_REQUIRE_TEST_DB=1 cargo test -p pgblade-core -p pgblade-postgres -p database_panel`; 87 of them run against the seeded test database).
- Lint: `./script/clippy -p database_panel -p pgblade-core -p pgblade-postgres` (release) clean; debug clippy `--deny warnings` clean.
- App: builds and starts cleanly (launched after every milestone; first frame rendered, no panic in the log).
- File size rule: no file in the three PgBlade crates has more than 800 lines of non-test code.
- `README.md` starts with the review marker the repository's `CLAUDE.md` requires; remove those two lines once you have reviewed the branch.

## Try it

```bash
script/pgblade-test-db start
cargo run -p zed
```

Connect to `127.0.0.1:15432`, database/user/password `pgblade_test`. Useful things to try: `public.users` (1,000 rows) and `public.big_table` (200,000 rows) in the data editor; manual commit mode in the status bar; Cmd+Alt+Shift+O object search; `SELECT u. FROM users u` completion; EXPLAIN ANALYZE on a join; Export… of `big_table`.

## Continue on a new machine

`main` and `development` do not contain the IDE work, so clone the `pgblade-ide` branch:

```bash
git clone -b pgblade-ide https://github.com/LucaGerlich/zed.git pgblade
```

```bash
cd pgblade && git remote add upstream https://github.com/zed-industries/zed.git
```

Install the prerequisites from `PGBLADE.md` (Xcode, Metal Toolchain, rustup, cmake, Docker for the test database), then follow "Try it" above. The first build compiles all of Zed.

Not in the repository: connections saved in the app and their passwords (they stay in the app's local database and the system keychain) and the test containers. `script/pgblade-test-db start` and `start-ssl` recreate the containers and their data.

To merge upstream Zed again: use a side branch, take upstream's `Cargo.lock` and let `cargo metadata` add the PgBlade dependencies back, start both test containers, then run the tests, `./script/clippy` and a start of the app. GPUI double-borrow crashes only show up when the app runs, not in unit tests.

## Next step

The goal after M1–M6 is an AI-first SQL editor. Nothing is designed or built yet. Zed already ships an agent panel, edit predictions, model providers (cloud and local) and MCP support to build on. The open question is which moments in real database work the AI should help with. Two more decisions are open: the product name, and whether it stays PostgreSQL-only.

## Not verified by a person

All checks were automated (unit, gpui and integration tests, release lint, startup launches). Nobody has clicked through the UI. The things most worth a manual look: the EXPLAIN tree and structure view layout, column drag handles, the cell viewer modal, the copy/export menus, the quit prompt with an open transaction, and the error highlight colour.

## Decisions I made (rulings)

The full list (≈70) is in `docs/pgblade-plans/ledgers/`, one file per milestone. The ones you are most likely to want to revisit:

Process
- Worked on `pgblade-ide` in the main checkout (no worktree — a fresh worktree means a full Zed rebuild).
- All subagents on the lightweight model, as you asked; the final whole-branch review was split into three focused reviews (security, session correctness, UI robustness) instead of one review on a stronger model.
- Your `CLAUDE.md` "no Co-Authored-By" rule overrides the tool's attribution default; `docs/DEVELOPMENT_LOG.md` is treated as the audit file.
- Upstream Zed was merged twice, each time at your request: 2026-11-08/09 (d2a4fb6ded) and 2026-11-16 (430a781076, see DEVELOPMENT_LOG phase 14).

Behaviour
- PostgreSQL 12 or newer is required (refused at connect time).
- Auto-commit stays the default everywhere, production included; manual mode is opt-in per connection.
- Plain EXPLAIN is a read; EXPLAIN ANALYZE is classified as its inner statement. `SELECT … INTO` and row-locking reads (`FOR UPDATE/SHARE`) count as writes (confirmed on production, refused on read-only). A SELECT that calls a function with side effects still counts as a read — a classifier can't see inside functions.
- In manual mode a malformed `COMMIT AND x` gets an implicit BEGIN and then fails, leaving a visible aborted transaction to roll back.
- New connections default to SSL **Prefer** (libpq's default); choosing Disable for a remote host shows a warning. Prefer/Require with an explicit root certificate verify the chain.
- Code files (non-SQL buffers) only run an explicit selection.
- Copy and "Copy as" use what you see (visible, sorted rows); the data editor copies loaded values, not pending edits.
- JSON in the cell viewer is pretty-printed by a token-preserving indenter (exact numbers, original key order), not by re-serialising.
- Duplicate column names in "Copy as JSON" get `_2`, `_3` suffixes.
- Export runs as a user statement on the result's connection; it ends that tab's Load more. SQL INSERT exports use 1,000-row statements. Exports write a temp file and rename it, so a file you chose to overwrite survives a failed export. The old "Save CSV/JSON to Downloads" buttons were removed.
- Column widths: auto-fit capped at 480 px, manual drag at 2,000 px; masked columns fit to the mask (no length leak); toggling masking refits.
- Completion reads the live schema of the file's own bound connection; untitled buffers count as SQL. With several windows, the most recently opened window's panel is used.
- Editor commands run on the focused SQL editor's connection; navigator/panel commands on the navigator's. Ctrl+Space is Zed's completion menu (it includes the SQL suggestions); the old `SqlComplete` picker is palette-only.
- Format SQL formats the selection or current statement and refuses when it would change a literal, `$$` body, quoted identifier, comment or the statement count — so `CREATE FUNCTION` bodies are never auto-formatted.
- Overloaded function names under the cursor (Go to Database Object) open only when unique; otherwise you are pointed to object search.
- Linux/Windows: run statement is Ctrl+Enter in `.sql/.psql/.pgsql` files only; toggling the database panel has no default key there (Ctrl+Shift+D is the debug panel).

## Known limitations and open items

- Cancel is checked against the running statement immediately before the signal is sent, but the PostgreSQL cancel protocol can't name a statement, so a tiny race remains.
- `CREATE/DROP SUBSCRIPTION` are always run outside the implicit transaction in manual mode, even when they create no replication slot (conservative).
- Foreign tables and custom types are not in completion, object search or go-to (the schema tree doesn't load them).
- Very large EXPLAIN plans (1,000+ nodes) render every row (no virtualisation).
- The canonical-path cache for buffers grows by one small entry per opened buffer.
- A connection deleted while it is still connecting can still open its session.
- A table that is dropped while its structure tab is open shows stale data until Refresh.
- Untested by automation (code-reviewed only): the JoinError/panic branch of the connection reset, the quit prompt UI, the scrub-after-migration wiring, the cancel race path, the WAL-checkpoint branch, fetched rows surviving a failed cursor close.
- The TLS test container needs recreating for the new test certificates (`script/pgblade-test-db stop-ssl && script/pgblade-test-db start-ssl`).

## Not done from the spec

- DataGrip parity is the spec's workflow list, not every DataGrip feature: no visual query builder, interactive ER diagram editor (only a generated Mermaid diagram), data compare, or schema diff/migration tooling.
