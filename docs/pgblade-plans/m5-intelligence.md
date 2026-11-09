# M5 — Intelligence

Spec: `docs/pgblade-ide-spec.md` (binding, workflows 7 and 8). Branch `pgblade-ide`. Builds on M1–M4 (statement splitter, schema tree per connection, editor/connection binding, result panel error details, FormatSql).

Outcome: DataGrip-style context-aware completion (aliases, CTEs, qualified names, columns of the tables in scope, functions, keywords), server errors highlighted at the reported position, quick search over all database objects, go-to-DDL from the editor, and every editor-invoked command running on the editor's connection.

Current state (read before planning changes): `database_panel/src/sql_completion_provider.rs` does flat prefix matching over one global item list built from the ACTIVE connection's schema tree (`sql_completion.rs::build_completion_items`); no context, no aliases. `QueryError.position` is filled (`pgblade-postgres/src/error_map.rs`) but only printed as text. `execute_system_query` (lib.rs) runs ~47 editor commands on the navigator's active connection (M2 ruling: deferred to M5).

## Global Constraints

- Same as M1–M4 (`CLAUDE.md` rules; no `unwrap`/`expect`/`let _ =` outside tests; fmt + clippy `--deny warnings` + tests with RED evidence; conventional commits, no `Co-Authored-By`, never push).
- Analysis is pure, synchronous and bounded: it works on the statement at the cursor (`sql_split::statement_at`) and never on the whole buffer; no database round-trip per keystroke (the loaded schema tree is the only source).
- Never complete inside string literals, dollar-quoted bodies, quoted identifiers being typed with an unclosed quote, or comments.
- Inserted identifiers are quoted only when needed (not a simple lowercase identifier, or a reserved keyword) with the shared quoting helper.
- Positions from the server are 1-based CHARACTER offsets into the text that was sent; convert to byte offsets with char iteration (multi-byte safe).
- No new dependencies unless no workspace crate covers it (`fuzzy` and `picker` are available).

---

### Task 1: Context-aware completion engine (pure)

Files: new `crates/pgblade-core/src/completion.rs` (+ `lib.rs` registration).

1. API: `complete(source: &str, offset: usize, schema: &SchemaTree) -> CompletionResult { replace_start: usize, items: Vec<CompletionCandidate> }`, `CompletionCandidate { label, insert_text, kind, detail }`, `kind ∈ Keyword, Schema, Table, View, MaterializedView, ForeignTable, Column, Function, Sequence, Type, Alias, Cte`. Also export `scope_at(source, offset) -> Scope { relations: Vec<RelationRef { schema: Option<String>, name, alias: Option<String>, is_cte: bool }> , ctes: Vec<String> }` (reused by Task 5).
2. Lexing reuses the splitter's rules (strings, E-strings, dollar quotes, comments, quoted identifiers); if the offset is inside one of those, return no items.
3. Scope: FROM / JOIN / UPDATE / INSERT INTO / DELETE FROM / USING items of the CURRENT statement, including items after the cursor (`SELECT u.| FROM users u`); optional `AS`; quoted and schema-qualified names; comma joins; `WITH` CTE names (columns from an explicit column list only); FROM subqueries contribute only their alias. Unqualified relation lookup: `public` first, then other schemas alphabetically; `pg_catalog` objects only when qualified.
4. Contexts: after `FROM|JOIN|UPDATE|INTO|TABLE|USING` → schemas, relations, CTEs; after `<qualifier>.` → if qualifier is an alias/relation in scope → its columns; if it is a schema → its relations, functions, sequences, types; elsewhere (SELECT list, WHERE, ON, GROUP BY, ORDER BY, HAVING, SET, RETURNING) → columns of in-scope relations (detail names the relation; columns present in several relations listed once per relation), aliases, functions, keywords. Statement start → keywords.
5. Matching: case-insensitive; prefix matches rank before substring matches; then by kind priority for the context; at most 100 items. Typing a qualifier with an unknown name returns no items (never all columns of everything).
6. Unit tests: `SELECT u.| FROM users u`; `JOIN orders o ON o.|`; `FROM sales.|`; CTE `WITH recent AS (…) SELECT * FROM rec|`; quoted `"MixedCase"` table and column insertion quoting; cursor inside `'…'`, `$$…$$`, `-- comment`; `UPDATE users SET na|`; `INSERT INTO us|`; `DELETE FROM users WHERE i|`; subquery alias; unknown qualifier → empty; multi-statement buffer uses only the current statement; multi-byte text before the cursor.

Commit: `feat: context-aware SQL completion engine`.

---

