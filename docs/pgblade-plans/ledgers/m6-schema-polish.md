# SDD ledger — plan: docs/pgblade-plans/m6-schema-polish.md
Spec: docs/pgblade-ide-spec.md (binding). Branch pgblade-ide. Start HEAD 6de72eacdc (M1–M5 complete).

Pre-flight scan:
| Pair / task | Shared file or interface | Finding |
|---|---|---|
| T1/T2/T3/T5 vs T4 | connection_panel.rs, lib.rs, result_panel.rs, session.rs | T4 moves code in every big file → run T4 AFTER T1, T2, T3, T5 (else every later task fights the moves) |
| T1→T2 | lib.rs actions, result_panel.rs | sequential — OK |
| T2→M5 T4 | object search "secondary action → structure" | plan T2 says opened from object search via secondary action; M5 T4 uses secondary for Reveal → ruling below |
| T3 | session.rs + driver.rs + lib.rs | upstream quit hook availability unknown → T3 text allows the workspace close/prepare_to_close path — OK |
| T5 item 1 | introspection 9 queries in one REPEATABLE READ READ ONLY txn | metadata connection only — OK |
| T6 | docs + release clippy | last — OK |
| Spec "rebase on current Zed" | — | plan excludes a second upstream merge |
Rulings:
- Order: T1, T2, T3, T5, T4, T6 — move-only refactor last before docs — cost: none.
- Object search keeps secondary = Reveal (M5); Structure is opened from the navigator context menu and the TableStructure action — cost: one fewer entry point.
- No second upstream merge in M6: the 2026-11-08 merge is recent, and a merge is a large shared-history change the user approved once, not standing — cost: upstream fixes from the last day missing; user can request it.
Task 1: BASE 6de72eacdc, dispatched
Task 1: implementer DONE (3632278cc1)
Task 1: review: CHANGES REQUIRED (per-frame deep clone + reformat; nested-loop hint uses outer side; InitPlan/CTE attribution unverified; parallel scan untested; inclusive buffers; label; docs)
Ruling: self-time rule decided from REAL plans captured from the test DB (CTE, InitPlan, SubPlan, parallel) — evidence over guesswork — cost: fixture maintenance
Ruling: no virtualised plan rendering — plans are small — cost: lag on 1,000+ node plans
Task 1: fix round 1 dispatched
Task 1: fix round 1/5 (b9b705355a: Arc'd explain state, text formatted once, inner-only nested loop, real CTE/InitPlan/SubPlan/parallel fixtures with sum-of-self-times invariant, exclusive buffers, Text label, docs) — controller re-review: APPROVED
Task 1: complete (commits 3632278cc1..b9b705355a)
Task 2: BASE b9b705355a, dispatched
Ruling (T2 dispatch): structure data from a fixed batch of oid-filtered metadata queries (one per section), schema tree only for the table list; TableStructure action opens the view via the focused editor's connection and the go-to resolver — cost if wrong: one extra query batch per open
Task 2: implementer DONE (be25bf93be)
Ruling (T3 prep): quit guard = one awaited call in zed::quit (crates/zed/src/zed.rs ~1757) before prepare_windows_to_quit — on_app_quit cannot cancel — cost: one small edit in the fork's zed crate
Task 2: review: CHANGES REQUIRED (load task detached instead of stored; summarising docs; misplaced doc; self-comparing test; PB unit; view sections)
Ruling: reopening a structure tab focuses without reloading — Refresh rebinds and a dead session shows DISCONNECTED — cost: stale data until Refresh
Task 2: fix round 1 dispatched
Task 2: fix round 1/5 (589f62a0b8: stored load task + abort on drop, docs, real bound assert, PB, kind-filtered sections) — controller re-review: APPROVED
Ruling: aborted structure loads let the server finish the catalog query (tokio-postgres discards the reply; metadata connection stays consistent) — cost: a few ms of server work
Task 2: complete (commits be25bf93be..589f62a0b8)
Task 3: BASE 589f62a0b8, dispatched
Task 3: implementer DONE (4de5be9620 reset, 68f7d25392 quit)
Ruling: a connection closed while idle surfaces as one 'Connection was reset' on the next statement instead of a silent retry — never re-run a statement automatically — cost: user re-runs once
Task 3: review: CHANGES REQUIRED (old client kept alive after reset → server txn/locks linger; apply path doesn't mark broken; second Cmd-Q starts a second prompt; docs)
Ruling: UserConnector keeps the Config (incl. password) for the session's lifetime — required to reconnect; same lifetime as the live connection — cost: password in process memory while connected (already true for the live client)
Ruling: GPUI quit/status-bar tests waived (ConnectionPanel needs StorageManager); covered by pure decision tests + smoke run
Task 3: fix round 1 dispatched
Task 3: fix round 1/5 (5e6a05f74d: lost client dropped at reset, apply path resets, repeated quit guarded, prompt failure logged, docs; rollback tests now expect ConnectionReset for killed connections) — controller re-review: APPROVED
Task 3: complete (commits 4de5be9620..5e6a05f74d)
Task 5: BASE 5e6a05f74d, dispatched
Task 5: implementer DONE (75f477665a, 7249a01fc1, e072071d13, 8a639294ac, 4d77f3a6d3; item 6 no-op; 3b/3c already present)
Ruling: Prefer + explicit root cert verifies the chain (like libpq require+root CA) — user supplied a CA to have it checked — cost: a Prefer connection with a mismatched CA now fails with a clear error
Ruling: schema load retries (bounded) on 'could not open relation with OID' (XX000) — concurrent DDL race in catalog functions — goes into the T5 fix round
Parked: connection deleted mid-connect can still open a session (edge; noted for handoff)
Task 5: review: CHANGES REQUIRED (INCLUDE cols as keys; snapshot not ended on panic/abort; COMMIT/ROLLBACK failure leaves txn; isolation unchecked; form-save connect path unguarded; test hygiene)
Ruling: metadata connection never carries user work → ROLLBACK there is always safe (reviewer's 'don't rollback' rejected)
Task 5: fix round 1 dispatched (incl. bounded XX000 retry)
Task 5: fix round 1/5 (f9ee1f4a65, 6553485da3, ae9e58420f: key-only index cols, snapshot-open flag cleared only on confirmed COMMIT/ROLLBACK + cleanup on next call, isolation check, form-save guard, XX000 bounded retry — flaky suite 12/12) — controller re-review: APPROVED
Task 5: complete (commits 75f477665a..ae9e58420f)
Task 4: started after T1,T2,T3,T5 (ruled order). Over 800 non-test lines: connection_panel 5900, lib 5489, result_panel 2716, session 1087, data_grid 1016, introspection 883. Sequential per crate (shared builds).
Task 4a: pgblade-postgres (session, introspection) dispatched, BASE ae9e58420f
Task 4a: complete (53d575c35d session, 48120e5582 introspection; max 423 non-test lines) — controller verified move-only via line multiset (only rustfmt rewraps differ)
Task 4b: data_grid + result_panel dispatched
Task 4b: complete (b4dcac14e4 data_grid, 2d6fd09f4c result_panel; max 420 non-test lines) — controller verified move-only (diffs = rustfmt rewraps of pub(super) signatures)
Task 4c: connection_panel dispatched
Task 4c: complete (0c61762e64 connection_panel → 18 files, max 706 non-test lines; implementer's character-stream move check: identical except 16 impl-wrapper braces) — accepted
Task 4d: lib.rs dispatched
Task 4d: complete (05a2a4893d lib.rs → 347 + 12 handler modules, max 729; character-stream match + register_actions wrapper)
Task 4: complete — no file in database_panel/pgblade-core/pgblade-postgres exceeds 800 non-test lines
Task 6: release clippy started; user guide next
Task 6: release ./script/clippy (database_panel, pgblade-core, pgblade-postgres) clean; full test run 878 passed, 0 failed (462 panel, 288 core, 46 postgres unit, 82 integration)
Final review: 3 focused haiku reviewers dispatched (security, session correctness, UI robustness)
Ruling: final whole-branch review split into 3 focused lightweight reviewers instead of one most-capable reviewer — user mandated lightweight agents; diff vs main includes the upstream merge — cost: cross-cutting issues may be missed
Final review (security): Important: ssh.rs:61 option injection via username/host (no '--', no validation); new-profile SSL default Disable. Minor: Prefer/Require accept any cert (libpq-compatible, document); Debug with plaintext password (LegacyPasswordMigration, LegacyPassword); legacy base64 in SQLite free pages; false select_sql comment; .env read without cap; export overwrite loses original on failure. Clean: all SQL builders, keychain, TLS policy, URL parsing, CSV import.
User guide: committed 337a51f600 (PGBLADE.md, 280 lines)
Final review (UI): Important: shared completion wrapper's inner provider overwritten per editor (pre-existing; breaks LSP delegation); set_active_pane_item still reads editor/buffer synchronously. Minor: 500ms notify loop; UI-thread fs (canonicalize per completion, old Save CSV/JSON write, read_dir, .env read); old Save CSV/JSON hard-codes Downloads + relative fallback; linux/windows keymaps lack database_panel bindings. No Critical; no panics/let_/dropped tasks.
Ruling: remove the old Save CSV/JSON buttons — Export… (save dialog, streaming) supersedes them and the plan forbids hard-coded Downloads
Final review (session): Important: cancel can hit a later statement; non_transactional_command missing DISCARD ALL / PREPARED / SUBSCRIPTION / ALTER SYSTEM; failed ROLLBACK leaves orphan txn with stale flags. Minor: stale-client reset race; cancel over NoTls with TLS; strict CLOSE failure drops fetched rows; set_auto_commit ordering.
Ruling: REJECTED 'BEGIN in aborted txn clears flag' — PG rejects BEGIN with 25P02 there; flags already correct otherwise
Final fixes: consolidated into .superpowers/sdd/m6-schema-polish/final-fixes.md (Part A core/postgres, Part B panel); Part A dispatched, Part B after A (shared builds)
Automated security review (A2 commit): erase skipped if secure_delete pragma fails; old copies may survive in free pages/journal → follow-up sent to the Part A agent (best-effort pragma, always erase, WAL checkpoint + VACUUM after migration, file-level test)
Automated security review #2: scrub_legacy_copies not wired in production (only tests) → added to Part B (B9); Ruling: secure_delete pragma stays best-effort (erasing without it beats skipping the erase) — the automated suggestion to make it mandatory again is rejected
Part A: complete (57af5b5c5e..7ab927d788; A7 untested — CLOSE failure not injectable; A8 why-comment accepted). Controller fix: key paths with spaces allowed (own argv entry, no shell) — committed
Part B: agent hit a network error after B1 (bbd6c87339), B2 (6168191424), B3/B4 (c6bd01e6f5); tree clean; resumed at B5
Part B: B1–B8, B10 by agent (bbd6c87339..579d733140); controller: SQL-scoped ctrl-enter ExecuteQuery on linux/windows (0ecfdc0ee6; ToggleFocus left palette-only there — ctrl-shift-d is the debug panel); B9 scrub wired synchronously after each erase path (ruling: tiny connections DB, storage already sync; ponytail note)
Final: 907 tests passed; smoke ALIVE on 6f6568853a; PGBLADE.md shortcuts/TLS note (4eab511d7c); M6 DEVELOPMENT_LOG entry committed
Re-review of final fixes: 2 Important (ctrl-space SqlComplete overrode ShowCompletions in all editors — pre-existing on macOS too; cancel re-check before spawn) + minors → controller fixed: SqlComplete binding removed (completion menu already includes SQL suggestions), is_running check moved into the spawned cancel future (residual protocol race documented), reset_if_current returns None when already reset and callers keep the accurate inner reset, comment reworded. Accepted as documented: subscription statements classified conservatively; no tests for B9 wiring and the cancel race path. Tests 907 green.
Final smoke (ff4109a724): see smoke.txt; handoff doc committed
M6: COMPLETE
