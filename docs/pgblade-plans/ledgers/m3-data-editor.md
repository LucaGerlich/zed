# SDD ledger — plan: docs/pgblade-plans/m3-data-editor.md

Spec: docs/pgblade-ide-spec.md (binding). Builds on M1/M2 (ledgers in sibling dirs). Inherited rulings: shared checkout, debug clippy per task, no Co-Authored-By, haiku agents, DEVELOPMENT_LOG.md = audit file, addenda go in dispatch messages (never re-run task-brief after appending).

## Pre-flight conflict scan
| Pair | Produces vs consumes | Finding |
|---|---|---|
| T1 ↔ T2 | T1 PlannedStatement{sql, expected_rows}; T2 apply_changes consumes | consistent (T2 imports from pgblade-core data_edit) |
| T1 ↔ T5 | T1 PendingChanges/generate_statements; T5 UI uses | consistent |
| T3 ↔ T4/T5 | T3 shared grid with per-cell overrides; T4/T5 consume | consistent; T3 before T4 |
| T2 ↔ T5 | apply_changes / ApplyError; T5 shows errors | consistent |
| each task self-consistency | checked | ok |

## Tasks
Task 1: dispatched (base c89ab38da3), haiku, in parallel with M2 T6 fix round (no file overlap)
Task 1: implemented feca7297ff, DONE_WITH_CONCERNS: type-name regex admits `integer OR (id IS NULL)`; RowKey compares Debug output.
- Ruling (supersedes plan Global Constraint "<literal>::<column type>"): no type casts in generated SQL — rely on Postgres' unknown-literal coercion in SET/VALUES/comparisons; removes the type-name injection surface — cost if wrong: an exotic type whose input needs an explicit cast fails with a server error (visible, no wrong write).
- Ruling: derive PartialEq on CellValue; RowKey compares values.
Task 1: concern fixes sent before review
Task 1: concern fixes committed b3865c13c6 (casts removed, PartialEq); NaN float PK can't be edited (accepted)
Task 1: review dispatched (diff limited to pgblade-core because T6 commits interleave)
Task 2: dispatched (base 0540fee0f9), haiku
Task 1: review (haiku) — Important: positional insert index shifts (wrong-row edit); public fields allow invariant violations; data_edit.rs 902 lines. Gaps: generated/identity columns; PK edits/unique swaps.
- Ruling: stable InsertRowId; private fields + enforced invariants; split literal rendering; generated columns non-editable; PK columns non-editable on existing rows; PK-less tables read-only even for inserts (Global Constraint).
- Process note (user rule: TDD red-first): Task 1 tests written with the code, not red-first — recorded; later tasks' dispatches will ask for RED evidence explicitly.
Task 1: minor (deferred): DateStyle/TimeZone/IntervalStyle round-trip of displayed temporal text (Task 4: set session DateStyle=ISO, IntervalStyle=postgres, TimeZone UTC on the user connection or verify); embedded NUL bytes behaviour
Task 1: fix round 1 dispatched (parallel with T2: different files)
Task 1: fix round 1 committed 8862e25249; re-review dispatched
Task 2: implemented b2996944c3, DONE (runtime-task failure reports index 0 / empty statement)
Task 2: review dispatched
Task 1: fix round 1/5 (items 1,3,4,5 addressed; item 2 hole: NaN keys break invariants)
- Ruling: reject NaN-containing RowKeys at every entry point; Infinity allowed.
Task 1: fix round 2 dispatched
Task 2: review (haiku) — Important: ROLLBACK failures only logged (user transaction may be left aborted without the caller knowing). Minors: dead map_err on close; control-statement failures report index 0; no guard against transaction control in planned SQL; cancel test timing; scratch-table cleanup on failure.
- Ruling: carry rollback failure in ApplyError; Option index (None = transaction control); guard leading keyword ∈ INSERT/UPDATE/DELETE.
Task 2: fix round 1 dispatched
Task 1: fix round 2 committed 90f02257dc; re-review dispatched (combined with M2 T6 round-3 re-review)
Task 1: fix round 2/5 (addressed; nits: mixed error-message casing; two over-trimmed doc comments that explained behavior)
Task 1: minor (deferred → M3 cleanup): those nits
Task 1: complete (commits c89ab38da3..90f02257dc)
Task 2: fix round 1 committed e7b1f37b9b; re-review dispatched
Task 2: fix round 1/5 (items 1-5 addressed; 6 open: wait_for_sleeping_update can latch onto the first UPDATE → flaky tests; 7: runtime-task panic/shutdown leaves in_transaction stale, no rollback)
- Ruling: fix 6 now (test-only, add pg_sleep filter) after M2 T7 finishes (both edit integration.rs); 7 parked → M6 hardening: on JoinError mark the user connection "state unknown" and force reconnect — panics are not expected (no unwrap/expect in non-test code) — cost if wrong: after an internal panic the UI may show a stale transaction state until reconnect.
Task 2: test fix (item 6) dispatched
Task 3: dispatched (base a3cfe338a0), haiku
Task 2: fix round 2/5 (item 6 addressed: b6d4c1b4e6, one-line pg_sleep filter; 3/3 stable runs reported)
- Ruling: re-review of the one-line test-only diff done by the controller directly (token budget) — verified the added predicate.
Task 2: complete (commits 8862e25249..b6d4c1b4e6; item 7 parked → M6)
Task 3: implemented f46844150d, DONE_WITH_CONCERNS: filter stays on ResultPanel (shared across tabs); selection per grid (refresh clears selection; new tabs don't inherit index); CellOverride allow(dead_code) until T5.
- Ruling: accept all three (per-tab selection is the correct behaviour; dead_code allowance removed in T5).
Task 3: review dispatched
Task 3: review (haiku) — Approved. Minors: no cache-invalidation tests for filter/sort change; selection stored as visible position (changes rows after sort) — must be row-index based before T5; doc comments restating code; data_grid.rs 517 lines (sort could move).
- Ruling: switch DataGrid selection to underlying row index (highlight maps to visible position) + add cache-invalidation tests — carried into Task 4's dispatch.
Task 3: complete (commits fd10e616fe..f46844150d, review clean)
Task 4: waits for M2 cleanup B (both touch connection_panel.rs/lib.rs)
Task 4: dispatched (base 4be2dc5240), haiku, + selection-by-row-index addendum
Task 4: implemented f62e28afca (selection-by-row-index included), DONE_WITH_CONCERNS: shared single cursor per user connection → stale fetch_more returns another query's rows (Critical class for editing); Enter doesn't apply WHERE/ORDER BY; masking off in editor; no RED captured.
- Ruling: driver-level CursorToken (generation) on Rows + fetch_more/close_cursor(token) — stale holders get a clear error instead of foreign rows; Enter applies inputs; masking stays off in the editor (editing needs real values).
- Process gap (TDD): again no RED captured — dispatch requires RED for the token test.
Task 4: concern fixes dispatched before review
Task 4: concern fixes committed cee5e2074f (CursorToken; RED recorded); full review dispatched
Task 4: review (haiku) — "missing connection_panel/Cargo hunks" was a controller packaging error (path-limited diff); verified committed in f62e28afca. Real: PK from column flags not constraint order; in-flight Replace cursor leak on tab drop; refresh not busy-guarded; stale cancel comments; per-session token generations can collide across sessions. Minors: matview/two-connection/replaced-cursor tests; double cursor assignment; Enter in ORDER BY untested; filter can add FOR UPDATE (accepted: user's own SELECT).
- Ruling: process-wide token counter; close orphaned cursor when the tab is gone; constraint-order PK.
Task 4: fix round 1 dispatched
Task 4: fix round 1 committed a411503cd8; re-review dispatched
Task 4: fix round 1/5 (all addressed; a411503cd8)
Task 4: complete (commits 4be2dc5240..a411503cd8)
Task 5: dispatched (base a411503cd8), haiku
Task 5: implemented 38917bd527 (RED recorded), DONE_WITH_CONCERNS: one commit not two; on_cell_click added to data_grid; inline editor strip above grid (virtualized rows) and multi-line editor in-tab; single-row delete/revert; identity/generated not detected (server error shown); Load more no-op after save until refresh.
- Ruling: accept strip editor + single selection for M3 (in-cell editing polish → M6); identity/generated flags from pg_attribute (attidentity/attgenerated) → M3 cleanup.
Task 5: review dispatched
Task 5: review (haiku) — 2 CRITICAL: no-op inline commit writes display text (NULL → '', arrays unquoted, Unsupported → '<type>'); selection/active cell raw indices survive Replace/Load more → invisible wrong-row writes. Important: Load more silent no-op after save; per-frame override loop; Save re-enabled after uncertain outcome (duplicate INSERT risk); no warning on disconnect/close with pending edits; refresh/filter keep edits invisibly.
- Ruling: original-value seeds + no-op detection; CellTarget-based selection; auto-refresh after save; block Save after uncertain outcome until Refresh; Save/Discard/Cancel on disconnect/close/quit; Keep/Discard/Cancel on refresh/filter with pending edits; split editing.rs.
Task 5: fix round 1 dispatched
Task 5: fix round 1 committed 1d82fb12f4, e989cf3c64, 3039b83c5e (RED recorded); empty string into NULL cell stays NULL (needs "Set empty string" action → M3 cleanup); connection-lost skips prompt (session dead).
Task 5: re-review dispatched
Task 5: fix round 1/5 (C1/C2/I1/I2/I5 addressed; I3/I4 partial; new HIGH: Keep after uncertain save re-enables Save → duplicate inserts; MEDIUM: delete connection drops pending edits unprompted; Set NULL/DEFAULT not no-op; off-page kept edits invisible; split incomplete)
- Ruling: refuse Keep while uncertain; Set NULL/DEFAULT no-op compare; off-page pending note; split below 800; connection-delete guard delegated to M4 T1's agent (owns connection_panel.rs now).
Task 5: fix round 2 dispatched
Task 5: fix round 2 committed bd690fe253..4b75a50af7 (RED recorded); re-review dispatched
Task 5: fix round 2/5 (items 1-5 addressed); breakage: commit 4b75a50af7 alone doesn't compile (removed PendingSaveCountdown still imported by committed connection_panel.rs; M4 T1's uncommitted connection_panel change fixes it).
- Ruling: accept the non-building intermediate commit (branch local, not pushed); M4 T1's commit must land the connection_panel change; controller verifies HEAD builds and tests pass after M4 T1 commits — cost if wrong: one commit not bisectable.
Task 5: minor (deferred): no test asserting the uncertain-state prompt lacks Keep; busy check after the confirmation prompt; UPDATE SET col = DEFAULT is valid SQL (accepted)
Task 5: complete (commits a411503cd8..4b75a50af7, 2 fix rounds)
M3: Tasks 1-5 complete. Remaining: M3 cleanup (identity/generated flags, set-empty-string action, deferred minors) + combined M2+M3 audit.
Task 6 (M3 cleanup): dispatched (base a98d132765), haiku
Task 6: items 2-3 committed e53e8a06c5, be9645d588 (RED recorded); item 1 on hold — ColumnInfo fields require fixture edits in lib.rs/connection_panel.rs + integration.rs, which M4 T1's fix round is editing; resume after it lands.
Task 6: item 1 resumed (files free)
Task 6: item 1 committed f125ff1199 (RED recorded); identity_always flag added (ruling: correct — matches brief intent)
Task 6: review dispatched
Task 6: review (haiku) — Important: insert-omission test vacuous for the identity flag; attgenerated breaks the bulk COLUMNS query on PG < 12 (whole schema tree fails).
- Ruling: PostgreSQL 12+ is the minimum (PG ≤ 12 EOL); enforce at connect with a clear error; document in PGBLADE.md + spec; fix the vacuous test with a mutation check. Set empty string/NULL type-gating not needed (server error explains).
Task 6: fix round 1 dispatched (parallel with M4 T1 round 2; disjoint files)
Task 6: fix round 1/5 (addressed: e8ac0de4a7 mutation-checked test, 17fc869141 PG 12+ check; controller verified the version-check diff directly)
Task 6: complete (commits a98d132765..17fc869141)
M3: COMPLETE (Tasks 1-6). Combined M2+M3 integration audit dispatched; controller test run on committed HEAD.
M3 DEVELOPMENT_LOG entry committed
M2+M3 audit (17fc869141): MUST-FIX navigator actions on active connection -> navigator-targeting fix dispatched (connection_panel.rs only)
Ruling: audit's temporal round-trip MUST-FIX dismissed — values are binary-decoded; timestamptz rendered in UTC with explicit +00, dates ISO (DateStyle-independent input), intervals in unambiguous postgres style; only edited cells are written — cost if wrong: a shifted timestamp on edit (integration test can confirm in M6)
Parked (CAN-WAIT, M6 polish list): M2 T1-T8 test gaps listed in audit; file-size splits (connection_panel 5.6k, lib 5.3k, result_panel 2.3k, session 861); panic-in-apply stale state (M3 item 7)
