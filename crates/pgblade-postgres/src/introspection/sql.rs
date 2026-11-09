/// Excludes system schemas and every session's temporary schemas. `_` is
/// escaped because LIKE would otherwise match any character.
macro_rules! user_schema_filter {
    ($column:literal) => {
        concat!(
            $column,
            " NOT IN ('pg_catalog', 'information_schema', 'pg_toast') AND ",
            $column,
            " NOT LIKE 'pg\\_temp\\_%' AND ",
            $column,
            " NOT LIKE 'pg\\_toast\\_temp\\_%'"
        )
    };
}

pub(super) const SCHEMAS_SQL: &str = concat!(
    "SELECT schema_name::text, \
            CASE WHEN schema_name = current_schema() THEN true ELSE false END as is_default \
     FROM information_schema.schemata \
     WHERE ",
    user_schema_filter!("schema_name::text"),
    " ORDER BY schema_name"
);

pub(super) const SCHEMA_SNAPSHOT_BEGIN_SQL: &str =
    "BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY";
pub(super) const SNAPSHOT_SETTINGS_SQL: &str =
    "SELECT current_setting('transaction_isolation'), current_setting('transaction_read_only')";

pub(super) const RELATIONS_SQL: &str = concat!(
    "SELECT n.nspname::text, c.relname::text, c.relkind::text, c.reltuples::bigint \
     FROM pg_class c \
     JOIN pg_namespace n ON n.oid = c.relnamespace \
     WHERE ",
    user_schema_filter!("n.nspname::text"),
    " AND c.relkind IN ('r', 'v', 'm', 'p') \
     ORDER BY n.nspname, c.relkind, c.relname"
);

/// Read from pg_attribute rather than information_schema.columns, which leaves
/// out materialized views. Columns: schema, relation, column, type, nullable,
/// default, attnum, primary key, identity, identity always, generated.
pub(super) const COLUMNS_SQL: &str = concat!(
    "SELECT n.nspname::text, c.relname::text, a.attname::text, \
            format_type(a.atttypid, a.atttypmod), NOT a.attnotnull, \
            pg_get_expr(d.adbin, d.adrelid), a.attnum::int, \
            EXISTS ( \
                SELECT 1 FROM pg_constraint con \
                WHERE con.conrelid = c.oid AND con.contype = 'p' AND a.attnum = ANY(con.conkey) \
            ), \
            a.attidentity IN ('a', 'd'), a.attidentity = 'a', a.attgenerated = 's' \
     FROM pg_attribute a \
     JOIN pg_class c ON c.oid = a.attrelid \
     JOIN pg_namespace n ON n.oid = c.relnamespace \
     LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
     WHERE c.relkind IN ('r', 'v', 'm', 'p', 'f') \
         AND a.attnum > 0 AND NOT a.attisdropped \
         AND ",
    user_schema_filter!("n.nspname::text"),
    " ORDER BY n.nspname, c.relname, a.attnum"
);

/// Columns: schema, table, constraint, contype, columns.
pub(super) const CONSTRAINTS_SQL: &str = concat!(
    "SELECT n.nspname::text, rel.relname::text, con.conname::text, con.contype::text, \
            array_agg(att.attname::text ORDER BY u.ord)::text[] \
     FROM pg_constraint con \
     JOIN pg_class rel ON rel.oid = con.conrelid \
     JOIN pg_namespace n ON n.oid = rel.relnamespace \
     CROSS JOIN LATERAL unnest(con.conkey) WITH ORDINALITY AS u(attnum, ord) \
     JOIN pg_attribute att ON att.attrelid = rel.oid AND att.attnum = u.attnum \
     WHERE ",
    user_schema_filter!("n.nspname::text"),
    " GROUP BY n.nspname, rel.relname, con.conname, con.contype \
     ORDER BY n.nspname, rel.relname, con.conname"
);

