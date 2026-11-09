use crate::connection_form::DEFAULT_SSL_MODE;
use crate::connection_registry::ConnectionRegistry;
use crate::editor_binding::EditorKey;
use crate::navigator_key::NodeKey;
use anyhow::Context as _;
use editor::Editor;
use gpui::*;
use pgblade_core::connection::{ConnectionId, ConnectionProfile, Environment, SshAuth, SslMode};
use pgblade_core::driver::DatabaseSession;
use pgblade_core::schema::{DatabaseInfo, SchemaTree};
use pgblade_core::ssh::SshTunnel;
use pgblade_core::storage::StorageManager;
use pgblade_core::storage::connections::UnreadableConnection;
use pgblade_postgres::PostgresDriver;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::runtime::Runtime;
use ui::prelude::*;
use ui::{IconName, Label, LabelSize};
use workspace::Workspace;
use workspace::dock::{DockPosition, Panel, PanelEvent};

mod bindings;
mod catalog;
mod close;
mod connect;
mod ddl;
mod form;
mod form_render;
mod health;
mod navigator_frame;
mod profiles;
mod queries;
mod row_actions;
mod selection;
mod sql;
mod transactions;
mod tree_connections;
mod tree_rows;
pub(crate) use self::sql::{
    escape_sql_like, index_method_sql, join_quoted_parts, qualified_name_parts, qualified_name_sql,
    qualified_table_name, quoted_identifier, sanitized_name_part, schema_and_table_literals,
    sql_string_literal, table_ddl, table_kind,
};

actions!(database_panel, [ToggleFocus, AddConnection]);

/// Storage and the database runtime, opened before the panel is created so a
/// failure can be shown to the user instead of crashing the workspace.
pub struct PanelServices {
    storage: StorageManager,
    runtime: Arc<Runtime>,
}

impl PanelServices {
    pub fn open() -> anyhow::Result<Self> {
        let storage = StorageManager::init().context("could not open the local database")?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("could not start the database runtime")?;
        Ok(Self {
            storage,
            runtime: Arc::new(runtime),
        })
    }
}

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
        workspace.toggle_panel_focus::<ConnectionPanel>(window, cx);
    });
}

pub(crate) const NOT_CONNECTED_MESSAGE: &str =
    "No connection for this editor. Connect one in the navigator, then pick it in the status bar.";

/// Runs an editor action once the connection it waits for has opened.
pub(crate) type RerunAction = Box<dyn FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>)>;

/// An editor action that waits for its closed connection. It runs only if the same editor is
/// still active when the connection opens.
struct PendingAction {
    window: AnyWindowHandle,
    editor: EditorKey,
    rerun: RerunAction,
    /// The connection the action runs on. It is bound to the editor before the action reruns,
    /// so the rerun cannot fall back to whatever connection is selected by then.
    target: ConnectionId,
}

/// One open connection, keyed by its profile id in `ConnectionPanel::connections`.
struct ActiveConnection {
    profile: ConnectionProfile,
    session: Arc<dyn DatabaseSession>,
    // Mirrors the session's mode; the session is switched whenever this changes
    auto_commit: bool,
    // Never read: held so the ssh process lives until this connection is dropped
    _ssh_tunnel: Option<SshTunnel>,
    schema_tree: Option<SchemaTree>,
    // Why the last schema load failed; shown under the connection node
    schema_error: Option<String>,
    // The databases on the server, listed under the "Databases" group
    databases: Option<Vec<DatabaseInfo>>,
    database_error: Option<String>,
    // The saved connection this one was derived from, for a database opened from the navigator
    parent: Option<ConnectionId>,
    connected_at: std::time::Instant,
    // Background loops; dropping a task cancels its loop
    health_check_task: Option<Task<()>>,
    schema_task: Option<Task<()>>,
    databases_task: Option<Task<()>>,
}

