use tokio_postgres::Client;

use pgblade_core::error::QueryError;
use pgblade_core::schema::{ConstraintKind, DatabaseInfo};
use pgblade_core::sql_quote::string_literal;

use crate::error_map::map_query_error;

mod schema_tree;
mod snapshot;
mod sql;
mod table_structure;

pub(crate) use snapshot::is_concurrent_catalog_change;
pub use snapshot::{fetch_schema_tree, fetch_schema_tree_counted};
pub use table_structure::{
    ColumnRow, ConstraintRow, Identity, IndexRow, PartitionRole, PartitionRow, TableStructureRows,
    TableStructureSql, TriggerRow, fetch_table_structure, table_structure_sql,
};

/// Catalog queries issued by `fetch_schema_tree`: one per object kind, however
/// many schemas, tables or columns the database holds.
pub const SCHEMA_TREE_QUERY_COUNT: usize = 9;

const DATABASES_SQL: &str = "SELECT datname::text AS name, \
            datname = current_database() AS is_current, \
            has_database_privilege(datname, 'CONNECT') AS can_connect \
     FROM pg_database \
     WHERE NOT datistemplate AND datallowconn \
     ORDER BY datname";

pub async fn fetch_databases(client: &Client) -> Result<Vec<DatabaseInfo>, QueryError> {
    let rows = client
        .query(DATABASES_SQL, &[])
        .await
        .map_err(map_query_error)?;

    Ok(rows
        .iter()
        .map(|row| DatabaseInfo {
            name: row.get(0),
            is_current: row.get(1),
            can_connect: row.get(2),
        })
        .collect())
}

/// `None` for catalog rows that are not table constraints. PostgreSQL 18 stores
/// NOT NULL as a constraint (`n`), which the navigator shows as column metadata.
fn constraint_kind(contype: &str) -> Option<ConstraintKind> {
    match contype {
        "p" => Some(ConstraintKind::PrimaryKey),
        "f" => Some(ConstraintKind::ForeignKey),
        "u" => Some(ConstraintKind::Unique),
        "c" => Some(ConstraintKind::Check),
        "x" => Some(ConstraintKind::Exclusion),
        _ => None,
    }
}

/// The definition of one overload. Overloads share a name, so the identity argument list is
/// part of the match. Every value goes through the shared literal quoting.
pub fn function_definition_sql(schema: &str, name: &str, identity_arguments: &str) -> String {
    format!(
        "SELECT pg_get_functiondef(p.oid) AS definition \
         FROM pg_proc p \
         JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE p.proname = {} AND n.nspname = {} \
           AND pg_get_function_identity_arguments(p.oid) = {}",
        string_literal(name),
        string_literal(schema),
        string_literal(identity_arguments),
    )
}

#[cfg(test)]
mod tests {
    use tokio::runtime::Runtime;
    use tokio_postgres::NoTls;

    use std::sync::atomic::AtomicBool;

    use super::snapshot::snapshot_settings_match;
    use super::*;

    /// Creates 20 tables. Committed rather than rolled back: the loader opens its own snapshot
    /// transaction, so the probe cannot sit inside one. The test drops it again.
    const PROBE_SQL: &str = "DROP SCHEMA IF EXISTS pgblade_query_probe CASCADE; \
         CREATE SCHEMA pgblade_query_probe; \
         DO $$ BEGIN \
             FOR i IN 1..20 LOOP \
                 EXECUTE format('CREATE TABLE pgblade_query_probe.t%s (id bigint PRIMARY KEY, value text)', i); \
             END LOOP; \
         END $$;";

    async fn connect_test_client() -> Option<Client> {
        match tokio_postgres::Config::new()
            .host("127.0.0.1")
            .port(15432)
            .user("pgblade_test")
            .password("pgblade_test")
            .dbname("pgblade_test")
            .connect(NoTls)
            .await
        {
            Ok((client, connection)) => {
                tokio::spawn(async move {
                    if let Err(error) = connection.await {
                        eprintln!("test connection closed: {error}");
                    }
                });
                Some(client)
            }
            Err(error) => {
                let required =
                    std::env::var("PGBLADE_REQUIRE_TEST_DB").is_ok_and(|value| !value.is_empty());
                assert!(
                    !required,
                    "test database is required (PGBLADE_REQUIRE_TEST_DB is set) but unreachable: {error}"
                );
                eprintln!(
                    "SKIPPING: test database not available. Run: script/pgblade-test-db start"
                );
                None
            }
        }
    }