### Task 2: Completion provider wiring

Files: `crates/database_panel/src/{sql_completion_provider.rs,sql_completion.rs,lib.rs,connection_panel.rs,editor_binding.rs}`.

1. The provider asks the engine (Task 1) with the buffer text, cursor offset and the schema tree of the EDITOR's resolved connection (editor binding; fall back to the active connection only when the editor has no binding — same rule as running a statement). No global item list; remove `build_completion_items`'s flat keyword/table list (or reduce it to what the engine uses).
2. Completions replace `replace_start..cursor`; trigger on `.` and on word characters; the inner (LSP) provider is still merged for non-SQL files.
3. Schema reloads (create/drop, Refresh) are picked up on the next keystroke (read the current tree, no cached copy).
4. gpui tests with fake sessions: editor bound to connection B gets B's columns after `b.`; alias completion end-to-end; no completions inside a string.

Commit: `feat: complete columns, aliases and objects from the editor's connection`.

---

### Task 3: Error position highlighting

Files: `crates/database_panel/src/{lib.rs,result_panel.rs}` (+ a small pure helper module if lib.rs would grow: `sql_error_position.rs`).

1. Pure `error_range(statement_text: &str, position: u32) -> Option<Range<usize>>`: 1-based char position → byte range covering the token at that position (until whitespace/punctuation, at least one char); out-of-range → None. Tests with multi-byte text, position at end, position 1.
2. When a statement run from an editor fails with `position: Some(p)`, highlight that range in the editor (offset = start of the executed text in the buffer: statement start, or selection start) with the theme's error highlight; clear it on the next buffer edit or the next run. Script runs highlight the failing statement's position. `Internal` positions (inside function bodies) are not highlighted.
3. The result panel error view gets a "Go to error" button that focuses the editor and selects the range (only while the editor and buffer version still match; otherwise hidden).
4. gpui test: a failing statement with a position highlights the expected range; editing clears it.

Commit: `feat: highlight server errors at the reported position`.

---

### Task 4: Database object search

Files: new `crates/database_panel/src/object_search.rs`, `lib.rs`, `connection_panel.rs` (reveal hook only).

1. Action `SearchDatabaseObjects` (command palette; keybinding only if a free one exists in the default keymaps — otherwise palette only) opens a picker (`picker` crate, `fuzzy` matching) over all objects of all CONNECTED connections' schema trees: tables, views, materialized views, foreign tables, functions, sequences, types; rows show `schema.name`, kind, connection name.
2. Confirm: tables/views/matviews → open the data editor tab on that connection; functions → show source; others → show DDL. Secondary confirm (`menu::SecondaryConfirm`) → reveal in the navigator (expand and select the node).
3. Tests: pure candidate building (kinds, connection names, ordering) and a gpui test confirming a table under connection B opens B's data editor.

Commit: `feat: search database objects across connections`.

---

### Task 5: Go to DDL and editor command routing

Files: `crates/database_panel/src/lib.rs` (+ `connection_panel.rs` DDL generation reuse).

1. Make the navigator's `show_ddl` take the node's connection id (today it reads `active_schema_tree()`). Action `GoToDatabaseObject` (SQL editor context menu + palette; do not override Zed's LSP go-to-definition bindings): resolves the identifier under the cursor with `completion::scope_at` (alias → relation; `schema.name`; bare name via the same lookup order as completion; column → its relation) on the editor's connection and opens the same DDL / source view the navigator shows. Unresolvable → a clear message, nothing opened.
2. Every editor-invoked command that today calls `execute_system_query` with the navigator's active connection resolves the editor's connection via `resolve_editor_target` instead (keep the navigator connection only for navigator-invoked actions). Tab labels keep naming the connection.
3. Tests: resolution pure tests (alias, schema-qualified, CTE → message, unknown → None); a gpui test that an editor bound to B runs an editor command on B's session.

Commit: `feat: go to object DDL and run editor commands on the editor's connection`.

---

### Task 6: Formatting safety

Files: `crates/database_panel/src/lib.rs` (FormatSql) + tests.

1. FormatSql formats the selection or the statement at the cursor (not the whole file unless the file is a single statement); it must never change semantics: dollar-quoted bodies, string/E-string literals, quoted identifiers and comments survive byte-for-byte (verify by re-splitting and comparing the protected tokens; if any differs, refuse with "Formatting would change this statement" and leave the buffer untouched).
2. Tests: `$$` function body, `E'\n'`, `"MixedCase"`, `-- comment`, `/* nested /* */ */`.

Commit: `fix: format SQL without changing literals, bodies or comments`.
