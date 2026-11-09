use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use pgblade_core::classifier::{
    TransactionEffect, is_cursor_eligible, non_transactional_command, transaction_effect,
};
use pgblade_core::error::QueryError;
use pgblade_core::result::ExecutionOutcome;
use pgblade_core::sql_split::{leading_keyword, split_statements};

use crate::error_map::map_query_error;
use crate::row_convert::extract_columns;

use super::{NoParams, STREAMED_MAX_ROWS, UserConnection, failed_transaction_error};

impl UserConnection {
    fn current_client(&self) -> Option<Arc<Client>> {
        self.client
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(super) fn client(&self) -> Result<Arc<Client>, QueryError> {
        self.current_client().ok_or(QueryError::NotConnected)
    }

    pub(super) fn is_closed(&self) -> bool {
        self.current_client()
            .is_none_or(|client| client.is_closed())
    }

    /// The server rolls back an open transaction when its connection drops, so the reset
    /// reports it.
    pub(super) fn reset_after_loss(&self) -> QueryError {
        let transaction_rolled_back = self.in_transaction.swap(false, Ordering::SeqCst);
        self.transaction_failed.store(false, Ordering::SeqCst);
        self.broken.store(true, Ordering::SeqCst);
        // Dropping the last handle closes the socket, so the server ends the backend and rolls
        // back now rather than when the next operation reconnects.
        *self.client.write().unwrap_or_else(PoisonError::into_inner) = None;
        QueryError::ConnectionReset {
            transaction_rolled_back,
        }
    }

    /// Drops the connection an operation failed on, but only while it is still the current one.
    /// A late failure from a client that was already replaced must not drop the fresh one.
    /// `None` when the client was already replaced: whoever reset it reported whether a
    /// transaction was lost, so the caller keeps that error instead of guessing.
    pub(super) fn reset_if_current(&self, failed_on: &Arc<Client>) -> Option<QueryError> {
        let is_current = self
            .current_client()
            .is_some_and(|current| Arc::ptr_eq(&current, failed_on));
        is_current.then(|| self.reset_after_loss())
    }

    /// Drops the connection after a failed ROLLBACK of a transaction this session opened. The
    /// socket closing makes the server roll that transaction back, so the reset reports it.
    pub(super) fn reset_after_failed_rollback(&self) -> QueryError {
        self.reset_after_loss();
        QueryError::ConnectionReset {
            transaction_rolled_back: true,
        }
    }

    /// Cursor state belonged to the lost connection and is discarded.
    pub(super) async fn reconnect_if_broken(&self) -> Result<(), QueryError> {
        if !self.broken.load(Ordering::SeqCst) {
            return Ok(());
        }
        let mut state = self.user_state.lock().await;
        if !self.broken.load(Ordering::SeqCst) {
            return Ok(());
        }
        state.cursor = None;

        let connector = self.connector.clone();
        let client = self
            .runtime
            .spawn(async move { connector.open().await })
            .await
            .map_err(|error| QueryError::Other {
                message: format!("runtime error while reconnecting: {error}"),
            })?
            .map_err(map_query_error)?;

        *self.client.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(client));
        self.broken.store(false, Ordering::SeqCst);
        Ok(())
    }

