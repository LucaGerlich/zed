//! The save pipeline: confirmation, the transactional apply on the user connection, and what a
//! finished save leaves behind.

use std::sync::Arc;

use gpui::{App, Context, Window};
use tokio::runtime::Runtime;

use pgblade_core::data_edit::{CellTarget, PendingChanges, PlannedStatement, generate_statements};
use pgblade_core::driver::{ApplyError, ApplyErrorKind, DatabaseSession};

use super::TableDataEditor;
use super::pending::{save_error_message, statement_targets, without_saved};
use crate::run_with_confirmation;

const DISCONNECTED_SAVE: &str = "Disconnected \u{2014} reconnect before saving";
pub(super) const BUSY_SAVE: &str = "A request is still running \u{2014} try again when it finishes";
const OUTCOME_UNCERTAIN: &str =
    "The save outcome is uncertain \u{2014} refresh to see the current data before saving again";

type SaveCallback = Box<dyn FnOnce(&mut App)>;

/// Why a save produced no result. The database rejected the apply, or the task that ran it
/// stopped before it reported back.
/// Only the runtime path can stop, so the test build never constructs `Stopped`.
#[cfg_attr(test, allow(dead_code))]
pub(super) enum SaveFailure {
    Apply(ApplyError),
    Stopped(String),
}

/// Runs the apply on the runtime that owns the user connection.
#[cfg(not(test))]
async fn apply_on_runtime(
    runtime: &Runtime,
    session: Arc<dyn DatabaseSession>,
    statements: Vec<PlannedStatement>,
) -> Result<Vec<u64>, SaveFailure> {
    match runtime
        .spawn(async move { session.apply_changes(statements).await })
        .await
    {
        Ok(result) => result.map_err(SaveFailure::Apply),
        Err(join_error) => Err(SaveFailure::Stopped(join_error.to_string())),
    }
}

/// The gpui test scheduler rejects activity on tokio worker threads, so tests await the fake
/// session inline, as `run_on_runtime` does for queries.
#[cfg(test)]
async fn apply_on_runtime(
    _runtime: &Runtime,
    session: Arc<dyn DatabaseSession>,
    statements: Vec<PlannedStatement>,
) -> Result<Vec<u64>, SaveFailure> {
    session
        .apply_changes(statements)
        .await
        .map_err(SaveFailure::Apply)
}

impl TableDataEditor {
    pub(super) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_save(window, cx, Box::new(|_: &mut App| {}));
    }

    /// Confirms and runs the pending changes. `on_applied` runs once they are committed. It is
    /// dropped when the save fails or is cancelled, so a waiter sees that as a failure.
    pub(crate) fn start_save(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_applied: SaveCallback,
    ) {
        if self.pending.is_empty() {
            on_applied(cx);
            return;
        }
        if self.save_uncertain {
            self.save_error = Some(OUTCOME_UNCERTAIN.to_string());
            cx.notify();
            return;
        }
        if !self.can_load() {
            self.save_error = Some(DISCONNECTED_SAVE.to_string());
            cx.notify();
            return;
        }
        let statements = match generate_statements(&self.table_ref(), &self.pending) {
            Ok(statements) => statements,
            Err(error) => {
                self.save_error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let targets = statement_targets(&self.pending);
        if targets.len() != statements.len() {
            self.save_error = Some("the statements do not match the pending changes".to_string());
            cx.notify();
            return;
        }
        self.save_error = None;
        self.edit_message = None;
        cx.notify();
        let texts: Vec<String> = statements
            .iter()
            .map(|statement| statement.sql.clone())
            .collect();
        let saved = self.pending.clone();
        let weak = cx.entity().downgrade();
        run_with_confirmation(
            &texts,
            self.environment,
            false,
            window,
            cx,
            move |cx: &mut App| {
                // Confirmation can run synchronously while this editor is already being
                // updated, so the save starts once that update has finished.
                cx.defer(move |cx| {
                    let started = weak.update(cx, |editor, cx| {
                        editor.run_save(statements, targets, saved, on_applied, cx);
                    });
                    if let Err(error) = started {
                        tracing::warn!(%error, "table editor closed before its save started");
                    }
                });
            },
        );
    }

    fn run_save(
        &mut self,
        statements: Vec<PlannedStatement>,
        targets: Vec<CellTarget>,
        saved: PendingChanges,
        on_applied: SaveCallback,
        cx: &mut Context<Self>,
    ) {
        // Both states can change while the confirmation prompt is open, so they are checked here
        // again rather than trusted from `start_save`.
        if self.busy {
            self.save_error = Some(BUSY_SAVE.to_string());
            cx.notify();
            return;
        }
        if self.save_uncertain {
            self.save_error = Some(OUTCOME_UNCERTAIN.to_string());
            cx.notify();
            return;
        }
        if !self.can_load() {
            self.save_error = Some(DISCONNECTED_SAVE.to_string());
            cx.notify();
            return;
        }
        self.busy = true;
        // Applying closes any cursor this editor left open on the connection.
        self.cursor.set(None);
        self.save_error = None;
        cx.notify();

        let session = Arc::clone(&self.session);
        let runtime = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let outcome = apply_on_runtime(&runtime, session, statements).await;
            let finished = this.update(cx, |editor, cx| {
                editor.finish_save(outcome, &targets, &saved, on_applied, cx);
            });
            if let Err(error) = finished {
                tracing::warn!(%error, "table editor closed before its save finished");
            }
        })
        .detach();
    }

    fn finish_save(
        &mut self,
        outcome: Result<Vec<u64>, SaveFailure>,
        targets: &[CellTarget],
        saved: &PendingChanges,
        on_applied: SaveCallback,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        match outcome {
            Ok(_) => self.finish_applied(saved, on_applied, cx),
            Err(SaveFailure::Apply(error)) => {
                tracing::warn!(%error, "table data save was not applied");
                self.failed_target = error
                    .statement_index
                    .and_then(|index| targets.get(index))
                    .cloned();
                if matches!(error.kind, ApplyErrorKind::RollbackFailed { .. }) {
                    self.save_uncertain = true;
                    self.save_error = Some(OUTCOME_UNCERTAIN.to_string());
                } else {
                    self.save_error = Some(save_error_message(&error));
                }
            }
            Err(SaveFailure::Stopped(message)) => {
                tracing::warn!(%message, "table data save task stopped");
                self.save_uncertain = true;
                self.save_error = Some(OUTCOME_UNCERTAIN.to_string());
            }
        }
        cx.notify();
    }

    /// Drops the saved changes from the pending set, keeps any edits made since, and reloads the
    /// page so it shows what the save wrote.
    fn finish_applied(
        &mut self,
        saved: &PendingChanges,
        on_applied: SaveCallback,
        cx: &mut Context<Self>,
    ) {
        match without_saved(&self.pending, saved) {
            Ok(remaining) => self.pending = remaining,
            Err(error) => {
                tracing::warn!(%error, "could not drop saved changes from the pending set");
                self.save_uncertain = true;
                self.save_error = Some(OUTCOME_UNCERTAIN.to_string());
                cx.notify();
                return;
            }
        }
        self.inline_edit = None;
        self.failed_target = None;
        self.save_error = None;
        self.edit_message = None;
        self.apply_inputs(cx);
        on_applied(cx);
    }
}
