use std::pin::pin;
use std::sync::atomic::Ordering;

use futures::StreamExt;
use tokio_postgres::{Client, Statement};

use pgblade_core::error::QueryError;
use pgblade_core::result::{CursorToken, ExecutionOutcome};

use crate::error_map::{map_query_error, position_within_user_text};
use crate::row_convert::{convert_row, extract_columns};

use super::{
    CURSOR_DECLARE_PREFIX, CURSOR_NAME, CollectedRows, NEXT_CURSOR_GENERATION, NoParams,
    OpenCursor, UserConnection, UserState, no_open_cursor_error, replaced_cursor_error,
};

impl UserConnection {
    pub(super) async fn fetch_more(
        &self,
        token: CursorToken,
        page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError> {
        let mut state = self.user_state.lock().await;
        match state.cursor.as_ref().map(|cursor| cursor.token) {
            Some(current) if current == token => {}
            Some(_) => return Err(replaced_cursor_error()),
            None => return Err(no_open_cursor_error()),
        }
        let result = self.read_page(&mut state, page_size).await;
        self.note_failure(&result);
        if result.is_err() {
            self.abort_cursor(&mut state).await?;
        }
        result
    }

    /// Closes the cursor only when `token` still names it, so a stale holder cannot close
    /// the cursor of a query that replaced its own.
    pub(super) async fn close_cursor(&self, token: CursorToken) -> Result<(), QueryError> {
        let mut state = self.user_state.lock().await;
        if state.cursor.as_ref().map(|cursor| cursor.token) != Some(token) {
            return Ok(());
        }
        self.close_cursor_locked(&mut state, true).await
    }

    pub(super) async fn collect_rows(
        client: &Client,
        statement: &Statement,
        max_rows: Option<usize>,
    ) -> Result<CollectedRows, QueryError> {
        let no_params: NoParams = Vec::new();
        let stream = client
            .query_raw(statement, no_params)
            .await
            .map_err(map_query_error)?;
        let mut stream = pin!(stream);

        let mut rows = Vec::new();
        let mut truncated = false;
        while let Some(result) = stream.next().await {
            let row = result.map_err(map_query_error)?;
            if max_rows.is_some_and(|max| rows.len() >= max) {
                truncated = true;
                continue;
            }
            rows.push(convert_row(&row));
        }
        Ok(CollectedRows { rows, truncated })
    }

    /// Closes the open cursor and commits the transaction this session opened for it.
    ///
    /// With `strict` false, failures are logged instead of returned; used before
    /// running the next statement, which must not fail because of an old cursor
    /// (for example when the user's own transaction was aborted).
    pub(super) async fn close_cursor_locked(
        &self,
        state: &mut UserState,
        strict: bool,
    ) -> Result<(), QueryError> {
        let Some(cursor) = state.cursor.take() else {
            return Ok(());
        };
        let result = self.finish_cursor(&cursor).await;
        self.note_failure(&result);
        match result {
            Ok(()) => Ok(()),
            Err(error) if strict => Err(error),
            Err(error) => {
                tracing::warn!(%error, "failed to close result cursor");
                Ok(())
            }
        }
    }

    async fn finish_cursor(&self, cursor: &OpenCursor) -> Result<(), QueryError> {
        let result = async {
            if cursor.declared {
                self.batch(&format!("CLOSE {CURSOR_NAME}")).await?;
            }
            if cursor.owns_transaction {
                self.batch("COMMIT").await?;
            }
            Ok(())
        }
        .await;
        let Err(error) = result else {
            return Ok(());
        };
        // A failed rollback surfaces as the connection reset, which replaces the original error.
        self.rollback_owned(cursor).await?;
        Err(error)
    }

    async fn rollback_owned(&self, cursor: &OpenCursor) -> Result<(), QueryError> {
        if !cursor.owns_transaction {
            return Ok(());
        }
        if let Err(error) = self.batch("ROLLBACK").await {
            tracing::warn!(%error, "failed to roll back cursor transaction");
            return Err(self.reset_after_loss());
        }
        Ok(())
    }

    /// Drops the cursor after a failure, rolling back a transaction this session opened.
    async fn abort_cursor(&self, state: &mut UserState) -> Result<(), QueryError> {
        match state.cursor.take() {
            Some(cursor) => self.rollback_owned(&cursor).await,
            None => Ok(()),
        }
    }

    pub(super) async fn execute_cursor(
        &self,
        state: &mut UserState,
        sql: &str,
        page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError> {
        let owns_transaction = if self.in_transaction.load(Ordering::SeqCst) {
            false
        } else if self.auto_commit.load(Ordering::SeqCst) {
            self.batch("BEGIN").await?;
            true
        } else {
            // Manual commit: the cursor runs in the user's transaction, which must outlive it.
            self.open_user_transaction().await?;
            false
        };
        let token = CursorToken::new(NEXT_CURSOR_GENERATION.fetch_add(1, Ordering::Relaxed));
        state.cursor = Some(OpenCursor {
            token,
            declared: false,
            owns_transaction,
            lookahead: Vec::new(),
        });

        let result = self.declare_and_read(state, sql, page_size).await;
        self.note_failure(&result);
        if result.is_err() {
            self.abort_cursor(state).await?;
        }
        result
    }

    async fn declare_and_read(
        &self,
        state: &mut UserState,
        sql: &str,
        page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError> {
        let statement = sql.trim_end_matches(|c: char| c.is_whitespace() || c == ';');
        let wrapper_chars =
            u32::try_from(CURSOR_DECLARE_PREFIX.chars().count()).unwrap_or(u32::MAX);
        // Extended protocol: unlike a simple query it rejects stacked statements
        // such as `SELECT 1; COMMIT`.
        self.client()?
            .execute(&format!("{CURSOR_DECLARE_PREFIX}{statement}"), &[])
            .await
            .map_err(|error| position_within_user_text(map_query_error(error), wrapper_chars))?;
        if let Some(cursor) = state.cursor.as_mut() {
            cursor.declared = true;
        }
        self.read_page(state, page_size).await
    }

    /// Reads one page from the open cursor, closing the cursor once it is exhausted.
    async fn read_page(
        &self,
        state: &mut UserState,
        page_size: usize,
    ) -> Result<ExecutionOutcome, QueryError> {
        let page_size = page_size.max(1);
        let Some(cursor) = state.cursor.as_mut() else {
            return Err(no_open_cursor_error());
        };
        let token = cursor.token;

        let wanted = page_size + 1 - cursor.lookahead.len().min(page_size);
        let statement = self
            .client()?
            .prepare(&format!("FETCH FORWARD {wanted} FROM {CURSOR_NAME}"))
            .await
            .map_err(map_query_error)?;
        let columns = extract_columns(statement.columns());
        let client = self.client()?;
        let fetched = Self::collect_rows(&client, &statement, None).await?;

        let mut rows = std::mem::take(&mut cursor.lookahead);
        rows.extend(fetched.rows);
        let has_more = rows.len() > page_size;
        if has_more {
            cursor.lookahead = rows.split_off(page_size);
        } else {
            // The fetched rows are valid even when closing the cursor fails, so they are
            // returned and the failure is recorded for the next statement.
            let closed = self.close_cursor_locked(state, true).await;
            if let Err(error) = &closed {
                tracing::warn!(%error, "failed to close the exhausted cursor");
            }
            self.note_failure(&closed);
        }

        Ok(ExecutionOutcome::Rows {
            columns,
            rows,
            has_more,
            cursor: has_more.then_some(token),
            truncated: false,
        })
    }
}