    #[test]
    fn schema_tree_issues_the_same_queries_for_a_larger_database() {
        let runtime = Runtime::new().expect("test runtime");
        let Some(client) = runtime.block_on(connect_test_client()) else {
            return;
        };

        runtime.block_on(async {
            let (baseline, baseline_issued) =
                fetch_schema_tree_counted(&client, &AtomicBool::new(false))
                    .await
                    .expect("baseline tree should load");
            assert_eq!(baseline_issued, SCHEMA_TREE_QUERY_COUNT);
            assert!(!baseline.schemas.is_empty());

            client
                .batch_execute(PROBE_SQL)
                .await
                .expect("probe objects should be created");
            let grown = fetch_schema_tree_counted(&client, &AtomicBool::new(false)).await;
            client
                .batch_execute("DROP SCHEMA pgblade_query_probe CASCADE")
                .await
                .expect("probe schema should be dropped");

            let (grown, grown_issued) = grown.expect("grown tree should load");
            assert_eq!(grown_issued, SCHEMA_TREE_QUERY_COUNT);
            let probe = grown
                .schemas
                .iter()
                .find(|entry| entry.info.name == "pgblade_query_probe")
                .expect("probe schema should be in the tree");
            assert_eq!(probe.tables.len(), 20);
            assert!(probe.tables.iter().all(|table| table.columns.len() == 2));
            assert!(
                probe
                    .tables
                    .iter()
                    .all(|table| table.constraints.len() == 1)
            );
        });
    }

    #[test]
    fn snapshot_must_be_repeatable_read_and_read_only() {
        assert!(snapshot_settings_match("repeatable read", "on"));
        assert!(!snapshot_settings_match("read committed", "on"));
        assert!(!snapshot_settings_match("repeatable read", "off"));
    }

    #[test]
    fn only_a_concurrent_catalog_drop_is_retried() {
        let details = |code: &str, message: &str| {
            QueryError::Postgres(Box::new(pgblade_core::error::PostgresErrorDetails {
                code: code.to_string(),
                severity: "ERROR".to_string(),
                message: message.to_string(),
                detail: None,
                hint: None,
                position: None,
            }))
        };
        assert!(is_concurrent_catalog_change(&details(
            "XX000",
            "could not open relation with OID 33447"
        )));
        assert!(!is_concurrent_catalog_change(&details(
            "XX000",
            "some other internal error"
        )));
        assert!(!is_concurrent_catalog_change(&details(
            "42P01",
            "could not open relation with OID 1"
        )));
        assert!(!is_concurrent_catalog_change(&QueryError::Other {
            message: "could not open relation with OID 1".to_string(),
        }));
    }

    #[test]
    fn constraint_kind_skips_not_null_and_other_catalog_rows() {
        assert_eq!(constraint_kind("p"), Some(ConstraintKind::PrimaryKey));
        assert_eq!(constraint_kind("c"), Some(ConstraintKind::Check));
        assert_eq!(constraint_kind("n"), None);
        assert_eq!(constraint_kind("t"), None);
    }

    /// One trigger on two events. Committed, and dropped by the test, for the same reason as `PROBE_SQL`.
    const TRIGGER_PROBE_SQL: &str = "DROP SCHEMA IF EXISTS pgblade_trigger_probe CASCADE; \
         CREATE SCHEMA pgblade_trigger_probe; \
         CREATE TABLE pgblade_trigger_probe.events (id bigint PRIMARY KEY, value text); \
         CREATE FUNCTION pgblade_trigger_probe.touch() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN RETURN NEW; END $$; \
         CREATE TRIGGER events_touch AFTER INSERT OR UPDATE ON pgblade_trigger_probe.events \
             FOR EACH ROW EXECUTE FUNCTION pgblade_trigger_probe.touch();";

    #[test]
    fn multi_event_trigger_is_one_entry_with_joined_events() {
        let runtime = Runtime::new().expect("test runtime");
        let Some(client) = runtime.block_on(connect_test_client()) else {
            return;
        };

        runtime.block_on(async {
            client
                .batch_execute(TRIGGER_PROBE_SQL)
                .await
                .expect("trigger probe should be created");
            let tree = fetch_schema_tree(&client, &AtomicBool::new(false)).await;
            client
                .batch_execute("DROP SCHEMA pgblade_trigger_probe CASCADE")
                .await
                .expect("trigger probe schema should be dropped");

            let tree = tree.expect("tree should load");
            let schema = tree
                .schemas
                .iter()
                .find(|entry| entry.info.name == "pgblade_trigger_probe")
                .expect("probe schema");
            let events = schema
                .tables
                .iter()
                .find(|table| table.info.name == "events")
                .expect("events table");
            assert_eq!(events.triggers.len(), 1);
            let trigger = &events.triggers[0];
            assert_eq!(trigger.name, "events_touch");
            assert_eq!(trigger.timing, "AFTER");
            assert_eq!(trigger.event, "INSERT OR UPDATE");
        });
    }
}
