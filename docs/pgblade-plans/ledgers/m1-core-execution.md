# SDD ledger — plan: docs/pgblade-plans/m1-core-execution.md

Spec: docs/pgblade-ide-spec.md (reachable, binding)
Branch: pgblade-ide (from development, from main ac36c70d35). Start of M1 tasks: d5ebda37c0.

## Setup rulings
- Ruling: no git worktree; work on branch `pgblade-ide` in the main checkout — a fresh worktree would force a full rebuild of Zed (~66 GB target dir) — cost if wrong: none functional, only isolation.
- Ruling: per-task verification uses `cargo clippy -p <crates> --all-targets -- --deny warnings` (debug) instead of `./script/clippy` (release, --all-features, full release rebuild of Zed deps); run `./script/clippy -p database_panel` once at milestone end — cost if wrong: a release-only lint could slip until milestone end.
- Ruling: user's CLAUDE.md "no Co-Authored-By lines" overrides the harness attribution reminder — cost if wrong: commits lack attribution trailer, trivially amendable.
- Ruling: `docs/DEVELOPMENT_LOG.md` is the "audit file" (none named AUDIT exists) — updated per milestone.
- Ruling: user asked for "lightweight subagents" — implementers/reviewers on sonnet, mechanical tasks on haiku; final whole-branch review on sonnet as well (user instruction outranks skill default of most-capable) — cost if wrong: weaker final review.
- Ruling: learning-mode "ask the user to write code" is suspended for this autonomous overnight run (user explicitly asked to be left out until done); `safety.rs` policy is flagged in the handoff for the user to tune.

## Pre-flight conflict scan
| Pair / task | Produces vs consumes | Finding |
|---|---|---|
| T1 ↔ T2/T4 | T1 fixes integration.rs compile; T2/T4 add tests to same file | Sequential order, no conflict |
| T2 ↔ T8 | T2 adds CellValue variants (Numeric/Interval/Unsupported); T8 sorts/literals for them | Consistent: T8 lists Numeric & Unsupported handling |
| T3 ↔ T4 | T3 `leading_keyword`; T4 uses it for tx tracking & cursor eligibility | Interface exact in T3 |
| T3 ↔ T6 | T3 `split_statements`/`statement_at`; T6 `statements_to_run` | Consistent |
| T4 ↔ T5 | T4 `execute_user/fetch_more/cancel/ExecutionOutcome`; T5 consumes | Consistent |
| T4 ↔ T9 | T4 `ping/is_closed`; T9 consumes | Consistent |
| T5 ↔ T6 | T5 `run_statements`; T6 calls it | Consistent |
| T5 ↔ T9 | both reroute canned queries | Ruled in plan text: T5 = lib.rs canned queries, T9 = connection_panel actions |
| T6 ↔ T7 | both edit lib.rs entry points | T7 wraps T6's actions via `run_with_confirmation`; sequential |
| T7 ↔ T9 | table actions confirmation | Ruled in plan text: T7 provides helper, T9 wires table actions |
| T5 ↔ T8 | both edit result_panel.rs (paging vs grid) | Sequential; T8 after T5 |
| Each task self-consistency | tests vs specified code, files created vs touched | T1–T9 checked: tests reference only APIs the same or earlier tasks define |

