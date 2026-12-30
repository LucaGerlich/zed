# SDD ledger — plan: docs/pgblade-plans/m2-connections.md

Spec: docs/pgblade-ide-spec.md (binding). Builds on M1 (ledger: .superpowers/sdd/m1-core-execution/progress.md).
Setup rulings inherited from M1: no worktree (shared checkout), debug clippy per task, no Co-Authored-By, haiku agents (user: lightweight), DEVELOPMENT_LOG.md is the audit file.
- Ruling: release-mode `./script/clippy` runs once at the end of all milestones instead of per milestone (a release build of all Zed deps would block every other build for ~30+ min) — cost if wrong: a release-only lint found late.
- Ruling: M2 pulls Keychain credentials forward from M6 (it is connection management) — cost: none.

## Pre-flight conflict scan
| Pair | Produces vs consumes | Finding |
|---|---|---|
| T1 ↔ T6 | T1 adds SslMode::{VerifyCa,VerifyFull} + ssl_root_cert; T6 form exposes them | consistent |
| T2 ↔ T3/T6 | T2 keychain read/write; T3 connect flow, T6 edit/delete use it | consistent (T3 after T2) |
| T3 ↔ T4/T5/T7 | T3 connections map + accessors by id; T4 navigator, T5 bindings, T7 derived connections consume | consistent; T3 first |
| T4 ↔ T5 | both touch connection_panel.rs + status | sequential |
| T4 bulk introspection ↔ completion provider | T4 changes fetch_schema; completion uses SchemaTree | consistent (same type) |
| each task self-consistency | tests reference only APIs same/earlier tasks define | checked T1–T7 |

