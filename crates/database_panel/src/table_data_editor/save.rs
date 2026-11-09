//! The save pipeline: confirmation, the transactional apply on the user connection, and what
//! a finished save leaves behind.

use std::sync::Arc;

use gpui::{App, Context, Window};
use tokio::runtime::Runtime;

use pgblade_core::data_edit::{CellTarget, PlannedStatement, generate_statements};
use pgblade_core::driver::{ApplyError, DatabaseSession};

use super::TableDataEditor;
use super::pending::{new_pending, save_error_message, statement_targets};
use crate::run_with_confirmation;

const DISCONNECTED_SAVE: &str = "Disconnected \u{2014} reconnect before saving";

type SaveCallback = Box<dyn FnOnce(&mut App)>;

/// Runs the apply on the runtime that owns the user connection. A join failure becomes an
/// `ApplyError`, so the caller keeps the pending changes like any other failed save.
#[cfg(not(test))]
async fn apply_on_runtime(
    runtime: &Runtime,
    session: Arc<dyn DatabaseSession>,
    statements: Vec<PlannedStatement>,
) -> Result<Vec<u64>, ApplyError> {
    match runtime
        .spawn(async move { session.apply_changes(statements).await })
        .await
    {
        Ok(result) => result,
        Err(join_error) => Err(ApplyError {
            statement_index: None,
            statement: String::new(),
            kind: pgblade_core::driver::ApplyErrorKind::Query(
                pgblade_core::error::QueryError::Other {
                    message: format!("runtime error: {join_error}"),
                },
            ),
        }),
    }
}

/// The gpui test scheduler rejects activity on tokio worker threads, so tests await the fake
/// session inline, as `run_on_runtime` does for queries.
#[cfg(test)]
async fn apply_on_runtime(
    _runtime: &Runtime,
    session: Arc<dyn DatabaseSession>,
    statements: Vec<PlannedStatement>,
) -> Result<Vec<u64>, ApplyError> {
    session.apply_changes(statements).await
}

impl TableDataEditor {
    pub(super) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_save(window, cx, Box::new(|_: &mut App| {}));
    }

    /// Confirms and runs the pending changes. `on_applied` runs once they are committed. It is
    /// dropped when the save fails or is cancelled, so a waiter sees that as a failure.
    pub(super) fn start_save(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_applied: SaveCallback,
    ) {
        if self.pending.is_empty() {
            on_applied(cx);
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
                    weak.update(cx, |editor, cx| {
                        editor.run_save(statements, targets, on_applied, cx);
                    })
                    .ok();
                });
            },
        );
    }

    pub(super) fn run_save(
        &mut self,
        statements: Vec<PlannedStatement>,
        targets: Vec<CellTarget>,
        on_applied: SaveCallback,
        cx: &mut Context<Self>,
    ) {
        if self.busy || !self.can_load() {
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
            this.update(cx, |editor, cx| {
                editor.finish_save(outcome, &targets, on_applied, cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn finish_save(
        &mut self,
        outcome: Result<Vec<u64>, ApplyError>,
        targets: &[CellTarget],
        on_applied: SaveCallback,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        match outcome {
            Ok(_) => {
                self.pending = new_pending(&self.meta);
                self.inline_edit = None;
                self.failed_target = None;
                self.save_error = None;
                self.edit_message = None;
                self.apply_inputs(cx);
                on_applied(cx);
            }
            Err(error) => {
                self.failed_target = error
                    .statement_index
                    .and_then(|index| targets.get(index))
                    .cloned();
                self.save_error = Some(save_error_message(&error));
            }
        }
        cx.notify();
    }
}