pub struct ConnectionPanel {
    focus_handle: FocusHandle,
    active: bool,
    saved_connections: Vec<ConnectionProfile>,
    // Saved rows that could not be loaded; listed so they can be deleted
    unreadable_connections: Vec<UnreadableConnection>,
    show_form: bool,
    // Form editors
    host_editor: Entity<Editor>,
    port_editor: Entity<Editor>,
    database_editor: Entity<Editor>,
    username_editor: Entity<Editor>,
    password_editor: Entity<Editor>,
    name_editor: Entity<Editor>,
    ssl_root_cert_editor: Entity<Editor>,
    url_editor: Entity<Editor>,
    form_environment: Environment,
    form_ssl_mode: SslMode,
    form_read_only: bool,
    // True while the form holds a copy of a saved profile; the copy must not
    // overwrite the original when saved
    form_is_copy: bool,
    // SSH tunnel form fields
    ssh_enabled: bool,
    ssh_host_editor: Entity<Editor>,
    ssh_port_editor: Entity<Editor>,
    ssh_username_editor: Entity<Editor>,
    ssh_key_editor: Entity<Editor>,
    ssh_auth: SshAuth,
    // Storage
    storage: StorageManager,
    // Database connection
    runtime: Arc<Runtime>,
    driver: PostgresDriver,
    connections: ConnectionRegistry<ActiveConnection>,
    expanded_nodes: HashSet<NodeKey>,
    // Workspace reference for cross-panel communication
    workspace: WeakEntity<Workspace>,
    // Error message to display in the panel
    error_message: Option<String>,
    // When editing an existing connection, holds the original ID
    editing_connection_id: Option<pgblade_core::connection::ConnectionId>,
    // Connections whose keychain password was written by the user this session;
    // startup migration must not overwrite them with legacy values
    user_written_connection_ids: HashSet<pgblade_core::connection::ConnectionId>,
    // Which connection each editor runs its actions on
    editor_bindings: HashMap<EditorKey, ConnectionId>,
    // The editor the workspace is showing, if any
    active_editor: Option<EditorKey>,
    // Actions waiting for a closed connection; a key here means that connect is in flight
    pending_actions: HashMap<ConnectionId, PendingAction>,
    // Connections whose connect task has not finished; a second connect is refused
    connecting: HashSet<ConnectionId>,
    // Connections whose stored password is being read before the connect starts
    reading_passwords: HashSet<ConnectionId>,
}

impl ConnectionPanel {
    pub fn new(
        workspace: WeakEntity<Workspace>,
        services: PanelServices,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let PanelServices { storage, runtime } = services;

        let host_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("localhost", window, cx);
            editor.set_text("localhost", window, cx);
            editor
        });

        let port_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("5432", window, cx);
            editor.set_text("5432", window, cx);
            editor
        });

        let database_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("database name", window, cx);
            editor
        });

        let username_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("postgres", window, cx);
            editor.set_text("postgres", window, cx);
            editor
        });

        let password_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("password", window, cx);
            editor.set_masked(true, cx);
            editor
        });

        let name_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("defaults to database@host", window, cx);
            editor
        });

        let ssl_root_cert_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("/path/to/root.crt", window, cx);
            editor
        });

        let url_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_masked(true, cx);
            editor.set_placeholder_text(
                "postgres://user:password@host:5432/db?sslmode=require",
                window,
                cx,
            );
            editor
        });

        let ssh_host_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("ssh.example.com", window, cx);
            editor
        });

        let ssh_port_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("22", window, cx);
            editor.set_text("22", window, cx);
            editor
        });

        let ssh_username_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("username", window, cx);
            editor
        });

        let ssh_key_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("~/.ssh/id_rsa", window, cx);
            editor
        });

        let driver = PostgresDriver::new(runtime.clone());

        let mut panel = Self {
            focus_handle: cx.focus_handle(),
            active: false,
            saved_connections: Vec::new(),
            unreadable_connections: Vec::new(),
            show_form: false,
            host_editor,
            port_editor,
            database_editor,
            username_editor,
            password_editor,
            name_editor,
            ssl_root_cert_editor,
            url_editor,
            form_environment: Environment::Local,
            form_ssl_mode: DEFAULT_SSL_MODE,
            form_read_only: false,
            form_is_copy: false,
            ssh_enabled: false,
            ssh_host_editor,
            ssh_port_editor,
            ssh_username_editor,
            ssh_key_editor,
            ssh_auth: SshAuth::Agent,
            storage,
            runtime,
            driver,
            connections: ConnectionRegistry::default(),
            expanded_nodes: HashSet::new(),
            workspace,
            error_message: None,
            editing_connection_id: None,
            user_written_connection_ids: HashSet::new(),
            editor_bindings: HashMap::new(),
            active_editor: None,
            pending_actions: HashMap::new(),
            connecting: HashSet::new(),
            reading_passwords: HashSet::new(),
        };
        panel.reload_saved_connections(cx);
        panel.load_editor_bindings(cx);
        panel.start_legacy_password_migration(cx);
        panel
    }

    /// Shows an error in the panel until the next action clears it.
    pub fn report_error(&mut self, message: String, cx: &mut Context<Self>) {
        tracing::error!("{message}");
        self.error_message = Some(message);
        cx.notify();
    }

    /// Runs `action` on the panel behind a menu entry, if the panel still exists.
    fn run_on_panel(
        handle: &WeakEntity<Self>,
        window: &mut Window,
        cx: &mut App,
        action: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>),
    ) {
        if let Some(panel) = handle.upgrade() {
            panel.update(cx, |panel, cx| action(panel, window, cx));
        }
    }
}