## Tasks
Task 1: dispatched (base d825e83a75), haiku
Task 1: implemented 8e86301938, da17dc5065 (base d825e83a75), DONE_WITH_CONCERNS: native-tls direct dep (in lockfile, needed for connector); editing a profile clears ssl_root_cert until T6; longer error chains.
- Ruling: native-tls as direct dependency is fine (already in Cargo.lock, required to build the connector).
Task 1: review dispatched (haiku)
Task 1: review (haiku) — 1 Important (plan-mandated): postgres-native-tls 0.5.3 is a new Cargo.lock package.
- Ruling: allowed — M2 plan Global Constraints explicitly permit postgres-native-tls as the milestone's one new dependency (reviewer-rules carried M1's stricter text); fixed reviewer-rules for later tasks — cost if wrong: one small crate by the tokio-postgres author.
Task 1: minor (deferred → M2 cleanup): VerifyFull test asserts only Ssl variant; Timeout timeout_secs hard-coded 0 (use CONNECT_TIMEOUT); ssl/tls substring match over source chain; duplicated connect arms; doc comments restating code; ca.key mounted into container (mount only server cert/key); bad root-cert path errors even in Prefer; workspace Cargo.toml ordering
Task 1: complete (commits d825e83a75..da17dc5065, 1 ruling)
Security review (automated, after da17dc5065): [HIGH] VerifyCa/VerifyFull without root cert trust system roots (VerifyCa + public roots + no hostname = any public cert passes); [HIGH] supplied root cert doesn't pin (built-in roots still trusted); [HIGH] form can't select verify modes / root cert; [MEDIUM] editing wipes ssl_root_cert.
- Ruling (libpq semantics): VerifyCa without ssl_root_cert → fail closed with ConnectionError::Ssl("verify-ca requires a root certificate"); VerifyFull without ssl_root_cert → system roots (= libpq sslrootcert=system, only allowed with verify-full); any supplied ssl_root_cert → disable_built_in_roots(true) (pinning) for Require/VerifyCa/VerifyFull. Tests against the TLS container: VerifyCa without cert fails closed; VerifyCa/VerifyFull with generated CA succeed; supplied wrong CA (a second generated CA) fails even though… (pinning) — cost if wrong: none (stricter).
- Ruling: form exposure + round-tripping ssl_root_cert on edit are T6 scope (added to T6 dispatch); currently no UI can set ssl_root_cert, so nothing can be wiped yet.
Task 1: security fix round queued (resume T1 implementer) after M1 Task 11 fix round (shared crates)
Task 1: security fix round dispatched (base 0d67d57208)
Task 1: security fix committed d607b83de0; re-review dispatched
Task 2: dispatched (base d607b83de0), haiku
Task 1: security fix re-review — items 1-4, 6 addressed; item 5 partial: "unrelated CA" test proves wrong-CA rejection, not pinning (a pinning proof needs a server cert chained to a system root, impossible locally).
- Ruling: pinning verified by code reading (native-tls disable_built_in_roots → trust_anchor_certificates_only on macOS); rename the test to ssl_verify_full_with_unrelated_ca_fails in M2 cleanup — cost if wrong: none functional.
Task 1: minor (deferred → M2 cleanup): rename overclaiming test; umask 077 when generating test CA key; explicit match instead of unwrap_or_default on pin path
Task 1: complete (security round closed)
Task 2: implemented 78230ea851 (base d607b83de0), DONE_WITH_CONCERNS: old keyring-only passwords not read (re-entry once); pgblade-security crate deleted.
- Ruling: accept — old flow saved passwords SQLite-first on every connect, so keyring-only entries are rare; one-time re-entry acceptable; deleting the unused crate is the brief's intent.
Task 2: review dispatched; Task 3 dispatched (base 78230ea851)
Task 3: brief extended with audit error-handling addendum (item 7); dispatch after T2 review + M1 Task 12
Task 2: review (haiku) — 2 Important: (1) save_connection uses INSERT OR REPLACE → resets legacy password column to '' before the keychain write succeeds (possible loss if a legacy row survived a failed migration); (2) a stale legacy value can overwrite a newer keychain credential on a later launch (legacy column not cleared on user-initiated writes).
- Ruling: save via UPSERT (ON CONFLICT(id) DO UPDATE SET <all columns except password>); clear the legacy column for an id whenever a user-initiated provider write for that id succeeds; migration skips ids written this session — cost: none.
Task 2: minor (deferred → M2 cleanup): no-op storage test (set a legacy value and assert preservation) [include in fix round]; undecodable legacy rows logged every launch; PGBLADE.md:216,231 mention removed pgblade-security; gpui test with credentials_provider test_support fake
Task 2: fix round 1 queued until M1 Task 12 finishes (shared connection_panel.rs/pgblade-core)
Task 2: fix round 1 dispatched (base 37c299cf6e)
Task 2: fix round 1 committed fef01849eb; re-review dispatched
Task 2: fix round 1/5 (2 addressed; commits 37c299cf6e..fef01849eb)
- Ruling: residual race on the non-atomic development credentials provider (migration read None → user write → migration write) accepted — macOS production path is atomic (errSecDuplicateItem) and the window is milliseconds at startup — cost if wrong: a dev-build user may need to re-enter one password.
Task 2: minor (deferred): panel wiring of user_written_connection_ids untested (gpui); report wording on "user path always wins"
Task 2: complete (commits d607b83de0..fef01849eb, review clean after round 1)
Task 3: dispatched (base 4819406b53), haiku
Task 3: implemented 68aac0f73c (base 4819406b53), DONE_WITH_CONCERNS: item 7 missing from brief — controller error (re-running task-brief overwrote the appended addendum); item 7 sent to implementer as a follow-up commit. Disconnect/refresh act on active connection only → Task 4. disconnect keeps error_message (intentional).
- Ruling: never re-run task-brief after appending addenda; addenda go into the dispatch message instead.
Task 3: review of items 1-6 dispatched (68aac0f73c); item 7 in progress
Task 3: review (haiku, items 1-6) — 1 Important: completion items not re-synced when the active connection changes on connect (and stale forever if B's schema fetch fails). Minors: health Lost path lacks identity check; registry insert result discarded vs doc; doc comments restating code; SshTunnel::drop blocking wait now on UI thread (pre-existing); async flows untested (accepted: "if feasible").
Task 3: fix round 1 (finding 1 + minors 2-4) queued to implementer after item 7
Task 3: item 7 + fix round 1 committed dd31896a08, 769f576812; corrupt-row handling fails whole load (deviation) → correction sent before re-review
Task 3: correction committed c1d3b9f5f4; re-review dispatched over 68aac0f73c..c1d3b9f5f4
Task 3: re-review — fix round items 1-4 PASS; item 7 FAIL: per-row loader still fails whole list on NULL/wrong-typed columns; NULL ssh_config regression; silent fallbacks (unknown env → Development, port wrap, unknown ssl → Prefer, legacy decode .ok()?).
- Ruling: NULL/empty ssh_config = SSH disabled; unknown environment → Production (fail safe); bad port / unknown ssl_mode → unreadable row; legacy decode failures logged.
Task 3: fix round 2 dispatched (base c1d3b9f5f4)
Task 3: minor (deferred): SshTunnel::drop blocking wait on UI thread; hardcoded rgb error color (use theme); a few restating doc comments
Task 3: fix round 2 committed f958064b67; re-review dispatched
Task 4: dispatched (base f958064b67), haiku
Task 3: fix round 2/5 (3 addressed; commits c1d3b9f5f4..f958064b67)
- Ruling: find_duplicate reading id as String (a broken row matching host/port/db/user blocks saving that target) is real but medium and in storage code untouched by T4 → carried into the M2 cleanup task (not parked silently) — cost if wrong: such a user must delete the unreadable row first (the list shows it).
Task 3: minor (deferred → M2 cleanup): find_duplicate lenient id read + skip unreadable rows; legacy decode log lost row id; tests for port 0 and whitespace ssh_config
Task 3: complete (commits ff95854549..f958064b67)
Security review (automated, after f958064b67): [HIGH] NULL/empty ssh_config → SSH disabled derives "no tunnel" from absent data (fail-open; could send credentials directly instead of via tunnel).
- Ruling (supersedes my round-2 ruling): ssh_config column was added with DEFAULT '{}' and every save writes JSON, so NULL/empty never comes from the app → treat NULL/empty as unreadable (fail closed); test updated. Scheduled as item 1 of the M2 cleanup task right after T4 (storage file untouched by T4) — cost if wrong: none for app-written data.
Task 4: implemented f094ef7b6e, 4028430065 (base f958064b67), DONE_WITH_CONCERNS: no runtime GPUI check; mouse-down on any row selects its connection; duplicate doesn't copy password; bulk loader fixed fetch_sequences regtype failure + missed FKs; row-estimate suffix leaked into SQL (fixed).
Task 4: review dispatched; Task 8 (cleanup A, storage/ssh/driver tests/docs, no database_panel) dispatched in parallel
Task 4: review (haiku) — Critical: mouse-down on any subtree row selects that connection → editor Run/DDL silently targets B while editing for A (until T5 binding exists). Important: temp schemas (pg_temp_N, pg_toast_temp_N) not excluded in the 9 bulk queries. Minors: duplicate trigger rows per event (NodeKey collision); matview columns empty (information_schema.columns lacks relkind m); expression-only indexes dropped; PG18 'n' constraints shown as Check; no shared snapshot across 9 queries; failed load shows "Loading schema..." forever.
- Ruling: fix round = select only from the connection header row; temp-schema predicate shared across all queries + integration test (temp table in a second session); plus minors 3 (group triggers by name with events listed), 4 (pg_attribute-based columns incl. matviews), 6 ('n' → NotNull kind or skip), 8 (show load error under the node). Defer 5 (expression indexes) and 7 (snapshot) to M6.
Task 4: fix round 1 queued until Task 8 finishes (both edit pgblade-postgres tests/integration.rs)
Task 8: implemented 1b7c489782..3c1b230165 (base 4028430065), DONE_WITH_CONCERNS: explicit '{}' → SSH disabled arm (matches brief); drop test asserts <1s.
Task 8: review dispatched; Task 4 fix round 1 dispatched (base 3c1b230165)
Task 8: review (haiku) — 2 Important: SshTunnel Drop spawn-failure branch leaves a zombie (Child dropped with the closure); base64 DecodeError Display echoes one stored-password symbol into the warn log.
- Ruling: reaper gets the Child via channel after successful spawn, else blocking wait (SIGKILL makes it prompt); map base64 error to a fixed message. Minor: test try_wait reaping. Deferred: historical docs mention pgblade-security (leave history as is).
Task 8: fix round 1 queued until Task 4 fix round finishes (pgblade-core rebuild collision)
Task 4: fix round 1 committed a993864a8e, 48d9b53c73; child-row actions only for the active connection; re-review dispatched
Task 8: fix round 1 dispatched (base 48d9b53c73)
Task 8: fix round 1 committed b7ab28e26a; re-review dispatched
Task 4: fix round 1/5 (6 addressed; commits 3c1b230165..48d9b53c73)
- Ruling: hiding the user's own temp objects is intended (DataGrip-like default).
Task 4: minor (deferred → M2 cleanup B): legacy fetch_triggers per-event rows (no callers — delete it); temp-schema test may pass vacuously (assert via pg_namespace); foreign-table columns dropped by attach; columns visible regardless of privilege
Task 4: complete (commits f958064b67..48d9b53c73, review clean after round 1)
Task 5: dispatched (base b7ab28e26a), haiku
Task 8: fix round 1/5 (2 addressed; commits 48d9b53c73..b7ab28e26a)
Task 8: minor (deferred → M2 cleanup B): ssh.rs Drop doc says reaping always detached (spawn-failure fallback waits); spawn-failure path untested
Task 8: complete (commits 4028430065..b7ab28e26a, review clean after round 1)
Task 5: implemented 596db84190 (base b7ab28e26a), DONE_WITH_CONCERNS: saved-but-closed binding connects then asks to re-run; six text generators still use the navigator connection; no GUI run.
- Ruling: after an action-triggered connect succeeds, re-run the original action automatically (same statements, same confirmation) — matches DataGrip — goes into the fix round.
- Ruling: text-only generators (crud, pg_dump command, connection strings, ER diagram, schema dump) may keep using the navigator connection for now; deferred to M5 (go-to/intelligence work touches them) — cost: they reflect the selected connection, not the editor's.
Task 5: review dispatched
Task 5: review (haiku) — Critical: kill_backend runs pg_terminate_backend on the navigator connection unconfirmed. Important: unreadable binding treated as deleted (silent rebind); context lookups connect/rebind; view_definition/column_stats/view_dependencies use navigator; duplicated resolution boilerplate; path keys not canonicalized/re-keyed on save-as/rename; no in-flight connect guard; wiring untested.
- Ruling: every editor-originated action that queries a database uses the editor's resolved connection; terminate backend always confirms; unreadable binding → error, never fallback; auto-run after action-triggered connect.
Task 5: minor (deferred): picker snapshot staleness; delete_editor_bindings failure only logged; connection_panel.rs size (+205 lines) — move binding state to editor_binding.rs in M6
Task 5: fix round 1 dispatched to implementer
Task 5: fix round 1 committed 7dea5453e9; re-review dispatched
Task 5: fix round 1/5 (C1 + I1-I7 + ruling addressed; I3/I5 partial; commits 596db84190..7dea5453e9)
- Ruling: the 46 canned admin/DBA actions using execute_system_query are navigator-scoped by design (server-level views of the selected connection) — accept; result tabs of metadata queries must name their connection (→ cleanup B) — cost if wrong: user sees admin data of the navigator connection while an editor bound elsewhere is focused, mitigated by the tab label.
Task 5: minor (deferred → M2 cleanup B): canonicalize stored binding keys on load; pending_actions leak if connect's update fails; pending key stays Untitled after save-as; navigator-initiated connects not guarded; metadata result tabs labeled with connection name
Task 5: complete (commits b7ab28e26a..7dea5453e9, review clean after round 1)
Task 6: dispatched (base 7dea5453e9), haiku
Task 6: implemented ac1953051a (base 7dea5453e9), DONE_WITH_CONCERNS: .env URLs without sslmode → Prefer (libpq default, accepted); Test on edit with empty password sends empty password (→ review/fix).
Task 6: review dispatched
Task 6: review (haiku) — 4 Important: Test ignores stored password on edit; URL parse error echoes a password fragment into the log; multi-host not rejected; new-connection dedupe silently renames/overwrites another profile.
- Ruling: new connection to an existing host/port/db/user → reject with "already exists: '<name>' — edit it or use Duplicate".
Task 6: minor (deferred → M6): connection_panel.rs ~4,300 lines — split form rendering + save branching into a sibling module
Task 6: fix round 1 dispatched
Task 6: fix round 1 committed 78310dac16
- Ruling: Duplicate may share host/port/db/user with its original (explicit copy, e.g. read-only variant); only NEW connections are deduped.
Task 6: re-review dispatched
Task 6: fix round 1/5 (4 addressed; residuals: unencoded '/' in password sends password to wrong host (Important); '?' before '/' drops query; ConnectionUrl Debug holds password; Test with Ok(None) keychain connects with empty password; .env ssl_root_cert ungated)
- Ruling: editing A to match B's target is allowed (explicit action, like Duplicate).
Task 6: fix round 2 dispatched
Task 6: fix round 2 committed 0540fee0f9; re-review dispatched
Task 6: fix round 2/5 (2-5 addressed; 1 partial: `postgres://u:p@ss/word` is a syntactically valid URL (host ss, db word) — inherently ambiguous with a mis-encoded password; .env path auto-connects with it and skips validate_target)
- Ruling: .env detection must never auto-connect — it pre-fills the connection form (user sees host/db, validation runs, user tests/saves). Removes the auto-send of a possibly mis-parsed password and the missing validation — cost: one extra click.
Task 6: fix round 3 queued until M3 T2 finishes (database_panel build collision)
Task 6: fix round 3 dispatched (base b2996944c3)
Task 6: fix round 3 committed 0eb5c0e0b2 (.env prefills form; first URL prefilled, count of others noted)
- Ruling: no picker for multiple .env URLs (YAGNI) — first one prefilled + note.
Task 6: re-review dispatched
Task 6: fix round 3/5 (addressed; nits: lib.rs:3386 doc "and auto-connect"; note text when ConnectionPanel absent; no test of open_form_from_env path)
Task 6: minor (deferred → M2 cleanup B): those nits
Task 6: complete (commits 7dea5453e9..0eb5c0e0b2, 3 fix rounds)
Task 7: dispatched (base e7b1f37b9b), haiku
Task 7: implemented a3cfe338a0 (RED recorded), DONE_WITH_CONCERNS: deleting a connected saved connection disconnects it; derived file binding removes stored binding; no-password derived open errors instead of prompting.
- Ruling: derived-connection bindings must not delete a file's stored binding (session override only) → review/fix; erroring without parent password is acceptable.
Task 7: review dispatched
Task 7: review (haiku) — 2 Important: binding a file to a derived connection deletes the stored binding; late connect result for a closed parent inserts an orphan session (and steals selection).
- Ruling: derived bindings memory-only (refuse if the derived id is gone); late results verified against parent liveness and never steal selection.
Task 7: minor (deferred): derived profile snapshots parent at open time (documented)
Task 7: fix round 1 dispatched (parallel with M3 T3 — different files; told not to touch result_panel/data_grid)
Task 7: fix round 1 committed fd10e616fe; re-review dispatched
Task 7: fix round 1/5 (2 addressed; residual: saved connection deleted while its connect is in flight can still yield an orphan session → cleanup B)
Task 7: complete (commits e7b1f37b9b..fd10e616fe)
Task 9 (cleanup B): brief written; dispatching (parallel with M3 T3; no result_panel/data_grid edits)
Task 9: 8 commits 5dcc28ecf2..cb73052c18; concerns: item 6 blocked (list_* trait methods), item 3 navigator toolbar unlabeled.
- Ruling: remove unused list_* trait methods + fetch_* + fakes now (refactor landed); label navigator toolbar tabs; Untitled pending action skip-with-message accepted.
Task 9: follow-up dispatched
Task 9: follow-up committed ba77c494e7, 4be2dc5240; review dispatched (f46844150d..4be2dc5240)
Task 9: review (haiku) — 3 Important: canonicalization collision silently overwrites a binding (INSERT OR REPLACE + alias delete); LateConnect::Existing branch skips end_connect_attempt (pending action silently dropped, set leaks); missed hard-coded gpui::green() at connection_panel.rs:4220.
- Ruling: on collision keep the binding whose stored key is already canonical, drop the alias with a visible note, build the in-memory map from the written set; Existing branch ends the attempt and runs a queued action against the existing connection; theme color.
Task 9: minor: misplaced doc on admin_result_label; ProfileRemoved after failed reload needs a message
Task 9: fix round 1 queued until M3 T4 finishes (both edit connection_panel.rs)
Task 9: fix round 1 dispatched (parallel with M3 T4 concern fixes; disjoint files)
Task 9: fix round 1 committed 81997eeba4; re-review dispatched
Task 9: fix round 1/5 (items 1,3 + minors addressed; item 2 partial: queued action re-resolves via binding → may run on navigator selection (wrong target))
- Ruling: PendingAction carries its resolved target id; run against it or error.
Task 9: fix round 2 dispatched
Task 9: fix round 2/5 (addressed: 0a0c931c15; controller verified the small diff directly — target open check, error path, session-only bind)
Task 9: complete (commits f46844150d..0a0c931c15)
M2: COMPLETE (Tasks 1-9).
- Ruling: one combined final integration audit for M2+M3 after M3 completes (token budget) instead of separate per-milestone audits — cost if wrong: cross-task M2 issues found a few hours later.
