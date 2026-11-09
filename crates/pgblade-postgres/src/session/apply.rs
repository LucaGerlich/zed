use std::sync::atomic::Ordering;

use pgblade_core::data_edit::PlannedStatement;
use pgblade_core::driver::{ApplyError, ApplyErrorKind};

use crate::error_map::map_query_error;

use super::{
    APPLY_SAVEPOINT_OPEN, APPLY_SAVEPOINT_RELEASE, APPLY_SAVEPOINT_ROLLBACK, UserConnection,
    control_error, statement_error, validate_apply_statements,
};

impl UserConnection {
    /// Applies the batch in its own transaction, or in a savepoint when the user is
    /// already inside one. The caller holds the user state lock.
    pub(super) async fn apply_changes(
        &self,
        statements: &[PlannedStatement],
    ) -> Result<Vec<u64>, ApplyError> {
        if statements.is_empty() {
            return Ok(Vec::new());
        }
        validate_apply_statements(statements)?;

        let mut state = self.user_state.lock().await;
        // Never fails: a non-strict close only logs. The server side of the cursor is
        // cleaned up by the rollback paths below.
        self.close_cursor_locked(&mut state, false).await.ok();

        if !self.auto_commit.load(Ordering::SeqCst) && !self.in_transaction.load(Ordering::SeqCst) {
            self.open_user_transaction()
                .await
                .map_err(|error| control_error("BEGIN", ApplyErrorKind::Query(error)))?;
        }

        if self.in_transaction.load(Ordering::SeqCst) {
            self.apply_in_savepoint(statements).await
        } else {
            self.apply_in_transaction(statements).await
        }
    }

    async fn apply_in_transaction(
        &self,
        statements: &[PlannedStatement],
    ) -> Result<Vec<u64>, ApplyError> {
        self.batch("BEGIN")
            .await
            .map_err(|error| control_error("BEGIN", ApplyErrorKind::Query(error)))?;
        self.set_in_transaction(true);

        let affected = match self.run_apply_statements(statements).await {
            Ok(affected) => affected,
            Err(error) => return Err(self.rollback_apply_transaction(error).await),
        };

        match self.batch("COMMIT").await {
            Ok(()) => {
                self.set_in_transaction(false);
                Ok(affected)
            }
            Err(error) => Err(self
                .rollback_apply_transaction(control_error("COMMIT", ApplyErrorKind::Query(error)))
                .await),
        }
    }

    /// A failed ROLLBACK leaves the server state unknown, so the connection is dropped and the
    /// batch reports the reset.
    async fn rollback_apply_transaction(&self, error: ApplyError) -> ApplyError {
        match self.batch("ROLLBACK").await {
            Ok(()) => {
                self.set_in_transaction(false);
                error
            }
            Err(rollback_error) => {
                tracing::warn!(%rollback_error, "failed to roll back an apply batch");
                error.with_rollback_failure(self.reset_after_failed_rollback())
            }
        }
    }

    async fn apply_in_savepoint(
        &self,
        statements: &[PlannedStatement],
    ) -> Result<Vec<u64>, ApplyError> {
        if let Err(error) = self.batch(APPLY_SAVEPOINT_OPEN).await {
            self.transaction_failed.store(true, Ordering::SeqCst);
            return Err(control_error(
                APPLY_SAVEPOINT_OPEN,
                ApplyErrorKind::Query(error),
            ));
        }

        let affected = match self.run_apply_statements(statements).await {
            Ok(affected) => affected,
            Err(error) => return Err(self.rollback_apply_savepoint(error).await),
        };

        match self.batch(APPLY_SAVEPOINT_RELEASE).await {
            Ok(()) => Ok(affected),
            Err(error) => Err(self
                .rollback_apply_savepoint(control_error(
                    APPLY_SAVEPOINT_RELEASE,
                    ApplyErrorKind::Query(error),
                ))
                .await),
        }
    }

    /// If the savepoint rollback fails, the user's transaction may stay aborted.
    async fn rollback_apply_savepoint(&self, error: ApplyError) -> ApplyError {
        let rollback = match self.batch(APPLY_SAVEPOINT_ROLLBACK).await {
            Ok(()) => self.batch(APPLY_SAVEPOINT_RELEASE).await,
            Err(rollback_error) => Err(rollback_error),
        };
        match rollback {
            Ok(()) => {
                self.transaction_failed.store(false, Ordering::SeqCst);
                error
            }
            Err(rollback_error) => {
                tracing::warn!(%rollback_error, "failed to roll back an apply savepoint");
                error.with_rollback_failure(self.reset_after_failed_rollback())
            }
        }
    }

    /// Runs the statements over the extended protocol, which rejects stacked statements.
    async fn run_apply_statements(
        &self,
        statements: &[PlannedStatement],
    ) -> Result<Vec<u64>, ApplyError> {
        let mut affected_rows = Vec::with_capacity(statements.len());
        for (statement_index, planned) in statements.iter().enumerate() {
            let client = self.client().map_err(|error| {
                statement_error(statement_index, &planned.sql, ApplyErrorKind::Query(error))
            })?;
            let actual = client
                .execute(planned.sql.as_str(), &[])
                .await
                .map_err(|error| {
                    statement_error(
                        statement_index,
                        &planned.sql,
                        ApplyErrorKind::Query(map_query_error(error)),
                    )
                })?;
            if let Some(expected) = planned.expected_rows.filter(|expected| *expected != actual) {
                return Err(statement_error(
                    statement_index,
                    &planned.sql,
                    ApplyErrorKind::RowCountMismatch { expected, actual },
                ));
            }
            affected_rows.push(actual);
        }
        Ok(affected_rows)
    }
}
