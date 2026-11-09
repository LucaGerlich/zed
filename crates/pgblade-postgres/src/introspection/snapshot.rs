use std::sync::atomic::{AtomicBool, Ordering};

use tokio_postgres::Client;

use pgblade_core::error::QueryError;
use pgblade_core::schema::SchemaTree;

use crate::error_map::map_query_error;

use super::schema_tree::read_schema_tree;
use super::sql::{SCHEMA_SNAPSHOT_BEGIN_SQL, SNAPSHOT_SETTINGS_SQL};

const SNAPSHOT_BEGIN_ATTEMPTS: usize = 2;

/// Loads every user schema with `SCHEMA_TREE_QUERY_COUNT` catalog queries, all in one
/// REPEATABLE READ snapshot so the tree is internally consistent.
///
/// `snapshot_open` is set for as long as the connection may hold this snapshot's transaction.
/// It is cleared only once a COMMIT or ROLLBACK has been confirmed, so a failed rollback leaves
/// it set and the owner must discard the connection before using it again.
pub async fn fetch_schema_tree(
    client: &Client,
    snapshot_open: &AtomicBool,
) -> Result<SchemaTree, QueryError> {
    fetch_schema_tree_counted(client, snapshot_open)
        .await
        .map(|(tree, _issued)| tree)
}

/// As `fetch_schema_tree`, and also reports how many catalog queries were issued.
pub async fn fetch_schema_tree_counted(
    client: &Client,
    snapshot_open: &AtomicBool,
) -> Result<(SchemaTree, usize), QueryError> {
    snapshot_open.store(true, Ordering::SeqCst);
    match read_in_snapshot(client).await {
        Ok(loaded) => {
            snapshot_open.store(false, Ordering::SeqCst);
            Ok(loaded)
        }
        Err(error) => {
            end_open_snapshot(client, snapshot_open).await;
            Err(error)
        }
    }
}

async fn read_in_snapshot(client: &Client) -> Result<(SchemaTree, usize), QueryError> {
    begin_verified_snapshot(client).await?;
    let loaded = read_schema_tree(client).await?;
    client
        .batch_execute("COMMIT")
        .await
        .map_err(map_query_error)?;
    Ok(loaded)
}

/// Starts the snapshot and checks the server agreed to it. A mismatch is retried once from a clean
/// state, because the snapshot is what makes the tree consistent.
async fn begin_verified_snapshot(client: &Client) -> Result<(), QueryError> {
    for attempt in 1..=SNAPSHOT_BEGIN_ATTEMPTS {
        client
            .batch_execute(SCHEMA_SNAPSHOT_BEGIN_SQL)
            .await
            .map_err(map_query_error)?;
        let settings = client
            .query_one(SNAPSHOT_SETTINGS_SQL, &[])
            .await
            .map_err(map_query_error)?;
        let isolation: String = settings.get(0);
        let read_only: String = settings.get(1);
        if snapshot_settings_match(&isolation, &read_only) {
            return Ok(());
        }
        client
            .batch_execute("ROLLBACK")
            .await
            .map_err(map_query_error)?;
        if attempt == SNAPSHOT_BEGIN_ATTEMPTS {
            return Err(QueryError::Other {
                message: format!(
                    "the schema snapshot could not be started (isolation '{isolation}', read only '{read_only}')"
                ),
            });
        }
    }
    Err(QueryError::Other {
        message: "the schema snapshot could not be started".to_string(),
    })
}

/// Ends a transaction left open by a failed load. Only a confirmed ROLLBACK clears
/// `snapshot_open`; otherwise the connection stays marked for discarding.
async fn end_open_snapshot(client: &Client, snapshot_open: &AtomicBool) {
    match client.batch_execute("ROLLBACK").await {
        Ok(()) => snapshot_open.store(false, Ordering::SeqCst),
        Err(rollback_error) => {
            tracing::warn!(%rollback_error, "rolling back the schema snapshot failed");
        }
    }
}

/// Whether the server reports the snapshot settings the schema load depends on.
pub(crate) fn snapshot_settings_match(isolation: &str, read_only: &str) -> bool {
    isolation == "repeatable read" && read_only == "on"
}

/// PostgreSQL resolves a catalog function's OID after the statement snapshot, so a table or
/// function dropped by another session in between fails with this internal error. A retry sees
/// the new catalog.
pub(crate) fn is_concurrent_catalog_change(error: &QueryError) -> bool {
    matches!(
        error,
        QueryError::Postgres(details)
            if details.code == "XX000"
                && details.message.starts_with("could not open relation with OID")
    )
}
