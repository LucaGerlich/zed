# SDD ledger — plan: docs/pgblade-plans/m5-intelligence.md
Spec: docs/pgblade-ide-spec.md (binding). Branch pgblade-ide. Start HEAD 660211ac64 (after M4 + startup-crash fix).

Pre-flight scan:
| Pair / task | Shared file or interface | Finding |
|---|---|---|
| T1→T2 | completion::complete / CompletionResult | T2 consumes T1's API; T2 removes build_completion_items' flat list — OK |
| T1→T5 | completion::scope_at / RelationRef | T5 resolves identifiers with T1's scope; T1 must export scope_at — in T1 text — OK |
| T2/T3/T4/T5 | crates/database_panel/src/lib.rs | all touch lib.rs → sequential (never parallel) |
| T4/T5 | connection_panel.rs | T4 reveal hook, T5 show_ddl(connection_id) — sequential — OK |
| T3 | lib.rs + result_panel.rs | error position needs statement start offset from the run path — T3 text covers it |
| T6 | lib.rs FormatSql | independent of T1–T5 — OK |
| T1 self | tests vs API | tests listed match the contexts defined — OK |
| T2 self | "fall back to active connection only when unbound" | same rule as Run (resolve_editor_target) — OK |
| T5 self | step 1 show_ddl(connection_id) added by controller (navigator audit) | OK |
Scan clean; no rulings needed.
Task 1: BASE 660211ac64, dispatched
Ruling (T1 dispatch): shared pub(crate) lexer in sql_split.rs instead of duplicated lexing; identifier_for_insertion in sql_quote.rs with PG reserved-keyword list; functions insert 'name(' — DRY + correct quoting — cost if wrong: small API rename
Task 1: implementer DONE_WITH_CONCERNS (9e60198a5c; no foreign tables/types in SchemaEntry; region via split_statements+terminator; reserved list misses 'can be function or type' words)
Ruling: insertion quoting also quotes PostgreSQL's 'reserved (can be function or type)' words (left, right, join, is, like, ilike, inner, outer, full, cross, natural, …) — they fail as bare column names — cost: extra quotes on rare names
Ruling: ForeignTable/Type kinds stay unproduced until the schema tree carries them (M6 structure work may add) — cost: none now
Task 1: review: APPROVED with minors (whole-buffer lex per keystroke; candidates formatted before filtering; FROM inside extract/trim/substring; closed-token-touching-cursor blocks; comma-join context; docs)
Ruling: fix all minors + reserved function-like words in one round before wiring (per-keystroke perf matters in the editor) — cost: one round
Task 1: fix round 1 dispatched
Task 1: fix round 1/5 (d387de1e9d) — all 7 items addressed; controller checked window_at
Ruling: per-keystroke statement split stays O(buffer) (one linear byte scan, same as Run's statement_at); only the current statement is lexed/analysed — upgrade to a cached split if typing lag is measured in very large files — cost: possible lag in multi-MB SQL files
Task 1: complete (commits 9e60198a5c..d387de1e9d)
Task 2: BASE d387de1e9d, dispatched
Ruling (T2 dispatch): provider holds WeakEntity<ConnectionPanel> and resolves the requesting BUFFER's connection at completion time (never reads the leased editor); multi-window = last registered panel wins (pre-existing limitation) — cost if wrong: wrong schema in a second window
Task 2: controller review: APPROVED (2534664fb8: buffer-keyed resolution, never reads the leased editor, SQL-only, LSP merged, error logged)
Ruling: untitled language-less buffers count as SQL for completion (same rule as Run) — scratch consoles — cost: SQL suggestions in a plain untitled buffer
Ruling: SqlComplete picker keeps the flat item list — separate explicit action — cost: none
Task 2: complete (commit 2534664fb8)
Task 3: BASE 2534664fb8, dispatched
Ruling (T3 dispatch): QueryError positions normalised in the session to the user's statement (subtract the DECLARE prefix) — single source of truth for every caller — cost if wrong: off-by-prefix highlights
Ruling: statements_to_run returns buffer ranges (None when non-SQL selection text is unquoted) — no highlight when text was altered — cost: no highlight for SQL embedded in code files
Task 3: implementer DONE (aec789112a session positions, 9f418e5b2f highlight); HighlightKey::SqlErrorPosition added to editor (upstream pattern, 1 line)
Task 3: review: CHANGES REQUIRED (EXPLAIN wrappers not rebased; test uses 43 vs 44; previous highlight not dismissed; Option-based integration assert; no go_to_error test; docs)
Task 3: fix round 1 dispatched
Task 3: fix round 1/5 (0c0af40209: EXPLAIN rebase single+compare, shared prefix const, dismiss-before-show, literal 18, go_to_error gpui test, docs) — controller re-review: APPROVED
Task 3: complete (commits aec789112a..0c0af40209)
Task 4: BASE 0c0af40209, dispatched
Ruling (T4 dispatch): sequences' DDL from search only when their connection is active until T5 makes show_ddl per-connection — avoids showing another connection's DDL — cost: a toast in the meantime
Task 4: implementer DONE (7f8b4cf67a); controller fixed keymap conflict (cmd-alt-o == alt-cmd-o OpenRecent in the same Workspace block) → cmd-alt-shift-o (fad227e7aa)
Task 4: review: CHANGES REQUIRED (overloaded functions show the first overload — also pre-existing in the navigator; sequence DDL errors only logged; uncapped empty query; highlight units unverified; docs)
Task 4: fix round 1 dispatched
Task 4: fix round 1/5 (55b4e98ae8: identity-argument overload selection in search + navigator, integration tests with two overloads, toasts on all failure paths, capped empty query, non-ASCII highlight test, docs) — controller re-review: APPROVED (other arguments users are display-only)
Task 4: complete (commits 7f8b4cf67a..55b4e98ae8)
Task 5: BASE 55b4e98ae8, dispatched
Ruling (T5 dispatch): route editor commands centrally in execute_system_query (active editor → resolve_editor_target, else navigator) instead of 47 call sites — one rule, one place — cost if wrong: palette-invoked admin queries follow the focused editor's connection (intended)
Ruling: overloaded function under the cursor opens only when unique; otherwise a message pointing to object search — cost: one extra step for overloaded names
Task 5: implementer DONE (486f2ac937 show_ddl per connection, 7434eb1403 go-to-object + routing)
Ruling: editor routing keyed on editor FOCUS, not active item — center editor stays active while panels are used — cost if wrong: palette commands from an unfocused state use the navigator connection
Task 5: fix round 1 dispatched (before task review)
Task 5: fix round 1/5 (43ab847d0e focus-based routing) — full task review dispatched
Task 5: review: CHANGES REQUIRED (reruns re-check focus → wrong DB; focused non-SQL editor blocks navigator fallback; misleading test names; ASCII folding; alias.unknown_column opens table; docs)
Ruling: gpui 'bound editor runs on B' test waived — ConnectionPanel needs a real StorageManager; the route choice and editor filter are tested purely — cost: integration gap covered by the M5 smoke run
Ruling: cursor on the schema part of a qualified name opens the object (go-to semantics)
Task 5: fix round 2 dispatched
Task 5: fix round 2/5 (b90b89cffc: weak-editor reruns, SQL-only focus filter, ASCII folding, UnknownColumn, simplified routing, docs) — controller re-review: APPROVED
Task 5: complete (commits 486f2ac937..b90b89cffc)
Task 6: BASE b90b89cffc, dispatched
Task 6: controller review: APPROVED (fe93e4627d: selection/statement scope, protected-token + statement-count guard, single edit, toasts; $$ bodies and nested comments refused because sqlformat alters them)
Ruling: statements whose bodies sqlformat would reflow are refused instead of partially formatted — safety over coverage — cost: CREATE FUNCTION is never auto-formatted
Task 6: complete (commit fe93e4627d)
M5: all tasks complete; smoke run next
SMOKE (fe93e4627d, end of M5): ALIVE 40s, first frame, no panic
M5: COMPLETE
