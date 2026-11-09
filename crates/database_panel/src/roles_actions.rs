use crate::{
    connection_panel, execute_system_query, get_sql_from_editor, insert_into_editor,
    run_metadata_for_editor,
};
use editor::Editor;
use gpui::{Context, Window};
use workspace::Workspace;

// ---------------------------------------------------------------------------
// Server Administration Actions
// ---------------------------------------------------------------------------

/// Insert a CREATE ROLE template into the active editor.
pub(crate) fn create_role_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "-- Create a new role\n\
        CREATE ROLE role_name WITH\n\
        \tLOGIN\n\
        \tPASSWORD 'secure_password'\n\
        \tCONNECTION LIMIT 10\n\
        \tVALID UNTIL '2027-01-01'\n\
        \tIN ROLE parent_role;\n\n\
        -- Common role options:\n\
        -- SUPERUSER | NOSUPERUSER\n\
        -- CREATEDB | NOCREATEDB\n\
        -- CREATEROLE | NOCREATEROLE\n\
        -- INHERIT | NOINHERIT\n\
        -- REPLICATION | NOREPLICATION\n\
        -- BYPASSRLS | NOBYPASSRLS";
    insert_into_editor(workspace, sql, window, cx);
}

/// Insert an ALTER ROLE template for the selected role name.
pub(crate) fn alter_role_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(active_item) = workspace.active_item(cx) else {
        return;
    };
    let Some(editor) = active_item.act_as::<Editor>(cx) else {
        return;
    };
    let Some(selected) = get_sql_from_editor(&editor, cx) else {
        return;
    };
    let role = selected.trim();
    let role_sql = connection_panel::quoted_identifier(role);

    let sql = format!(
        "-- Alter role {role_sql}\n\
         ALTER ROLE {role_sql} WITH PASSWORD 'new_password';\n\
         ALTER ROLE {role_sql} WITH CONNECTION LIMIT 20;\n\
         ALTER ROLE {role_sql} WITH VALID UNTIL '2027-12-31';\n\n\
         -- Grant/revoke capabilities\n\
         ALTER ROLE {role_sql} CREATEDB;\n\
         ALTER ROLE {role_sql} NOCREATEDB;\n\
         ALTER ROLE {role_sql} CREATEROLE;\n\
         ALTER ROLE {role_sql} NOCREATEROLE;\n\n\
         -- Rename\n\
         ALTER ROLE {role_sql} RENAME TO new_name;\n\n\
         -- Drop (must reassign owned objects first)\n\
         -- REASSIGN OWNED BY {role_sql} TO postgres;\n\
         -- DROP OWNED BY {role_sql};\n\
         -- DROP ROLE {role_sql};"
    );
    insert_into_editor(workspace, &sql, window, cx);
}

/// Show role memberships across all non-system roles.
pub(crate) fn role_memberships_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        r.rolname AS role, \
        m.rolname AS member_of, \
        g.rolname AS granted_by, \
        am.admin_option \
    FROM pg_auth_members am \
    JOIN pg_roles r ON r.oid = am.member \
    JOIN pg_roles m ON m.oid = am.roleid \
    LEFT JOIN pg_roles g ON g.oid = am.grantor \
    WHERE r.rolname NOT LIKE 'pg_%' \
    ORDER BY r.rolname, m.rolname";
    execute_system_query(workspace, "Role memberships", sql, window, cx);
}

/// Show permissions for the selected role on all objects.
pub(crate) fn role_permissions_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(active_item) = workspace.active_item(cx) else {
        return;
    };
    let Some(editor) = active_item.act_as::<Editor>(cx) else {
        return;
    };
    let Some(selected) = get_sql_from_editor(&editor, cx) else {
        return;
    };
    let role = connection_panel::sql_string_literal(selected.trim());

    let sql = format!(
        "SELECT \
            table_schema AS schema, \
            table_name AS object, \
            string_agg(privilege_type, ', ' ORDER BY privilege_type) AS privileges \
        FROM information_schema.table_privileges \
        WHERE grantee = {role} \
        GROUP BY table_schema, table_name \
        ORDER BY table_schema, table_name"
    );
    run_metadata_for_editor(
        workspace,
        &editor,
        &sql,
        role_permissions_action,
        window,
        cx,
    );
}

/// Insert a CREATE DATABASE template into the active editor.
pub(crate) fn create_database_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "-- Create a new database\n\
        CREATE DATABASE new_database\n\
        \tWITH\n\
        \tOWNER = postgres\n\
        \tENCODING = 'UTF8'\n\
        \tLC_COLLATE = 'en_US.UTF-8'\n\
        \tLC_CTYPE = 'en_US.UTF-8'\n\
        \tTEMPLATE = template0\n\
        \tCONNECTION LIMIT = -1;\n\n\
        -- Add comment\n\
        COMMENT ON DATABASE new_database IS 'Description here';";
    insert_into_editor(workspace, sql, window, cx);
}