impl Focusable for ConnectionPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for ConnectionPanel {}

impl Render for ConnectionPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut panel = div()
            .id("connection-panel")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(self.render_header(cx));

        // Show error/success message if present
        if let Some(msg) = &self.error_message {
            let is_success = msg.starts_with("Connection successful") || msg.starts_with("Testing");
            let bg = if is_success {
                cx.theme().status().success_background
            } else {
                cx.theme().status().error_background
            };
            let border = if is_success {
                cx.theme().status().success_border
            } else {
                cx.theme().status().error_border
            };
            let text_color = if is_success {
                cx.theme().status().success
            } else {
                cx.theme().status().error
            };
            panel = panel.child(
                div()
                    .mx_2()
                    .mb_2()
                    .p_2()
                    .rounded_sm()
                    .bg(bg)
                    .border_1()
                    .border_color(border)
                    .text_xs()
                    .text_color(text_color)
                    .child(msg.clone()),
            );
        }

        // Connection info bar (shown when connected, before schema tree)
        if let Some(profile) = self.active_profile() {
            let uptime = self
                .active_connection()
                .map(|connection| connection.connected_at)
                .map(|t| {
                    let secs = t.elapsed().as_secs();
                    if secs < 60 {
                        format!("{}s", secs)
                    } else if secs < 3600 {
                        format!("{}m", secs / 60)
                    } else {
                        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
                    }
                })
                .unwrap_or_default();

            let host_line = if uptime.is_empty() {
                format!("{}:{}", profile.host, profile.port)
            } else {
                format!("{}:{} | {}", profile.host, profile.port, uptime)
            };

            panel = panel.child(
                v_flex()
                    .px_2()
                    .py_1()
                    .gap_0p5()
                    .border_b_1()
                    .border_color(cx.theme().colors().border)
                    .child(
                        Label::new(host_line)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new(format!("{} / {}", profile.database, profile.username))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
            );
        }

        if self.show_form {
            panel = panel.child(self.render_form(cx));
        } else {
            if self.active_connection().is_some() {
                panel = panel.child(self.render_toolbar(cx));
            }
            panel = panel.child(
                div()
                    .id("navigator")
                    .flex_1()
                    .overflow_y_scroll()
                    .py_1()
                    .child(self.render_navigator(cx)),
            );
        }
        panel
    }
}

impl Panel for ConnectionPanel {
    fn persistent_name() -> &'static str {
        "DatabasePanel"
    }

    fn panel_key() -> &'static str {
        "DatabasePanel"
    }

    fn position(&self, _window: &Window, _cx: &App) -> DockPosition {
        DockPosition::Left
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }

    fn set_position(
        &mut self,
        _position: DockPosition,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    fn default_size(&self, _window: &Window, _cx: &App) -> Pixels {
        px(280.)
    }

    fn icon(&self, _window: &Window, _cx: &App) -> Option<ui::IconName> {
        Some(IconName::DatabaseZap)
    }

    fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
        Some("Database Panel")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        4
    }

    fn starts_open(&self, _window: &Window, _cx: &App) -> bool {
        false
    }

    fn set_active(&mut self, active: bool, _window: &mut Window, _cx: &mut Context<Self>) {
        self.active = active;
    }
}