/// Columns: schema, table, constraint, columns, referenced table, referenced columns.
pub(super) const FOREIGN_KEYS_SQL: &str = concat!(
    "SELECT n.nspname::text, rel.relname::text, con.conname::text, \
            array_agg(att.attname::text ORDER BY u.ord)::text[], \
            fref.relname::text, \
            array_agg(fatt.attname::text ORDER BY u.ord)::text[] \
     FROM pg_constraint con \
     JOIN pg_class rel ON rel.oid = con.conrelid \
     JOIN pg_namespace n ON n.oid = rel.relnamespace \
     JOIN pg_class fref ON fref.oid = con.confrelid \
     CROSS JOIN LATERAL unnest(con.conkey, con.confkey) WITH ORDINALITY AS u(attnum, fattnum, ord) \
     JOIN pg_attribute att ON att.attrelid = rel.oid AND att.attnum = u.attnum \
     JOIN pg_attribute fatt ON fatt.attrelid = fref.oid AND fatt.attnum = u.fattnum \
     WHERE con.contype = 'f' AND ",
    user_schema_filter!("n.nspname::text"),
    " GROUP BY n.nspname, rel.relname, con.conname, fref.relname \
     ORDER BY n.nspname, rel.relname, con.conname"
);

/// Columns: schema, table, index, is_unique, access method, columns.
/// Each index column is rendered by `pg_get_indexdef`, so an expression key such as `lower(email)`
/// is listed as written; a plain attnum join would drop expression keys (attnum 0).
///
/// `pg_get_indexdef` answers from the current catalog, not the statement snapshot, so it returns
/// NULL for an index another session dropped after the snapshot. Those keys are filtered out
/// because the reader cannot represent NULL.
pub(super) const INDEXES_SQL: &str = concat!(
    "SELECT n.nspname::text, t.relname::text, i.relname::text, \
            ix.indisunique, am.amname::text, \
            array_agg(key.definition ORDER BY key.position)::text[] \
     FROM pg_index ix \
     JOIN pg_class t ON t.oid = ix.indrelid \
     JOIN pg_class i ON i.oid = ix.indexrelid \
     JOIN pg_namespace n ON n.oid = t.relnamespace \
     JOIN pg_am am ON am.oid = i.relam \
     CROSS JOIN LATERAL generate_series(1, ix.indnkeyatts::int) AS k(position) \
     CROSS JOIN LATERAL (SELECT k.position, pg_get_indexdef(ix.indexrelid, k.position, true) AS definition) key \
     WHERE key.definition IS NOT NULL AND ",
    user_schema_filter!("n.nspname::text"),
    " GROUP BY n.nspname, t.relname, i.relname, ix.indisunique, am.amname \
     ORDER BY n.nspname, t.relname, i.relname"
);

/// information_schema.triggers has one row per event, so events are joined here.
/// Columns: schema, table, trigger, timing, events.
pub(super) const TRIGGERS_SQL: &str = concat!(
    "SELECT trigger_schema::text, event_object_table::text, trigger_name::text, \
            action_timing::text, \
            string_agg(event_manipulation::text, ' OR ' ORDER BY event_manipulation::text)::text \
     FROM information_schema.triggers \
     WHERE ",
    user_schema_filter!("trigger_schema::text"),
    " GROUP BY trigger_schema, event_object_table, trigger_name, action_timing \
     ORDER BY trigger_schema, event_object_table, trigger_name"
);

/// Columns: function, schema, arguments, return type, language (see `function_from_row`).
pub(super) const FUNCTIONS_SQL: &str = concat!(
    "SELECT p.proname::text, n.nspname::text, \
            pg_get_function_identity_arguments(p.oid), pg_get_function_result(p.oid), l.lanname::text \
     FROM pg_proc p \
     JOIN pg_namespace n ON n.oid = p.pronamespace \
     JOIN pg_language l ON l.oid = p.prolang \
     WHERE ",
    user_schema_filter!("n.nspname::text"),
    " AND p.prokind IN ('f', 'p') \
     AND pg_get_function_identity_arguments(p.oid) IS NOT NULL \
     ORDER BY n.nspname, p.proname"
);

/// Columns: schema, sequence, data type.
pub(super) const SEQUENCES_SQL: &str = concat!(
    "SELECT schemaname::text, sequencename::text, data_type::text \
     FROM pg_sequences \
     WHERE ",
    user_schema_filter!("schemaname::text"),
    " ORDER BY schemaname, sequencename"
);