/// Show database activity summary from pg_stat_database.
pub(crate) fn database_activity_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        datname AS database, \
        numbackends AS connections, \
        xact_commit AS commits, \
        xact_rollback AS rollbacks, \
        blks_read AS disk_reads, \
        blks_hit AS cache_hits, \
        CASE WHEN blks_read + blks_hit > 0 \
            THEN round(100.0 * blks_hit / (blks_read + blks_hit), 2) \
            ELSE 0 END AS cache_hit_pct, \
        tup_returned AS rows_returned, \
        tup_fetched AS rows_fetched, \
        tup_inserted AS rows_inserted, \
        tup_updated AS rows_updated, \
        tup_deleted AS rows_deleted, \
        conflicts, \
        deadlocks, \
        temp_files, \
        pg_size_pretty(temp_bytes) AS temp_bytes, \
        stats_reset \
    FROM pg_stat_database \
    WHERE datname NOT LIKE 'template%' \
    ORDER BY numbackends DESC";
    execute_system_query(workspace, "Database activity", sql, window, cx);
}

/// Insert a CREATE SCHEMA template into the active editor.
pub(crate) fn create_schema_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "-- Create a new schema\n\
        CREATE SCHEMA IF NOT EXISTS schema_name\n\
        \tAUTHORIZATION owner_role;\n\n\
        -- Set default privileges for the schema\n\
        ALTER DEFAULT PRIVILEGES IN SCHEMA schema_name\n\
        \tGRANT SELECT ON TABLES TO read_role;\n\
        ALTER DEFAULT PRIVILEGES IN SCHEMA schema_name\n\
        \tGRANT INSERT, UPDATE, DELETE ON TABLES TO write_role;\n\
        ALTER DEFAULT PRIVILEGES IN SCHEMA schema_name\n\
        \tGRANT USAGE ON SEQUENCES TO write_role;\n\n\
        -- Grant usage on the schema\n\
        GRANT USAGE ON SCHEMA schema_name TO read_role;\n\
        GRANT ALL ON SCHEMA schema_name TO write_role;";
    insert_into_editor(workspace, sql, window, cx);
}

/// Show ownership of all user objects (tables, views, sequences).
pub(crate) fn object_ownership_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sql = "SELECT \
        n.nspname AS schema, \
        c.relname AS object_name, \
        CASE c.relkind \
            WHEN 'r' THEN 'table' \
            WHEN 'v' THEN 'view' \
            WHEN 'm' THEN 'materialized view' \
            WHEN 'S' THEN 'sequence' \
            WHEN 'i' THEN 'index' \
        END AS type, \
        pg_catalog.pg_get_userbyid(c.relowner) AS owner \
    FROM pg_catalog.pg_class c \
    JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
    WHERE n.nspname NOT IN ('pg_catalog', 'information_schema', 'pg_toast') \
        AND c.relkind IN ('r', 'v', 'm', 'S') \
    ORDER BY n.nspname, c.relkind, c.relname";
    execute_system_query(workspace, "Object ownership", sql, window, cx);
}

/// Insert a REASSIGN OWNED / transfer ownership template for the selected role.
pub(crate) fn transfer_ownership_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(active_item) = workspace.active_item(cx) else {
        return;
    };
    let Some(editor) = active_item.act_as::<Editor>(cx) else {
        return;
    };
    let Some(selected) = get_sql_from_editor(&editor, cx) else {
        return;
    };
    let role = selected.trim();
    let role_sql = connection_panel::quoted_identifier(role);

    let sql = format!(
        "-- Transfer all objects owned by {role_sql}\n\n\
         -- Reassign all objects to a new owner\n\
         REASSIGN OWNED BY {role_sql} TO new_owner;\n\n\
         -- Or transfer specific objects:\n\
         -- ALTER TABLE table_name OWNER TO new_owner;\n\
         -- ALTER VIEW view_name OWNER TO new_owner;\n\
         -- ALTER SEQUENCE seq_name OWNER TO new_owner;\n\
         -- ALTER FUNCTION func_name() OWNER TO new_owner;\n\
         -- ALTER SCHEMA schema_name OWNER TO new_owner;\n\
         -- ALTER DATABASE db_name OWNER TO new_owner;"
    );
    insert_into_editor(workspace, &sql, window, cx);
}