#[cfg(test)]
mod tests {
    use super::close::{ClosePrompt, next_close_prompt};
    use super::connect::{
        LegacyPasswordMigration, connect_in_flight, legacy_password_migrations,
        reserve_password_read,
    };
    use super::sql::{qualified_name_sql, schema_and_table_literals, sql_string_literal};
    use pgblade_core::connection::{
        ConnectionId, ConnectionProfile, Environment, SshConfig, SslMode,
    };
    use pgblade_core::storage::LegacyPassword;
    use std::collections::HashSet;

    #[test]
    fn qualified_name_quotes_each_part_of_a_schema_table_pair() {
        assert_eq!(
            qualified_name_sql("public.users").as_deref(),
            Some("\"public\".\"users\"")
        );
    }

    #[test]
    fn qualified_name_keeps_quoted_parts_that_contain_dots_and_spaces() {
        assert_eq!(
            qualified_name_sql("\"My Schema\".\"my.table\"").as_deref(),
            Some("\"My Schema\".\"my.table\"")
        );
    }

    #[test]
    fn qualified_name_quotes_a_bare_name() {
        assert_eq!(qualified_name_sql("users").as_deref(), Some("\"users\""));
    }

    #[test]
    fn qualified_name_unescapes_doubled_quotes_before_quoting_again() {
        assert_eq!(
            qualified_name_sql("\"a\"\"b\".c").as_deref(),
            Some("\"a\"\"b\".\"c\"")
        );
    }

    #[test]
    fn qualified_name_refuses_empty_and_malformed_input() {
        for input in [
            "", "   ", "a..b", "a.", ".a", "\"\"", "\"open", "a \"b\"", "a.\"b\"x", "a\nb",
            "\"a\rb\"", "a.\nb",
        ] {
            assert_eq!(qualified_name_sql(input), None, "input was: {input:?}");
        }
    }

    #[test]
    fn sql_string_literal_quotes_plain_text() {
        assert_eq!(sql_string_literal("users"), "'users'");
    }

    #[test]
    fn schema_and_table_literals_default_an_unqualified_name_to_current_schema() {
        assert_eq!(
            schema_and_table_literals("users"),
            Some(("current_schema()".to_string(), "'users'".to_string()))
        );
    }

    #[test]
    fn schema_and_table_literals_take_both_parts_of_a_qualified_name() {
        assert_eq!(
            schema_and_table_literals("\"Sales\".o'brien"),
            Some(("'Sales'".to_string(), "'o''brien'".to_string()))
        );
    }

    #[test]
    fn schema_and_table_literals_refuse_three_parts() {
        assert_eq!(schema_and_table_literals("db.public.users"), None);
    }

    #[test]
    fn sql_string_literal_doubles_single_quotes() {
        assert_eq!(sql_string_literal("o'brien"), "'o''brien'");
    }

    #[test]
    fn sql_string_literal_uses_an_escape_string_for_backslashes() {
        assert_eq!(sql_string_literal("a\\b"), "E'a\\\\b'");
    }

    #[test]
    fn sql_string_literal_doubles_quotes_and_backslashes_together() {
        assert_eq!(sql_string_literal("a'\\b"), "E'a''\\\\b'");
    }
    use pgblade_core::error::{PostgresErrorDetails, QueryError};
    use pgblade_core::schema::{ColumnInfo, IndexInfo, TableEntry, TableInfo, TableKind};

    use super::ConnectionPanel;
    use super::health::{HealthOutcome, classify_ping};
    use super::sql::{
        create_index_template_sql, insert_template_sql, select_preview_sql, update_template_sql,
    };
    use crate::connection_form::parse_port;

    fn postgres_error() -> QueryError {
        QueryError::Postgres(Box::new(PostgresErrorDetails {
            code: "57014".to_string(),
            severity: "ERROR".to_string(),
            message: "canceling statement due to statement timeout".to_string(),
            detail: None,
            hint: None,
            position: None,
        }))
    }

    #[test]
    fn successful_ping_is_healthy() {
        assert_eq!(
            classify_ping(Some(Ok(())), false, 0),
            HealthOutcome::Healthy
        );
    }

    #[test]
    fn postgres_error_keeps_the_connection() {
        let outcome = classify_ping(Some(Err(postgres_error())), false, 0);
        assert!(matches!(outcome, HealthOutcome::ServerError(_)));
    }

