use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};

use tokio::runtime::Runtime;
use tokio::sync::Mutex;
use tokio_postgres::Client;

use pgblade_core::error::QueryError;

use crate::driver::UserConnector;
use crate::error_map::map_query_error;

use super::{CATALOG_RETRY_DELAYS, MetadataConnection, MetadataTurn};

impl MetadataConnection {
    pub(super) fn new(client: Client, connector: UserConnector, runtime: Arc<Runtime>) -> Self {
        Self {
            gate: Arc::new(Mutex::new(())),
            client: std::sync::Mutex::new(Some(Arc::new(client))),
            snapshot_open: AtomicBool::new(false),
            connector,
            runtime,
        }
    }

    pub(super) fn current_client(&self) -> Option<Arc<Client>> {
        self.client
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(super) fn is_closed(&self) -> bool {
        self.current_client()
            .is_none_or(|client| client.is_closed())
    }

    pub(super) async fn turn(&self) -> Result<MetadataTurn, QueryError> {
        let gate = Arc::clone(&self.gate).lock_owned().await;
        let client = self.usable_client().await?;
        Ok(MetadataTurn {
            _gate: gate,
            client,
        })
    }

    /// Must be called with the gate held.
    async fn usable_client(&self) -> Result<Arc<Client>, QueryError> {
        if let Some(client) = self.current_client()
            && !client.is_closed()
            && !self.snapshot_open.load(Ordering::SeqCst)
        {
            return Ok(client);
        }
        let connector = self.connector.clone();
        let reopened = self
            .runtime
            .spawn(async move { connector.open().await })
            .await
            .map_err(|join_error| QueryError::Other {
                message: format!("runtime error while reconnecting metadata: {join_error}"),
            })?
            .map_err(map_query_error)?;
        let client = Arc::new(reopened);
        *self.client.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&client));
        self.snapshot_open.store(false, Ordering::SeqCst);
        Ok(client)
    }

    /// Retries only the concurrent-DDL race, with a bounded backoff.
    pub(super) async fn load_schema_tree(
        &self,
    ) -> Result<pgblade_core::schema::SchemaTree, QueryError> {
        let _gate = Arc::clone(&self.gate).lock_owned().await;
        let mut retry_delays = CATALOG_RETRY_DELAYS.iter();
        loop {
            let client = self.usable_client().await?;
            match crate::introspection::fetch_schema_tree(&client, &self.snapshot_open).await {
                Err(error) if crate::introspection::is_concurrent_catalog_change(&error) => {
                    match retry_delays.next() {
                        Some(delay) => tokio::time::sleep(*delay).await,
                        None => return Err(error),
                    }
                }
                other => return other,
            }
        }
    }
}