    pub(super) async fn execute_user(
        &self,
        sql: &str,
        page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError> {
        // Rejected before touching the server: a protocol-level rejection inside
        // the user's transaction would abort it.
        if split_statements(sql).len() > 1 {
            return Err(QueryError::Other {
                message: "Multiple statements in one execution are not supported — run them one at a time".to_string(),
            });
        }

        let mut state = self.user_state.lock().await;
        self.close_cursor_locked(&mut state, false).await?;

        if self.in_transaction.load(Ordering::SeqCst)
            && matches!(leading_keyword(sql).as_deref(), Some("COMMIT" | "END"))
            && self.transaction_failed_on_server().await?
        {
            self.roll_back_failed_transaction().await?;
            // A chained commit still leaves the session in a new transaction
            if matches!(transaction_effect(sql), TransactionEffect::Chain) {
                self.open_user_transaction().await?;
            }
            return Err(failed_transaction_error());
        }

        if is_cursor_eligible(sql) {
            self.execute_cursor(&mut state, sql, page_size).await
        } else {
            self.execute_statement(sql).await
        }
    }

    /// Runs an ordinary statement that does not open a cursor. Statements that cannot run in a
    /// transaction block are refused inside one and run without BEGIN outside one.
    async fn execute_statement(&self, sql: &str) -> Result<ExecutionOutcome, QueryError> {
        if let Some(command) = non_transactional_command(sql) {
            if self.in_transaction.load(Ordering::SeqCst) {
                return Err(QueryError::Other {
                    message: format!(
                        "{command} can't run inside a transaction \u{2014} commit or roll back first"
                    ),
                });
            }
            return self.execute_direct(sql).await;
        }

        let effect = transaction_effect(sql);
        if self.opens_manual_transaction_for(&effect) {
            self.open_user_transaction().await?;
        }
        let result = self.execute_direct(sql).await;
        self.note_failure(&result);
        self.apply_transaction_effect(effect, result.is_ok());
        result
    }

    /// Records that the server failed a statement inside the open transaction, which aborts
    /// it. Refusals made here, before anything is sent, must not call this: the transaction is
    /// still usable.
    pub(super) fn note_failure<T>(&self, result: &Result<T, QueryError>) {
        if result.is_err() && self.in_transaction.load(Ordering::SeqCst) {
            self.transaction_failed.store(true, Ordering::SeqCst);
        }
    }

    /// Sets the transaction flag. Any change clears the aborted flag: a new transaction starts
    /// clean, and an ended one is no longer aborted.
    pub(super) fn set_in_transaction(&self, open: bool) {
        self.in_transaction.store(open, Ordering::SeqCst);
        self.transaction_failed.store(false, Ordering::SeqCst);
    }

    /// Whether a statement with this effect must first open the user's transaction: manual
    /// commit mode outside a transaction. Transaction-control statements open or end the
    /// transaction themselves.
    fn opens_manual_transaction_for(&self, effect: &TransactionEffect) -> bool {
        !self.auto_commit.load(Ordering::SeqCst)
            && !self.in_transaction.load(Ordering::SeqCst)
            && matches!(effect, TransactionEffect::None)
    }

    /// Asks the server whether the open transaction is aborted by an earlier error. Any
    /// statement is refused in that state with SQLSTATE 25P02.
    async fn transaction_failed_on_server(&self) -> Result<bool, QueryError> {
        match self.client()?.simple_query("SELECT 1").await {
            Ok(_) => Ok(false),
            Err(error) if error.code() == Some(&SqlState::IN_FAILED_SQL_TRANSACTION) => Ok(true),
            Err(error) => Err(map_query_error(error)),
        }
    }

    /// Ends a transaction the server has already aborted. A failed ROLLBACK leaves the server
    /// state unknown, so the connection is dropped and the reset is reported.
    async fn roll_back_failed_transaction(&self) -> Result<(), QueryError> {
        if let Err(error) = self.batch("ROLLBACK").await {
            tracing::warn!(%error, "failed to roll back an aborted transaction");
            return Err(self.reset_after_loss());
        }
        self.set_in_transaction(false);
        Ok(())
    }

    pub(super) async fn open_user_transaction(&self) -> Result<(), QueryError> {
        self.batch("BEGIN").await?;
        self.set_in_transaction(true);
        Ok(())
    }

    /// Ends the user's transaction with `verb` (COMMIT or ROLLBACK). Closes an open cursor
    /// first. The transaction flag clears unless the end statement and its ROLLBACK both fail.
    pub(super) async fn end_user_transaction(&self, verb: &str) -> Result<(), QueryError> {
        let mut state = self.user_state.lock().await;
        self.close_cursor_locked(&mut state, true).await?;
        if !self.in_transaction.load(Ordering::SeqCst) {
            return Ok(());
        }
        if verb == "COMMIT" && self.transaction_failed_on_server().await? {
            self.roll_back_failed_transaction().await?;
            return Err(failed_transaction_error());
        }
        match self.batch(verb).await {
            Ok(()) => {
                self.set_in_transaction(false);
                Ok(())
            }
            Err(error) => {
                if let Err(rollback_error) = self.batch("ROLLBACK").await {
                    tracing::warn!(%rollback_error, "failed to roll back after failed {verb}");
                    return Err(self.reset_after_loss());
                }
                self.set_in_transaction(false);
                Err(error)
            }
        }
    }

    pub(super) async fn batch(&self, sql: &str) -> Result<(), QueryError> {
        self.client()?
            .batch_execute(sql)
            .await
            .map_err(map_query_error)
    }

    async fn execute_direct(&self, sql: &str) -> Result<ExecutionOutcome, QueryError> {
        let statement = self.client()?.prepare(sql).await.map_err(map_query_error)?;

        if statement.columns().is_empty() {
            let no_params: NoParams = Vec::new();
            let affected = self
                .client()?
                .execute_raw(&statement, no_params)
                .await
                .map_err(map_query_error)?;
            let reports_rows = matches!(
                leading_keyword(sql).as_deref(),
                Some("INSERT" | "UPDATE" | "DELETE" | "MERGE" | "COPY")
            );
            return Ok(ExecutionOutcome::Command {
                rows_affected: reports_rows.then_some(affected),
            });
        }

        let client = self.client()?;
        let collected = Self::collect_rows(&client, &statement, Some(STREAMED_MAX_ROWS)).await?;
        Ok(ExecutionOutcome::Rows {
            columns: extract_columns(statement.columns()),
            rows: collected.rows,
            has_more: false,
            cursor: None,
            truncated: collected.truncated,
        })
    }

    fn apply_transaction_effect(&self, effect: TransactionEffect, succeeded: bool) {
        match effect {
            TransactionEffect::Begin if succeeded => self.set_in_transaction(true),
            TransactionEffect::End => self.set_in_transaction(false),
            TransactionEffect::EndOnSuccess if succeeded => self.set_in_transaction(false),
            TransactionEffect::RollbackToSavepoint | TransactionEffect::Chain if succeeded => {
                self.transaction_failed.store(false, Ordering::SeqCst)
            }
            // A failed chained commit is rolled back by the server and starts no new transaction
            TransactionEffect::Chain => self.set_in_transaction(false),
            _ => {}
        }
    }
}