    #[test]
    fn cancelled_ping_keeps_the_connection() {
        let outcome = classify_ping(Some(Err(QueryError::Cancelled)), false, 0);
        assert!(matches!(outcome, HealthOutcome::ServerError(_)));
    }

    #[test]
    fn transport_failure_marks_the_connection_lost() {
        let outcome = classify_ping(Some(Err(QueryError::NotConnected)), false, 0);
        assert_eq!(outcome, HealthOutcome::Lost);
    }

    #[test]
    fn closed_session_is_lost_even_when_ping_succeeds() {
        assert_eq!(classify_ping(Some(Ok(())), true, 0), HealthOutcome::Lost);
    }

    #[test]
    fn first_ping_timeout_is_tolerated() {
        assert_eq!(classify_ping(None, false, 1), HealthOutcome::TimedOut);
    }

    #[test]
    fn second_consecutive_ping_timeout_marks_the_connection_lost() {
        assert_eq!(classify_ping(None, false, 2), HealthOutcome::Lost);
    }

    fn hostile_columns() -> Vec<String> {
        vec!["co\"l".to_string()]
    }

    #[test]
    fn generated_sql_escapes_hostile_identifiers() {
        let table = "we\"ird";
        let columns = hostile_columns();

        assert_eq!(
            select_preview_sql("pub", table),
            "SELECT *\nFROM \"pub\".\"we\"\"ird\"\nLIMIT 100;\n"
        );
        assert_eq!(
            insert_template_sql("pub", table, &columns),
            "INSERT INTO \"pub\".\"we\"\"ird\" (\"co\"\"l\")\nVALUES ($1);"
        );
        assert_eq!(
            update_template_sql("pub", table, &columns),
            "UPDATE \"pub\".\"we\"\"ird\"\nSET\n    \"co\"\"l\" = $1\nWHERE /* condition */;"
        );
        assert_eq!(
            create_index_template_sql("pub", table, &columns),
            "CREATE INDEX IF NOT EXISTS \"idx_we_ird_co_l\"\n    ON \"pub\".\"we\"\"ird\" (\"co\"\"l\");"
        );
    }

    #[test]
    fn generated_ddl_quotes_hostile_identifiers() {
        let entry = TableEntry {
            info: TableInfo {
                schema: "pub".to_string(),
                name: "we\"ird".to_string(),
                kind: TableKind::Table,
                row_estimate: None,
            },
            columns: vec![ColumnInfo {
                name: "co\"l".to_string(),
                data_type: "text".to_string(),
                nullable: false,
                is_primary_key: true,
                default_value: None,
                ordinal_position: 1,
                identity: false,
                identity_always: false,
                generated: false,
            }],
            constraints: Vec::new(),
            foreign_keys: Vec::new(),
            indexes: vec![IndexInfo {
                name: "ix\"x".to_string(),
                columns: hostile_columns(),
                is_unique: false,
                index_type: "btree".to_string(),
            }],
            triggers: Vec::new(),
        };

        let ddl = ConnectionPanel::generate_ddl(&entry);

        assert!(ddl.contains("CREATE TABLE \"pub\".\"we\"\"ird\" (\n"));
        assert!(ddl.contains("    \"co\"\"l\" text NOT NULL,\n"));
        assert!(ddl.contains("CONSTRAINT \"we\"\"ird_pkey\" PRIMARY KEY (\"co\"\"l\")"));
        assert!(ddl.contains(
            "CREATE INDEX \"ix\"\"x\" ON \"pub\".\"we\"\"ird\" USING btree (\"co\"\"l\");"
        ));
    }

    fn profile_with_id(id: ConnectionId, username: &str) -> ConnectionProfile {
        ConnectionProfile {
            id,
            name: "db@localhost".to_string(),
            host: "localhost".to_string(),
            port: 5432,
            database: "db".to_string(),
            username: username.to_string(),
            environment: Environment::Development,
            ssl_mode: SslMode::Prefer,
            ssl_root_cert: None,
            read_only_default: false,
            ssh: SshConfig::default(),
        }
    }

