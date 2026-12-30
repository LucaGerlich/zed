# SDD ledger — plan: docs/pgblade-plans/m4-transactions-results.md

Spec: docs/pgblade-ide-spec.md. Inherited rulings from M1-M3 ledgers. Pre-flight: T1 (session auto-commit API) independent; T2/T3/T5 all touch data_grid.rs → sequential; T4 uses session fetch with tokens.

## Tasks
Task 1: dispatched (base 3039b83c5e), haiku
Task 1: dispatched (base 3039b83c5e), haiku
Task 1: implemented a98d132765 (RED recorded; incl. delete/disconnect guard addendum), DONE_WITH_CONCERNS: app quit not guarded (only hook is Workspace::prepare_to_close upstream); non-transactional statements (VACUUM, CREATE INDEX CONCURRENTLY) in manual mode leave the flag set; status polls every 500 ms.
- Ruling: app-quit prompt deferred to M6 (needs a small upstream workspace hook; the server rolls back an open transaction when the connection closes, so nothing is committed silently) — cost: quitting discards an open transaction without asking.
- Ruling: manual mode must not BEGIN before statements that can't run in a transaction block (VACUUM, CREATE/DROP DATABASE, CREATE/DROP INDEX CONCURRENTLY, REINDEX CONCURRENTLY, ALTER SYSTEM, CREATE/DROP TABLESPACE) — run them without BEGIN when no transaction is open, refuse with a clear message when one is → fix round.
- Ruling: 500 ms polling accepted for now.
Task 1: review dispatched
Task 1: review (haiku) — CRITICAL: COMMIT on an aborted transaction returns tag ROLLBACK without error → UI reports success, work silently rolled back (reproduced via psql). Important: editor-close guard missing; aborted state invisible; toggling auto-commit on with open tx neither asks nor refuses; non-transactional statements in manual mode (known).
- Ruling: detect ROLLBACK tag on COMMIT (simple_query) → error; aborted indicator; refuse toggle while open; no BEGIN before non-transactional commands (refuse if a tx is open); editor-close guard DROPPED (closing an editor doesn't end the transaction; indicator stays) — cost: none.
Task 1: fix round 1 dispatched
Task 1: fix round 1 committed 8545311268, cb79fa9976 (RED recorded); re-review dispatched
Task 1: fix round 1/5 (C, 1, 2, minors addressed; detection via 25P02 probe accepted). Open: typed ROLLBACK TO SAVEPOINT doesn't clear aborted flag; REINDEX (CONCURRENTLY) paren form and `REINDEX TABLE database` misclassified; NEW: refused non-transactional statement marks a healthy transaction aborted.
Task 1: fix round 2 queued until M3 T6 item 1 finishes (both edit pgblade-postgres tests/integration.rs)
Task 1: fix round 2 dispatched (base f125ff1199)
Task 1: fix round 2 committed ec501c1289; re-review dispatched
Task 1: fix round 2/5 (3 findings addressed; open: COMMIT/ROLLBACK … AND CHAIN misclassified; REINDEX (CONCURRENTLY false))
Task 1: fix round 3 dispatched
Task 1: fix round 3/5 (c772db7cb2: Chain effect for COMMIT/ROLLBACK … AND CHAIN, REINDEX CONCURRENTLY false, dup assert removed)
Ruling: added the CLAUDE.md-mandated review marker to README.md (7201d12fa1+1) — repo hard rule — cost if wrong: two lines the user removes after review
Task 1: round-3 re-review: CHANGES REQUIRED (A failed COMMIT AND CHAIN leaves in_transaction true; B 'AND <x>' -> End; C quoted CONCURRENTLY 'false')
Ruling: round 4 resumes the same haiku implementer instead of escalating a tier — user mandated lightweight agents; fix is small and precisely specified — cost if wrong: one more round
Ruling: reviewer's 'no/n/f' boolean spellings dropped — defGetBoolean rejects them server-side — cost if wrong: a non-concurrent REINDEX classified concurrent (runs outside BEGIN in manual mode)
Task 1: fix round 4 dispatched
Task 1: fix round 4/5 (a42b889e1f) — controller re-review: APPROVED (failed Chain -> not in transaction; only AND [NO] CHAIN classified; quoted reindex options)
Ruling: malformed 'COMMIT AND x' in manual mode gets BEGIN first then a syntax error — leaves a visible aborted transaction the user rolls back — cost: one extra Rollback click
Task 1: complete (commits a98d132765..a42b889e1f)
Audit fix: navigator targeting committed cc473c3d19 (controller verified diff)
Ruling: no gpui test for navigator targeting — ConnectionPanel needs a real StorageManager; defect was latent (row actions only attached when is_actionable == active) — cost if wrong: a regression caught only by M6 final review
Ruling: show_ddl's active_schema_tree read folded into M5 Task 5 (go-to-DDL needs per-connection DDL) — latent behind the same guard
Task 2: BASE 40101defc7, dispatched
Task 2: implementer DONE_WITH_CONCERNS (86636324e2; two viewers in data editor; hex toggle read-only; no live run)
Ruling: one viewer only — the M3 overlay popover for long values is replaced by the cell viewer in the fix round (viewer covers edit+apply) — cost if wrong: re-adding a small popover
Task 2: review: CHANGES REQUIRED (JSON round-trip loses precision/order; NULL unmarked; generated cols editable in viewer; Shift+Enter during inline edit; old overlay still live; copy uses display; summarising docs)
Ruling: JSON pretty-print uses a token-preserving indenter instead of serde_json::Value (plan said serde_json) — exactness beats the plan's tool choice — cost if wrong: a small hand-written indenter to maintain
Ruling: keymap resolution test and .ok() entity-gone pattern not required — matches accepted patterns
Task 2: fix round 1 dispatched
Task 2: fix round 1/5 (9c6b34c820: token-preserving JSON, NULL marker + Set empty, column editability, focus guard, overlay removed, formatted copy, docs trimmed) — controller checked the indenter
Task 2: open: views/keyless tables can't open the viewer (focus is PK-keyed) -> fix round 2 dispatched
Task 2: fix round 2/5 (a86455c3b1: read-only viewer for keyless tabs; long-value Enter opens viewer directly via weak workspace)
Task 2: re-review: all 8 findings fixed; open: no Shift+Enter keystroke test
Ruling: Shift+Enter keystroke test waived — refusal/decision logic (cell_viewer_request) is tested, the binding is static keymap JSON, the workspace action handler is unreachable in the harness — cost if wrong: a broken binding caught at the M4 smoke run
Ruling: reviewer's 'possible unused imports' dismissed — clippy --deny warnings passed
Task 2: complete (commits 86636324e2..a86455c3b1)
Task 3: BASE a86455c3b1, dispatched
Ruling (T3 dispatch): selection = anchor+extent over VISIBLE order; single cell Cmd+C copies the value only; JSON numbers only when exact (numeric/big ints as strings); data editor copies loaded values, not pending edits — spec silent; matches DataGrip — cost if wrong: small behaviour tweak
Task 3: implementer DONE_WITH_CONCERNS (21d13e6422; data editor copy untested; CSV now CRLF; no live run)
Task 3: review: CHANGES REQUIRED (JSON duplicate column keys lost; right-click keeps stale cell; INSERT includes Unsupported columns as NULL; minors)
Ruling: duplicate JSON keys suffixed _2/_3 (collision-checked) — keeps every value, readable — cost if wrong: renamed keys in copied JSON
Ruling: per-cell right_click_menu kept — grid rows are virtualized — cost: none measured
Task 3: fix round 1 dispatched
Task 3: fix round 1/5 (f8d0bb9b19) — controller re-review: APPROVED (unique JSON keys, Unsupported skipped in INSERT with error, cell-level right-click check, Result-returning formats, filtered-out selection fallback)
Task 3: complete (commits 21d13e6422..f8d0bb9b19)
Task 4: BASE f8d0bb9b19, dispatched
Ruling (T4): export is a user operation on the result's connection — it supersedes an open result cursor like any run (tab loses Load more) and the panel is busy meanwhile; DB-backed 200k-row test lives in database_panel (it depends on pgblade-postgres), gated like the integration tests — cost if wrong: test location move
Task 4: implementer DONE_WITH_CONCERNS (a488efaeee; INSERT per 1,000 rows; writer thread uses runtime.block_on; UI unrun)
Ruling: SQL INSERT export in fixed 1,000-row statements (not per 5,000 chunk) — chunk-invariant output, bounded statement size — cost: none
Task 4: review: CHANGES REQUIRED (CRITICAL pre-existing classifier bug: SELECT INTO = Read → read-only/production bypass; FOR UPDATE = Read; block_on parks a gpui thread; File::create before query truncates user file; minors)
Ruling: locking reads (FOR UPDATE/SHARE…) classified as writes for safety — they take row locks; read-only connections reject them server-side anyway — cost: one extra production confirmation for SELECT … FOR UPDATE
Ruling: function side effects in SELECT (nextval, volatile fns) are a documented limit of classifier-based safety — note in PGBLADE.md (M6 T6)
Ruling: write-error export test and debug-logging entity-gone .ok() not required
Task 4: fix round 1 dispatched
Task 4: fix round 1/5 (3ee829c2c5 classifier SELECT INTO/locks → Write + read-only safety test; 423fbafef7 run_on_runtime export, query before File::create, pg_cursors check, docs) — controller re-review: APPROVED
Ruling: NO KEY UPDATE / KEY SHARE parse as Unknown in sqlparser 0.55 — Unknown is never a Read (blocked on read-only, confirmed on production, not exportable) — cost: none
Task 4: complete (commits a488efaeee..423fbafef7)
Task 5: BASE 423fbafef7, dispatched
Task 5: implementer DONE_WITH_CONCERNS (9eec9619af; own handles — upstream double-click resets instead of fitting; fixed 6.5px char estimate; drag/scroll unverified)
Ruling: own minimal drag handles accepted over upstream ResizableColumnsState — upstream reset ≠ auto-fit and the divider renderer is pub(crate) — cost: small code to maintain
Task 5: review: CHANGES REQUIRED (drag uses absolute x → breaks with horizontal scroll; drag capped at 480; auto-fit leaks masked value length; let _ in test; docs)
Task 5: fix round 1 dispatched
SMOKE (9eec9619af): CRASH at startup — double lease: DatabaseStatusItem::set_active_pane_item reads Workspace during initialize_workspace (add_right_item). Introduced by M2 T5 (596db84190); never caught (no launch since M1). Fix dispatched (database_status.rs only, cx.defer_in + regression test).
Ruling: smoke-launch the app at the end of EVERY milestone from now on (and after this fix) — unit tests cannot see zed init ordering — cost: ~2 min per milestone
Task 5: fix round 1/5 (468b3617fc: delta drag, 2000px drag cap, masked fit, test assertion, docs) — controller re-review: APPROVED
Ruling: toggling masking refits every tab and drops dragged widths — refit is required so the masked width never reveals length — cost: user re-drags after toggling
Task 5: complete (commits 9eec9619af..468b3617fc)
M4: all tasks complete; pending: startup-crash fix + smoke run, M4 DEVELOPMENT_LOG entry
SMOKE (660211ac64): ALIVE 40s, first frame rendered, no panic — startup crash fixed