## Tasks
- Ruling: pipeline — dispatch Task N+1's implementer while Task N's review runs when the overlap is small; a fix round for N is then applied on top of N+1's commits — cost if wrong: a merge-style conflict in a shared file, resolved by the fixer.
Task 1: implemented dd6b901e7c (base d5ebda37c0); review dispatched
Task 2: dispatched (base dd6b901e7c), sonnet
Task 1: ⚠️ panic branch unexercised — Ruling: accepted; 6-line branch read in review, verified by inspection — cost if wrong: CI with DB down could skip instead of fail
Task 1: minor (deferred): tokio rt-multi-thread/time should move to [dev-dependencies]; local var shadows fn name `require_test_db`; double space in panic message
Task 1: complete (commits d5ebda37c0..dd6b901e7c, review clean)
Task 2: implemented c8fd9e3810 (base dd6b901e7c), DONE_WITH_CONCERNS: hand-written decoders, multirange Unsupported; pre-existing clippy errors in database_panel (lib.rs 3004/3257/3336/4135, database_status.rs 101, result_panel.rs 360); review dispatched
Task 3: dispatched (base c8fd9e3810), sonnet
Task 2: minor (deferred): BC timestamp suffix placement (row_convert.rs:473-481,537-550); i64::MIN interval wrap (592); array header dims/len unvalidated → alloc abort on malformed input (643,662-675; cap dims ≤ 6, validate count vs raw.len()); "char"/xid/regclass/regtype/pg_lsn/bit render Unsupported (276-279); float4 widened shows 0.10000000149011612 (252); test gaps timetz/BC/ranges/citext/domains/IPv6
Task 2: minor → carried to Task 8: Unsupported literal `NULL /* type */` must not be used in WHERE equality (result_panel.rs ~894 / 640-650)
Task 2: complete (commits dd6b901e7c..c8fd9e3810, review clean)
Security review (automated, after c8fd9e3810): [HIGH] `NULL /* {type_name} */` interpolates server type names into generated SQL; [MEDIUM] unbounded array header allocation.
- Ruling: valid — plan amended: Task 8 now emits bare NULL for Unsupported, escapes array elements, skips Unsupported/Json/Bytes in WHERE, adds injection round-trip test; Task 4 gains step 0 (array dims ≤ 6, element count vs bytes) as its own fix commit — cost if wrong: none (strictly safer)
Task 3: implemented 645e32e172 (base 4694a19a96); concerns: single blank line resolves to neighbour, leading comments kept in range; review dispatched
Task 4: dispatched (base 645e32e172), sonnet
Task 3: review — 1 Important (plan conflict): brief rule 2/3 text ("gap contains no blank line") vs brief test example "blank line between two statements → None".
- Ruling: rule text wins — a caret on the single empty line directly below a statement runs that statement (matches the "type, Enter, Cmd+Enter" habit); None only when a full blank line separates the caret from both neighbours; brief's test example was imprecise — cost if wrong: Cmd+Enter on an empty line re-runs the statement above instead of doing nothing (writes still pass the safety confirmation).
Task 3: minor (deferred → M1 cleanup task): same-line trailing comment after `;` belongs to next statement (`select 1; -- c` caret in comment runs stmt 2); misleading test comment at sql_split.rs:538-544; missing tests (whole-word backend/cases in ATOMIC, non-ASCII in E-string, mid-char offset); NBSP-only statement yields empty span (add range.is_empty filter)
Task 3: complete (commits 4694a19a96..645e32e172, 0 open after ruling)
- Ruling: deferred minors that affect users are batched into a final "M1 cleanup" task instead of being dropped — cost if wrong: one extra task
- Ruling (user, mid-run): "use lightweight token saving agents for everything" — all implementers/reviewers on haiku from now on, escalate to sonnet only on BLOCKED or fix round ≥ 4; token-budget sections added to both rules files. Task 4 (already on sonnet) left running.
- Ruling: user approved merging upstream Zed now. Merge upstream/main (d2a4fb6ded, toolchain 1.95 → 1.98.1) directly into pgblade-ide after Task 4 + its review complete (no branch switching, no double porting); development receives it when pgblade-ide lands — cost if wrong: development lags upstream until then.
Task 4: implemented 34088f94fa..81e2acebf9 (base 645e32e172), DONE_WITH_CONCERNS: read-only applied to both connections (UI still uses metadata execute until T5); metadata execute no longer cancellable; WITH-with-DML unparseable in sqlparser 0.55 → streamed path; tokio sync feature added; review dispatched (haiku)
Task 4: review (haiku) — 2 Important: (1) DECLARE sent via batch_execute (simple protocol) → stacked `SELECT 1; COMMIT` executes and bypasses tx tracking; (2) dropped future mid-protocol can leak cursor / leave an unowned open transaction.
- Ruling for (2): fix structurally — run each user-connection operation (execute_user, fetch_more, close_cursor) in a task spawned on the session's tokio runtime so dropping the caller's future cannot interrupt the protocol sequence (instead of the reviewer's savepoint suggestion) — cost if wrong: one extra task spawn per statement (negligible).
Task 4: minor (deferred): data-modifying-CTE eligibility branch untested (sqlparser 0.55 can't parse them); doc comments restating code at session.rs:792-796, 889; exhaustion path discards rows on strict CLOSE error (235)
Task 4: fix round 1 pending — waits for upstream merge to finish (shared working tree)
Merge: BLOCKED — upstream gpui_apple build script needs Xcode 26 "Metal Toolchain" component (`xcodebuild -downloadComponent MetalToolchain`, system download → needs user). Conflict resolutions saved to scratchpad/merge-resolution/ (Cargo.toml, Cargo.lock, crates/zed/{Cargo.toml,src/main.rs,src/zed.rs}, crates/editor/src/editor.rs, assets/keymaps/default-macos.json; dropped csv_preview/git_graph/tokio-socks lines removed upstream). Merge aborted to unblock M1; redo after toolchain install by re-merging and copying saved files.
- Ruling: abort the staged merge rather than leave the shared tree half-merged overnight — cost if wrong: re-running `git merge` + copying 7 saved files (minutes).
Task 4: fix round 1 dispatched to original implementer (base 81e2acebf9)
Task 4: fix round 1 committed 9514e6415c (client-side multi-statement rejection added; Arc<UserConnection> + spawned ops); re-review dispatched (haiku)
Task 5: dispatched (base 9514e6415c), haiku
Task 4: fix round 1/5 (2 addressed, 0 open; commits 81e2acebf9..9514e6415c)
Task 4: minor (deferred → M1 cleanup): splitter splits on `;` inside parentheses (CREATE RULE ... DO ALSO (a; b)) — track paren depth; drop-future test doesn't prove the spawn fix; error text could add "run them one at a time"
Task 4: complete (commits 645e32e172..9514e6415c, review clean after round 1)
Merge: user installed Metal Toolchain 17F109; merge redo queued after Task 5 implementer finishes (shared tree)
Task 5: implemented 5debc71bfb (base 9514e6415c), DONE_WITH_CONCERNS: #[cfg(test)] inline-await branch in run_on_runtime; no Cancel for metadata runs; execute_explain still on metadata connection; 5 pre-existing clippy lints (database_status.rs:101, lib.rs:3019,3272,3351,4150)
- Ruling: EXPLAIN ANALYZE executes the statement, so it must run on the user connection with the safety check — added to Task 6 (resolution) / Task 7 (confirmation) dispatch context — cost if wrong: none
- Ruling: pre-existing clippy lints get fixed by the merge (new toolchain lints) or the M1 cleanup task
Task 5: review dispatched (haiku) in parallel with merge redo (haiku)
Task 5: review (haiku) — 4 Important: (1) Cancel lost between script statements (no cancel_requested flag); (2) execute_explain runs user SQL on metadata connection; (3) orphaned user cursor when owner tab closes / load-more cancelled or failed / refresh/drain error paths — idle-in-transaction; (4) render clones ResultState per frame + load_more clones grid (now up to 1M rows).
- Ruling: (2) fixed in Task 5's fix round (supersedes my earlier ruling to defer to Task 6/7); Task 7 still adds confirmation for EXPLAIN ANALYZE of writes.
- Ruling: (4) is Task 8's scope (grid perf) — carried into Task 8 dispatch: rows behind Arc, no per-frame ResultState clone, load_more appends without cloning the grid — cost if wrong: perf issue persists until Task 8 (hours).
Task 5: minor (deferred): Output tab duplicated per run (should refresh); MAX_GRID_ROWS overshoot ≤4,999 in drain_cursor and no cap in load_more; finish_load_all drops drained rows on non-cancel error; tests missing close-mid-query/Busy/Cancel; `let _ = runtime;` in cfg(test) run_on_runtime; execute_explain/show_results bypass single-operation gate
Task 5: fix round 1 pending — waits for merge (shared tree)
Merge: complete — 45166a9aad (merge) + 44decffa08 (Rust 1.98 clippy) ; 0 commits behind upstream. Controller smoke launch found startup panic (duplicate panel activation priority vs GitPanel/CollabPanel) → fixed by controller (2-line) in next commit; app stays up after fix.
- Ruling: never take full-screen screenshots for UI checks (privacy: captures user's other apps); use process/log checks or window-scoped capture only.
Task 5: fix round 1 dispatched to original implementer (base 76af12ced8; findings 1-3; #4 → Task 8)
Task 5: fix round 1 committed 30793e17f6; re-review dispatched (haiku)
Task 6: dispatched (base 30793e17f6), haiku
Task 5: fix round 1/5 (2 addressed, 1 partially + new Important: finish_refresh calls end_operation (spawns close_cursor) before setting cursor_owner → refreshed cursor closed, Load more after refresh breaks; fake fetch_more always has_more=false; commits 76af12ced8..30793e17f6)
- Ruling: round 2 fix = set ownership before end_operation (refresh + load_more + explain no-close) and extend the fake session to page (has_more=true) with a refresh→load_more test; keep spawn-and-forget close (queued on the session mutex before any human-initiated statement) — cost if wrong: rare closed-cursor on a new tab, recoverable by re-run.
Task 5: fix round 2 deferred until Task 6 implementer finishes (both touch database_panel; concurrent builds would break)
Task 6: implemented bba9198965 (base 30793e17f6), DONE_WITH_CONCERNS: get_sql_from_editor (still mangling) left for ~30 other actions; ExecuteScript = ctrl-cmd-enter; newest selection only; review dispatched (haiku)
Task 5: fix round 2 dispatched (base bba9198965)
Task 6: review (haiku) — 2 Important: (1) get_sql_from_editor still mangles SQL buffers; analyze_query_performance executes the altered text (also explain-AI, lint, bookmark consumers); (2) non-SQL buffer without selection: statement_at splits raw Python/JS source → garbage statement.
- Ruling (2): in non-SQL buffers require a selection — with no selection show "Select the SQL to run (non-SQL file)" instead of guessing; language-aware string-literal detection is out of M1 scope — cost if wrong: one extra selection step in .py/.js files.
- Ruling (1): get_sql_from_editor must gate all rewriting on is_sql_buffer (same rule as statements_to_run); executing consumers use the unaltered text.
Task 6: minor (deferred): multibuffer treated as non-SQL (857); Script-mode cleanup over whole non-SQL file (789-805); doc comments restating code (RunMode, statements_to_run, is_sql_buffer, statement_source_from_editor); only newest selection used
Task 6: fix round 1 waits for Task 5 fix round 2 (same crate)
Task 5: fix round 2 committed 1617f30682 (cursor_open flag; ownership set before end_operation); re-review dispatched
Task 6: fix round 1 dispatched (base 1617f30682)
Security review (automated, after bba9198965): [HIGH] parser differential — non-SQL buffers are unescaped (\n, concatenation) then re-split, so Script mode over a whole .py/.js file can execute statements the user never saw as SQL.
- Ruling: (a) already covered by in-flight Task 6 fix round 1 (non-SQL buffers require an explicit selection in BOTH Current and Script modes); (b) added to Task 7 scope: statements derived from a non-SQL buffer that yield >1 statement always go through the confirmation prompt listing every statement — cost if wrong: one extra prompt when running multi-statement SQL from code files.
Task 6: fix round 1 committed d6aed269a0; re-review dispatched
Task 7: dispatched (base d6aed269a0), haiku, with security addendum (non-SQL multi-statement always confirm; EXPLAIN ANALYZE of writes confirm)
Task 5: fix round 2/5 (1 addressed, 1 new open — begin_statement clears cursor_open before cancel check → cancel after a has_more statement leaves cursor + own tx open until next statement; EXPLAIN no-close test missing; commits bba9198965..1617f30682)
Task 5: minor (deferred): finish_explain ignores has_more; wrong comment at result_panel.rs:743
Task 5: fix round 3 queued after Task 7 implementer (same crate)
Task 6: fix round 1/5 (2 addressed, 0 open; commits 1617f30682..d6aed269a0)
Task 6: complete (commits 30793e17f6..d6aed269a0, review clean after round 1)
- Ruling: Analyze Query Performance executes user SQL 3× on the metadata connection (pre-existing) and on non-SQL buffers without selection sends the whole file — added to Task 9 scope: run it on the user connection, refuse anything not classified Read ("Performance analysis only runs read-only queries"), require a selection in non-SQL buffers (same rule as run commands); explain-AI/lint/bookmark (non-executing) keep current behaviour — cost if wrong: users can't benchmark writes (intentional).
Task 7: implemented 72b570ad85 (base d6aed269a0), DONE_WITH_CONCERNS: prompt untested manually; run_with_confirmation takes continuation closure; pgblade-core standalone test build broken (serde derive feature) → cleanup; review dispatched
Task 5: fix round 3 dispatched (base 72b570ad85)
Task 5: fix round 3 committed dff6a8d673; re-review dispatched
Task 8: dispatched (base dff6a8d673), haiku, with Task 5 finding #4 addendum
Task 5: fix round 3/5 (3 addressed, 0 open; commits 72b570ad85..dff6a8d673)
Task 5: minor (deferred → M1 cleanup): tests.rs:576/608 assert close count right after idle while close is spawned detached — use wait_until(closes()==1) to avoid flakiness
Task 5: complete (commits 9514e6415c..dff6a8d673 incl. merge, review clean after round 3)
Task 7: review (haiku) — 3 Critical: CTE-wrapped INSERT/UPDATE (Query with SetExpr::Insert/Update) classified Read → no prompt on prod; EXPLAIN ANALYZE <write> classified Read and not unbounded-checked → runs unprompted; ImportCsvExecute (lib.rs:2737) bypasses confirmation. 2 Important: unparseable fallback only for WITH-prefixed text; non-SQL multi-statement reason replaced by risk reason.
- Ruling (non-SQL reason): when both apply, reason = "Running multiple statements extracted from a non-SQL file — <risk reason>" — cost if wrong: wording only.
- Ruling: plain EXPLAIN (no ANALYZE) stays Read; EXPLAIN ANALYZE classifies as its inner statement.
Task 7: fix round 1 queued until Task 8 implementer finishes (pgblade-core + database_panel rebuild collision)
Task 8: implemented c570b31a73 (base dff6a8d673), DONE_WITH_CONCERNS: exports use visible rows; text literal escapes quotes only (scs=off unsafe); json via ::jsonb; review dispatched
- Ruling: exports/copies use the visible (filtered+sorted) rows — matches 'export what I see' — cost if wrong: user must clear filter to export all.
Task 7: fix round 1 dispatched (base c570b31a73)
Task 7: fix round 1 committed 18a920f653; re-review dispatched
Task 8: review (haiku) — 1 Critical: quote_text doubles only `'` → breakout under standard_conforming_strings=off (Text/Json/Array; bytea corrupted). 2 Important: comparator non-transitive for mixed Integer/Numeric (sort_by may panic); UPDATE SET writes NULL over Unsupported columns.
- Ruling (comparator): numeric sort key = lexicographic (f64 value, variant rank, exact within-variant compare) — a total order — rather than decimal-string arithmetic — cost if wrong: ties beyond f64 precision across variants order by variant (cosmetic).
Task 8: minor (deferred): WHERE skipping Json/Bytes may widen DELETE (mitigated by review tab); selected_row is a visible position, not identity; tests for Numeric ordering / SET with Unsupported / edit_selected_row itself; ColumnMeta cloned per frame (metadata only)
Task 8: fix round 1 dispatched (base 18a920f653)
Task 7: fix round 1/5 (4 addressed, 1 open: unparseable fallback disabled by ANY WHERE token — e.g. `WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d WHERE x = 1` runs unprompted on dev; commits c570b31a73..18a920f653)
- Ruling (round 2): unparseable text containing an UPDATE or DELETE token → treat as unbounded (prompt), except the token sequences ON DELETE / ON UPDATE / FOR UPDATE / FOR NO KEY UPDATE — conservative false positives over bypass — cost if wrong: extra prompt on rare unparseable statements.
Task 7: minor (deferred): `EXPLAIN (ANALYZE false) DELETE` treated as analyze (over-prompts, safe)
Task 7: fix round 2 queued after Task 8 fix round 1 (pgblade-core rebuild collision)
Task 8: fix round 1 committed fd622c47ba; re-review dispatched
Task 7: fix round 2 dispatched (base fd622c47ba)
Task 7: fix round 2 committed 255dd69853; re-review dispatched
Task 9: dispatched (base 255dd69853), haiku, + Analyze-performance addendum
Task 8: fix round 1/5 (2 addressed, 1 contested; commits 18a920f653..fd622c47ba)
- Ruling: Decimal-vs-Decimal ties beyond f64 precision fall back to text order — matches my round-1 ruling text ("existing Numeric/Float ordering within its own variant"); order is total (no panic); only affects values with >15 significant digits that tie in f64 — cost if wrong: such huge decimals sort lexicographically among themselves.
Task 8: minor (deferred → M1 cleanup): exact decimal tie-break for Decimal-vs-Decimal + test (99999999999999999.9 vs 100000000000000000.5); Numeric "-0" before Integer 0
Task 8: complete (commits dff6a8d673..fd622c47ba, 1 ruling)
Task 7: fix round 2/5 (1 addressed; commits fd622c47ba..255dd69853)
- Ruling: missing safety-level test for unparseable `UPDATE … WHERE … garbage(` is covered at classifier level (confirmation_needed calls is_unbounded_write directly) — deferred to cleanup — cost if wrong: none functional.
Task 7: minor (deferred → M1 cleanup): safety-level test for unparseable UPDATE…WHERE garbage(
Task 7: complete (commits d6aed269a0..255dd69853, review clean after round 2)
- Ruling: deferred minors that affect users or correctness batched into Task 10 (core/driver) and Task 11 (database_panel) briefs in the workspace; cosmetic ones (exact decimal tie-break beyond f64, EXPLAIN (ANALYZE false), WHERE widening via Json/Bytes skip, selected_row identity) stay deferred to the final review — cost if wrong: those cosmetic edges remain.
Task 9: implemented 5433fc9ac8 (base 255dd69853), DONE_WITH_CONCERNS: COUNT on metadata may delay ping; ANALYZE/REFRESH only prompt on prod; EXPLAIN-compare runs user SQL on metadata.
- Ruling: COUNT stays on metadata (ping only fails on connection errors, so a slow count delays but never disconnects) — cost if wrong: schema refresh waits behind a slow count.
- Ruling: TRUNCATE always confirms on every environment (added to Task 10 item 5); VACUUM/ANALYZE/REFRESH prompt only on production (non-destructive).
- Ruling: audit of lib.rs actions sending user SQL to metadata execute added to Task 11 item 7 (EXPLAIN without ANALYZE may stay on metadata).
Task 9: review dispatched (haiku); Task 10 dispatched (base 5433fc9ac8, haiku)
Task 9: review (haiku) — Important: (1a) QueryError::Cancelled (57014, statement timeout) from ping marks connection lost; (1c) health loop leaks on reconnect within a tick (two loops); (4a) Analyze perf execute_user closes a result tab's open cursor; (4b) no busy guard for Analyze perf. Should: (1b) ping has no timeout (dead TCP never detected); (3) editor-inserted generators still format raw identifiers (connection_panel.rs:884, 918, 937, 958, 1332-1406).
- Ruling (1b): 10 s ping timeout; two consecutive timeouts → Lost; one → logged — cost if wrong: dead connection noticed after ~60-80 s.
- Ruling (3): fix all generator identifier quoting now (generated SQL gets executed by users) — cost: none.
- Ruling (4a/4b): Analyze perf refuses with "Finish or close the current result before analyzing performance" when the result panel has an active operation or owns an open cursor (pub(crate) accessor on ResultPanel) — cost if wrong: user closes a tab first.
- Ruling (1d): extract pure classify_ping(result, is_closed, consecutive_timeouts) with unit tests.
Task 9: minor (deferred): volatile functions in a Read SELECT (nextval, pg_terminate_backend) run 3× in Analyze perf
Task 9: fix round 1 queued until Task 10 implementer finishes (pgblade-core rebuild collision)
Task 10: implemented 30594ca39d..8d3874a1f4 (base 5433fc9ac8), DONE_WITH_CONCERNS: unbalanced ( merges following statements; TRUNCATE reason hides unbounded statements; pg_lsn unpadded.
- Ruling: paren-depth `;` suppression only for statements whose leading keyword is CREATE (CREATE RULE multi-action); all others split at every `;` — cost if wrong: an exotic non-CREATE statement with `;` inside parens splits (none known in PG).
- Ruling: mixed TRUNCATE + unbounded batch lists the union of offending statements with both reasons; unpadded pg_lsn matches psql — keep.
Task 10: concern fixes sent to implementer before review
Task 10: concern fixes committed f935679897; review dispatched (haiku)
Task 9: fix round 1 dispatched (base f935679897)
Task 10: review (haiku) — 1 Important: production batch with TRUNCATE (or unbounded) returns early → INSERTs and the production reason are hidden; need union of offending statements + joined reasons across ALL rules.
Task 10: minor (deferred): float4_as_f64 dead Result path; "char" non-UTF-8 byte fails the cell (use lossy) — include lossy "char" in fix round; unbalanced ( inside CREATE still swallows (accepted per ruling)
Task 10: fix round 1 queued until Task 9 fix round finishes (pgblade-core rebuild collision)
Task 9: fix round 1 committed 4ef17c93a6, a3fa7f6e7d; re-review dispatched
Task 9: minor (deferred): analyze can collide with a user statement started mid-analysis (guard only at start)
Task 10: fix round 1 dispatched (base a3fa7f6e7d)
Task 10: fix round 1 committed 8aaad59862; re-review dispatched
Task 9: fix round 1/5 (1a-1d addressed; 3 and 4 partial; commits f935679897..a3fa7f6e7d)
- Ruling: remaining items carried (not parked) into Task 11 as items 8–10, since Task 11's implementer is already editing lib.rs/result_panel.rs: (8) analysis registers as a ResultPanel operation (bidirectional guard); (9) quote identifiers in lib.rs generators (crud, dump_schema, import_csv, select_join) + validate index_type in generate_ddl; (10) misplaced doc comment — cost if wrong: Task 11 grows; reviewed in Task 11's review.
Task 9: complete (commits 255dd69853..a3fa7f6e7d; residuals carried into Task 11 items 8-10)
Task 10: fix round 1/5 (2 addressed, 0 open; commits a3fa7f6e7d..8aaad59862)
- Ruling: a lone TRUNCATE/unbounded DELETE on production now shows both reasons ("…; Writing to a production database") — intended by the union ruling — keep.
Task 10: minor (deferred): no test for non-UTF-8 "char" byte
Task 10: complete (commits 5433fc9ac8..8aaad59862, review clean after round 1)
Task 11: implemented 45a6bb7ff6..ef945fc0e3 (base 8aaad59862), DONE_WITH_CONCERNS: ImportCsvExecute sends multi-statement string to execute_user (broken); more generators raw; escape_sql_string doubles backslashes (changes values under scs=on).
- Ruling: fix all three before review — split CSV statements into run_statements; quote remaining generators; replace escape_sql_string with one shared complete-literal helper (E'' when backslash present) used by result panel and generators.
Task 11: concern fixes committed a3d4650500, a537bc56c5, ac6ad6a607; dotted-selection regression sent back before review
Task 11: dotted-name fix committed e7040e3c5c; review dispatched
Task 11: minor (deferred → M3/M5): table_structure, view_dependencies, column_stats match a dotted selection as one relname
Task 11: review dispatched (haiku); M2 Task 1 started in parallel
Task 11: review (haiku) — 6 Important: (1) analysis start gate checks only operation (not owned cursor) and clears cursor_open without closing; (2) cancel ignored between performance samples; (3) data profile column names/aliases raw (lib.rs:3938,3953); (4) compare_explain runs on multi-excerpt editors; (5) partition_template builds names from raw selection → "public.users_partitioned" in default schema; (6) parsed names may contain \r/\n and land in `--` comments.
Task 11: minor (deferred): misplaced doc comments (csv_insert_statements, apply_row_cap) [include in fix round]; test module import split connection_panel.rs:3281; role names now case-preserving when quoted (report gap); misleading test name load_all_stops_at_row_cap_and_closes_cursor; notice hardcodes MAX_GRID_ROWS; lib.rs growth (~4,800 lines) — split candidates for M6; escape_sql_like assumes scs=on; copy-qualified-name naive split
Task 11: fix round 1 queued until M2 Task 1 finishes (ConnectionProfile field change breaks database_panel builds mid-flight)
Task 11: fix round 1 dispatched (base da17dc5065)
Task 11: fix round 1 committed 0d67d57208; re-review dispatched
Task 11: fix round 1/5 (6 addressed; doc-only leftovers; commits da17dc5065..0d67d57208)
Task 11: minor (deferred → M2 cleanup): doc comment of is_busy_or_owns_cursor sits on cancel_requested (result_panel.rs:400-406); append_to_grid lost a doc sentence; in-flight-cancelled sample reports "failed" not "cancelled"; no tests for data-profile quoting / compare multi-excerpt refusal
Task 11: complete (commits 8aaad59862..0d67d57208, review clean after round 1)
M1: all 11 tasks complete. Final whole-branch review: targeted integration audit (haiku, grep-based) instead of full-diff read (diff includes 3,209-commit upstream merge).
M1 final audit (haiku, at 0d67d57208): MUST-FIX — refresh re-runs DML RETURNING unconfirmed; silent save/credential failures + let _/unwrap/expect/unwrap_or_default masking in connection_panel/storage/ssh; smart_label multibyte panic; completion NBSP panic; missing schema filters (pg_stats, pg_depend, information_schema, pg_views); CSV import naive parse + non-atomic; metadata execute silent 5,000 cap; Analyze repeats side-effect functions unprompted; WHERE drops Json/Bytes. (M10 splitter trailing comment: already fixed in Task 10 1326c5a13f.)
- Ruling: result_panel/lib/completion/session items → new Task 12 (brief in workspace); connection_panel/storage/ssh error-handling items folded into M2 Task 3 (which rewrites that state/flow) — cost if wrong: T3 grows.
- Ruling: CSV → hand-written RFC 4180 parser (no csv crate in lockfile) + one multi-row INSERT (atomic); WHERE → jsonb equality + bytea equality, only Unsupported skipped with a note comment.
Task 12: dispatched (base 78230ea851), haiku
Security review (automated): [MEDIUM] CSV import comment `-- Import N columns: <header list>` — a header with a line break escapes the comment.
- Ruling: sent to Task 12 implementer mid-run: never put untrusted text in `--` comments; drop the column list; test with a newline header; same rule for item 8's note line.
Task 12: implemented d74314c33f..37c299cf6e (base 78230ea851), DONE_WITH_CONCERNS: metadata execute drains full stream for total_rows (equivalent wire cost to before); analysis no longer applies environment write prompt (read-only gate makes it moot).
- Ruling: accept both.
Task 12: review dispatched
Task 12: review (haiku) — 1 Important (plan-mandated): jsonb equality in WHERE is semantic, can match extra rows.
- Ruling: switch to "col"::text = '<displayed text>' (decoded text is Postgres' own output: exact for json, normalized for jsonb) — supersedes my earlier jsonb-equality ruling — cost: none.
Task 12: minors included in fix round: BOM strip, pg_policies schema filter, cap-constant notice, analysis busy re-check after prompt. Deferred: SQL-level integration test for schema filters; refresh of metadata tabs skips classification (all metadata SQL is canned).
Task 12: fix round 1 dispatched (base fef01849eb)
Task 12: fix round 1 committed 4819406b53 (report message lost; verified via git); re-review dispatched
Task 12: fix round 1/5 (5 addressed; commits fef01849eb..4819406b53)
Task 12: minor (deferred): notice renders "5000" not "5,000"
Task 12: complete (commits 78230ea851..4819406b53, review clean after round 1)
M1: COMPLETE (12 tasks). Development log entry added.