    #[test]
    fn legacy_password_maps_to_its_profile_credentials() {
        let id = ConnectionId::new();
        let profiles = [profile_with_id(id, "alice")];
        let legacy = [LegacyPassword {
            id,
            password: "s3cret".to_string(),
        }];

        assert_eq!(
            legacy_password_migrations(&profiles, &legacy, &HashSet::new()),
            vec![LegacyPasswordMigration {
                id,
                credentials_url: format!("pgblade://{}", id.0),
                username: "alice".to_string(),
                password: "s3cret".to_string(),
            }]
        );
    }

    #[test]
    fn empty_legacy_password_needs_no_migration() {
        let id = ConnectionId::new();
        let profiles = [profile_with_id(id, "alice")];
        let legacy = [LegacyPassword {
            id,
            password: String::new(),
        }];

        assert!(legacy_password_migrations(&profiles, &legacy, &HashSet::new()).is_empty());
    }

    #[test]
    fn legacy_password_without_profile_is_skipped() {
        let profiles = [profile_with_id(ConnectionId::new(), "alice")];
        let legacy = [LegacyPassword {
            id: ConnectionId::new(),
            password: "s3cret".to_string(),
        }];

        assert!(legacy_password_migrations(&profiles, &legacy, &HashSet::new()).is_empty());
    }

    #[test]
    fn legacy_password_of_a_connection_the_user_rewrote_is_skipped() {
        let rewritten = ConnectionId::new();
        let other = ConnectionId::new();
        let profiles = [
            profile_with_id(rewritten, "alice"),
            profile_with_id(other, "bob"),
        ];
        let legacy = [
            LegacyPassword {
                id: rewritten,
                password: "stale".to_string(),
            },
            LegacyPassword {
                id: other,
                password: "kept".to_string(),
            },
        ];
        let user_written = HashSet::from([rewritten]);

        let migrations = legacy_password_migrations(&profiles, &legacy, &user_written);

        assert_eq!(
            migrations
                .iter()
                .map(|migration| migration.id)
                .collect::<Vec<_>>(),
            vec![other]
        );
    }

    #[test]
    fn connect_is_in_flight_while_its_password_is_read_or_it_connects() {
        let reading_id = ConnectionId::new();
        let connecting_id = ConnectionId::new();
        let idle_id = ConnectionId::new();
        let reading = HashSet::from([reading_id]);
        let connecting = HashSet::from([connecting_id]);

        assert!(connect_in_flight(&connecting, &reading, reading_id));
        assert!(connect_in_flight(&connecting, &reading, connecting_id));
        assert!(!connect_in_flight(&connecting, &reading, idle_id));
    }

    #[test]
    fn password_read_is_reserved_once_until_it_is_released() {
        let id = ConnectionId::new();
        let mut reading = HashSet::new();
        let connecting = HashSet::new();

        assert!(reserve_password_read(&connecting, &mut reading, id));
        assert!(!reserve_password_read(&connecting, &mut reading, id));
        reading.remove(&id);
        assert!(reserve_password_read(&connecting, &mut reading, id));

        let busy = HashSet::from([id]);
        assert!(!reserve_password_read(&busy, &mut HashSet::new(), id));
    }

    #[test]
    fn no_legacy_passwords_means_no_migrations() {
        let profiles = [profile_with_id(ConnectionId::new(), "alice")];

        assert!(legacy_password_migrations(&profiles, &[], &HashSet::new()).is_empty());
    }

    #[test]
    fn empty_port_field_uses_the_default() {
        assert_eq!(parse_port("  ", 5432), Ok(5432));
    }

    #[test]
    fn valid_port_field_is_parsed() {
        assert_eq!(parse_port(" 15432 ", 5432), Ok(15432));
    }

    #[test]
    fn invalid_port_field_is_an_error_not_the_default() {
        assert!(parse_port("54x32", 5432).is_err());
        assert!(parse_port("70000", 5432).is_err());
    }

    #[test]
    fn close_resolves_pending_edits_before_an_open_transaction() {
        assert_eq!(next_close_prompt(true, true), ClosePrompt::PendingEdits);
        assert_eq!(next_close_prompt(true, false), ClosePrompt::PendingEdits);
        assert_eq!(next_close_prompt(false, true), ClosePrompt::OpenTransaction);
        assert_eq!(next_close_prompt(false, false), ClosePrompt::Clear);
    }
}
