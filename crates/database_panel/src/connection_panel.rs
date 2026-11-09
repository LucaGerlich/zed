use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context as _;
use editor::Editor;
use gpui::*;
use tokio::runtime::Runtime;
use ui::prelude::*;
use ui::{
    Button, ButtonStyle, ContextMenu, IconButton, IconName, IconSize, Label, LabelCommon,
    LabelSize, ListItem, ListItemSpacing, Tooltip, right_click_menu,
};
use workspace::Workspace;
use workspace::dock::{DockPosition, Panel, PanelEvent};

use pgblade_core::connection::{
    ConnectionId, ConnectionProfile, Environment, SshAuth, SshConfig, SslMode,
};
use pgblade_core::driver::{DatabaseDriver, DatabaseSession};
use pgblade_core::error::QueryError;
use pgblade_core::schema::{DatabaseInfo, FunctionInfo, SchemaTree, TableEntry, TableKind};
use pgblade_core::ssh::SshTunnel;
use pgblade_core::storage::connections::UnreadableConnection;
use pgblade_core::storage::{LegacyPassword, StorageManager};
use pgblade_postgres::PostgresDriver;

use crate::ResultPanel;
use crate::connection_form::{
    FormPrefill, SaveIdentity, TargetFields, parse_connection_url, parse_port, password_for_test,
    resolve_save_identity, ssl_mode_uses_root_cert, stored_root_cert, validate_target,
};
use crate::connection_picker::{ConnectionChoice, environment_color};
use crate::connection_registry::ConnectionRegistry;
use crate::derived_connection::{
    FileBindingWrite, LateConnect, OpenConnection, connections_to_close, derive_profile,
    existing_derived, file_binding_write, late_connect,
};
use crate::editor_binding::{
    ActionConnection, ActionTarget, EditorKey, action_target, canonical_path, completion_target,
    repair_stored_bindings, resolve_editor_connection,
};
use crate::export::{EXPORT_FORMAT_CHOICES, ExportFormat, project_root_directory};
use crate::navigator_key::{Category, NodeKey, Section};
use crate::object_search::{ObjectAction, ObjectKind};
use crate::result_panel::ExportJob;
use crate::table_data_editor::{
    EditorSource, TableDataEditor, TableMeta, TableTarget, open_table_data_editor,
};

/// A complete string literal for `value`, valid under either setting of
/// standard_conforming_strings. Plain text is single-quoted. Text with a backslash becomes an
/// E-string, where the backslash must be doubled too.
pub(crate) fn sql_string_literal(value: &str) -> String {
    let quoted = value.replace('\'', "''");
    if value.contains('\\') {
        format!("E'{}'", quoted.replace('\\', "\\\\"))
    } else {
        format!("'{quoted}'")
    }
}

/// Escape a string for use in a LIKE/ILIKE pattern inside a SQL literal.
/// Escapes single quotes, backslashes, and LIKE wildcards (% and _).
pub(crate) fn escape_sql_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\'', "''")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// Escape a string for use inside a double-quoted SQL identifier.
pub(crate) fn escape_sql_identifier(s: &str) -> String {
    s.replace('"', "\"\"")
}

/// Double-quoted SQL identifier with embedded quotes escaped.
pub(crate) fn quoted_identifier(name: &str) -> String {
    format!("\"{}\"", escape_sql_identifier(name))
}

/// Access method names such as btree or gin are emitted bare. Any other value is quoted so it
/// cannot change the statement.
pub(crate) fn index_method_sql(method: &str) -> String {
    let is_plain_keyword = !method.is_empty()
        && method.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_'
        });
    if is_plain_keyword {
        method.to_string()
    } else {
        quoted_identifier(method)
    }
}

/// Splits a table or role name typed or selected by the user into its parts. Dots separate parts
/// unless they sit inside double quotes, and `""` inside quotes is one literal quote. Unquoted
/// parts fold to lowercase, as PostgreSQL does. Empty parts, unterminated quotes and text after
/// a closing quote are refused.
pub(crate) fn qualified_name_parts(input: &str) -> Option<Vec<String>> {
    // A line break would end the statement early in the generated SQL.
    if input.contains(['\r', '\n']) {
        return None;
    }
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut chars = trimmed.chars().peekable();
    let mut parts = Vec::new();
    loop {
        parts.push(parse_name_part(&mut chars)?);
        match chars.next() {
            None => return Some(parts),
            Some('.') => {}
            Some(_) => return None,
        }
    }
}

/// The SQL for a user-supplied qualified name, each part quoted and joined with dots.
pub(crate) fn qualified_name_sql(input: &str) -> Option<String> {
    let parts = qualified_name_parts(input)?;
    Some(join_quoted_parts(&parts))
}

fn table_entry<'tree>(
    tree: &'tree SchemaTree,
    schema: &str,
    table: &str,
) -> Option<&'tree TableEntry> {
    tree.schemas
        .iter()
        .find(|s| s.info.name == schema)
        .and_then(|s| {
            s.tables
                .iter()
                .chain(s.views.iter())
                .chain(s.materialized_views.iter())
                .find(|t| t.info.name == table)
        })
}

pub(crate) fn table_ddl(tree: &SchemaTree, schema: &str, table: &str) -> Option<String> {
    table_entry(tree, schema, table).map(ConnectionPanel::generate_ddl)
}

pub(crate) fn table_kind(tree: &SchemaTree, schema: &str, table: &str) -> Option<TableKind> {
    table_entry(tree, schema, table).map(|entry| entry.info.kind)
}

/// Schema and table as SQL string literals for catalog filters. An unqualified name resolves in
/// `current_schema()`, the schema PostgreSQL itself would pick for it.
pub(crate) fn schema_and_table_literals(input: &str) -> Option<(String, String)> {
    let parts = qualified_name_parts(input)?;
    match parts.as_slice() {
        [table] => Some(("current_schema()".to_string(), sql_string_literal(table))),
        [schema, table] => Some((sql_string_literal(schema), sql_string_literal(table))),
        _ => None,
    }
}

/// Each part quoted and joined with dots.
pub(crate) fn join_quoted_parts(parts: &[String]) -> String {
    parts
        .iter()
        .map(|part| quoted_identifier(part))
        .collect::<Vec<_>>()
        .join(".")
}

fn parse_name_part(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<String> {
    skip_whitespace(chars);
    let part = if chars.peek() == Some(&'"') {
        chars.next();
        let mut content = String::new();
        loop {
            match chars.next()? {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    content.push('"');
                }
                '"' => break,
                other => content.push(other),
            }
        }
        if content.is_empty() {
            return None;
        }
        content
    } else {
        let mut content = String::new();
        while let Some(&next) = chars.peek() {
            if next == '.' {
                break;
            }
            if next == '"' {
                return None;
            }
            content.push(next);
            chars.next();
        }
        let folded = content.trim().to_ascii_lowercase();
        if folded.is_empty() {
            return None;
        }
        folded
    };
    skip_whitespace(chars);
    match chars.peek() {
        None | Some('.') => Some(part),
        Some(_) => None,
    }
}

fn skip_whitespace(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while chars
        .peek()
        .is_some_and(|character| character.is_whitespace())
    {
        chars.next();
    }
}

/// Schema-qualified, quoted table name for generated SQL.
pub(crate) fn qualified_table_name(schema: &str, table: &str) -> String {
    format!("{}.{}", quoted_identifier(schema), quoted_identifier(table))
}

/// Replaces characters that are unsafe in a generated object name. The result is still quoted.
pub(crate) fn sanitized_name_part(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn select_preview_sql(schema: &str, table: &str) -> String {
    format!(
        "SELECT *\nFROM {}\nLIMIT 100;\n",
        qualified_table_name(schema, table)
    )
}

fn insert_template_sql(schema: &str, table: &str, columns: &[String]) -> String {
    let column_list = columns
        .iter()
        .map(|column| quoted_identifier(column))
        .collect::<Vec<_>>()
        .join(", ");
    let placeholders = (1..=columns.len())
        .map(|index| format!("${index}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "INSERT INTO {} ({column_list})\nVALUES ({placeholders});",
        qualified_table_name(schema, table)
    )
}

fn update_template_sql(schema: &str, table: &str, columns: &[String]) -> String {
    let assignments = columns
        .iter()
        .enumerate()
        .map(|(index, column)| format!("    {} = ${}", quoted_identifier(column), index + 1))
        .collect::<Vec<_>>()
        .join(",\n");
    format!(
        "UPDATE {}\nSET\n{assignments}\nWHERE /* condition */;",
        qualified_table_name(schema, table)
    )
}

fn create_index_template_sql(schema: &str, table: &str, columns: &[String]) -> String {
    let column = columns.first().map_or("column_name", String::as_str);
    let index_name = format!(
        "idx_{}_{}",
        sanitized_name_part(table),
        sanitized_name_part(column)
    );
    format!(
        "CREATE INDEX IF NOT EXISTS {}\n    ON {} ({});",
        quoted_identifier(&index_name),
        qualified_table_name(schema, table),
        quoted_identifier(column)
    )
}

/// How long one health check ping may take before it counts as a timeout. A half-open TCP
/// connection never answers, so without a bound the check would stall forever.
const HEALTH_PING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Consecutive ping timeouts after which the connection is treated as lost.
const MAX_CONSECUTIVE_PING_TIMEOUTS: u32 = 2;

/// Result of one health check ping on the metadata connection.
#[derive(Debug, PartialEq, Eq)]
enum HealthOutcome {
    Healthy,
    /// The server rejected the ping or the statement was cancelled, the connection still works.
    ServerError(String),
    /// The ping did not answer in time. The connection is kept until the timeout repeats.
    TimedOut,
    /// The connection is closed or the ping failed at the transport level.
    Lost,
}

/// Decides what one health check ping means.
///
/// `ping` is `None` when the ping timed out. `consecutive_timeouts` counts timeouts up to
/// and including this attempt.
fn classify_ping(
    ping: Option<Result<(), QueryError>>,
    is_closed: bool,
    consecutive_timeouts: u32,
) -> HealthOutcome {
    if is_closed {
        return HealthOutcome::Lost;
    }
    match ping {
        None if consecutive_timeouts >= MAX_CONSECUTIVE_PING_TIMEOUTS => HealthOutcome::Lost,
        None => HealthOutcome::TimedOut,
        Some(Ok(())) => HealthOutcome::Healthy,
        Some(Err(error @ (QueryError::Postgres(_) | QueryError::Cancelled))) => {
            HealthOutcome::ServerError(error.to_string())
        }
        Some(Err(_)) => HealthOutcome::Lost,
    }
}

actions!(database_panel, [ToggleFocus, AddConnection]);

/// A password still held in the legacy SQLite column, with the profile data
/// needed to write it into the credentials store.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LegacyPasswordMigration {
    id: pgblade_core::connection::ConnectionId,
    credentials_url: String,
    username: String,
    password: String,
}

/// A connect is in flight from the moment its stored password is read until its connect task
/// ends. Navigator and editor connects are refused alike while one is in flight.
fn connect_in_flight(
    connecting: &HashSet<ConnectionId>,
    reading_passwords: &HashSet<ConnectionId>,
    connection_id: ConnectionId,
) -> bool {
    connecting.contains(&connection_id) || reading_passwords.contains(&connection_id)
}

/// Reserves the stored-password read for a connect. Refused while the same connection is
/// connecting or its password is already being read, so every connect path shares one guard.
fn reserve_password_read(
    connecting: &HashSet<ConnectionId>,
    reading_passwords: &mut HashSet<ConnectionId>,
    connection_id: ConnectionId,
) -> bool {
    if connect_in_flight(connecting, reading_passwords, connection_id) {
        return false;
    }
    reading_passwords.insert(connection_id);
    true
}

/// Pairs each legacy password with its saved profile. Entries without a
/// profile, with an empty password, or whose keychain password the user already
/// wrote this session need no migration.
fn legacy_password_migrations(
    profiles: &[ConnectionProfile],
    legacy: &[LegacyPassword],
    user_written: &HashSet<ConnectionId>,
) -> Vec<LegacyPasswordMigration> {
    legacy
        .iter()
        .filter(|entry| !entry.password.is_empty())
        .filter(|entry| !user_written.contains(&entry.id))
        .filter_map(|entry| {
            let profile = profiles.iter().find(|profile| profile.id == entry.id)?;
            Some(LegacyPasswordMigration {
                id: entry.id,
                credentials_url: profile.credentials_url(),
                username: profile.username.clone(),
                password: entry.password.clone(),
            })
        })
        .collect()
}

const DEFAULT_SSH_PORT: u16 = 22;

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

/// What a close (disconnect or delete) is for. Both first resolve pending edits and an open
/// transaction on the connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseIntent {
    Disconnect,
    Delete,
}

/// What still has to be resolved before a connection closes. Pending edits come first: saving
/// them runs inside the open transaction, so the transaction prompt follows the edit prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClosePrompt {
    Clear,
    PendingEdits,
    OpenTransaction,
}

fn next_close_prompt(has_pending_edits: bool, has_open_transaction: bool) -> ClosePrompt {
    match (has_pending_edits, has_open_transaction) {
        (true, _) => ClosePrompt::PendingEdits,
        (false, true) => ClosePrompt::OpenTransaction,
        (false, false) => ClosePrompt::Clear,
    }
}

const SAVE_NOT_APPLIED: &str =
    "The table edits were not saved, so the connection stays open. The table editor shows why.";

/// Saves every editor and waits until each save has applied. A save that fails or is cancelled
/// drops its callback unsent, which the closed channel reports here.
async fn save_editors_and_wait(
    editors: &[Entity<TableDataEditor>],
    cx: &mut AsyncWindowContext,
) -> bool {
    let mut applied = Vec::with_capacity(editors.len());
    for editor in editors {
        let (sender, receiver) = futures::channel::oneshot::channel::<()>();
        let started = editor.update_in(cx, |editor, window, cx| {
            editor.start_save(
                window,
                cx,
                Box::new(move |_: &mut App| {
                    if sender.send(()).is_err() {
                        tracing::warn!("save applied after the close prompt was dismissed");
                    }
                }),
            );
        });
        if let Err(error) = started {
            tracing::warn!(%error, "table editor closed before its save started");
        }
        applied.push(receiver);
    }
    let mut all_applied = true;
    for receiver in applied {
        if receiver.await.is_err() {
            all_applied = false;
        }
    }
    all_applied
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
            form_ssl_mode: SslMode::Disable,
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

    /// A failed load keeps the previous list and shows the error. Unreadable rows
    /// are listed separately so the readable connections stay usable.
    fn reload_saved_connections(&mut self, cx: &mut Context<Self>) {
        match self.storage.load_connections() {
            Ok(loaded) => {
                for row in &loaded.unreadable {
                    tracing::warn!(
                        "saved connection '{}' cannot be loaded: {}",
                        row.name,
                        row.reason
                    );
                }
                self.saved_connections = loaded.profiles;
                self.unreadable_connections = loaded.unreadable;
            }
            Err(error) => {
                self.report_error(format!("Could not load saved connections: {error}"), cx);
            }
        }
    }

    fn start_legacy_password_migration(&mut self, cx: &mut Context<Self>) {
        match self.storage.load_legacy_passwords() {
            Ok(legacy) => {
                let migrations = legacy_password_migrations(
                    &self.saved_connections,
                    &legacy,
                    &self.user_written_connection_ids,
                );
                if !migrations.is_empty() {
                    Self::spawn_legacy_password_migration(migrations, cx);
                }
            }
            Err(error) => {
                self.report_error(format!("Could not read legacy passwords: {error}"), cx);
            }
        }
    }

    fn toggle_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_form = !self.show_form;
        if self.show_form {
            // Clear editing state for a fresh new connection form
            self.editing_connection_id = None;
            // Reset editors to defaults
            self.host_editor.update(cx, |editor, cx| {
                editor.set_text("localhost", window, cx);
            });
            self.port_editor.update(cx, |editor, cx| {
                editor.set_text("5432", window, cx);
            });
            self.database_editor.update(cx, |editor, cx| {
                editor.set_text("", window, cx);
            });
            self.username_editor.update(cx, |editor, cx| {
                editor.set_text("postgres", window, cx);
            });
            self.password_editor.update(cx, |editor, cx| {
                editor.set_text("", window, cx);
            });
            self.name_editor.update(cx, |editor, cx| {
                editor.set_text("", window, cx);
            });
            self.ssl_root_cert_editor.update(cx, |editor, cx| {
                editor.set_text("", window, cx);
            });
            self.url_editor.update(cx, |editor, cx| {
                editor.set_text("", window, cx);
            });
            self.form_environment = Environment::Local;
            self.form_ssl_mode = SslMode::Disable;
            self.form_read_only = false;
            self.form_is_copy = false;

            // Reset SSH fields
            self.ssh_enabled = false;
            self.ssh_host_editor.update(cx, |editor, cx| {
                editor.set_text("", window, cx);
            });
            self.ssh_port_editor.update(cx, |editor, cx| {
                editor.set_text("22", window, cx);
            });
            self.ssh_username_editor.update(cx, |editor, cx| {
                editor.set_text("", window, cx);
            });
            self.ssh_key_editor.update(cx, |editor, cx| {
                editor.set_text("", window, cx);
            });
            self.ssh_auth = SshAuth::Agent;
        }
        cx.notify();
    }

    /// Fills the form from a pasted URL. The name and environment keep their current values.
    fn apply_url_to_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.url_editor.read(cx).text(cx);
        let url = match parse_connection_url(&input) {
            Ok(url) => url,
            Err(message) => {
                self.report_error(message, cx);
                return;
            }
        };
        self.host_editor
            .update(cx, |e, cx| e.set_text(url.host, window, cx));
        self.port_editor
            .update(cx, |e, cx| e.set_text(url.port.to_string(), window, cx));
        self.database_editor
            .update(cx, |e, cx| e.set_text(url.database, window, cx));
        self.username_editor
            .update(cx, |e, cx| e.set_text(url.username, window, cx));
        self.password_editor
            .update(cx, |e, cx| e.set_text(url.password, window, cx));
        self.ssl_root_cert_editor
            .update(cx, |e, cx| e.set_text(url.ssl_root_cert, window, cx));
        self.form_ssl_mode = url.ssl_mode;
        self.url_editor
            .update(cx, |e, cx| e.set_text("", window, cx));
        self.error_message = None;
        cx.notify();
    }

    fn save_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name_editor.read(cx).text(cx);
        let host = self.host_editor.read(cx).text(cx);
        let port_text = self.port_editor.read(cx).text(cx);
        let database = self.database_editor.read(cx).text(cx);
        let username = self.username_editor.read(cx).text(cx);
        let password = self.password_editor.read(cx).text(cx);
        let ssl_root_cert = self.ssl_root_cert_editor.read(cx).text(cx);

        let port = match validate_target(&TargetFields {
            host: &host,
            port: &port_text,
            database: &database,
            username: &username,
            ssl_mode: self.form_ssl_mode,
            ssl_root_cert: &ssl_root_cert,
        }) {
            Ok(port) => port,
            Err(message) => {
                self.report_error(message, cx);
                return;
            }
        };
        let ssh = match self.form_ssh_config(cx) {
            Ok(ssh) => ssh,
            Err(message) => {
                self.report_error(message, cx);
                return;
            }
        };

        let editing_id = self.editing_connection_id;
        let host = host.trim().to_string();
        let database = database.trim().to_string();
        let name = match name.trim() {
            "" => format!("{database}@{host}"),
            trimmed => trimmed.to_string(),
        };

        let profile = ConnectionProfile {
            id: ConnectionId::new(),
            name,
            host,
            port,
            database,
            username: username.trim().to_string(),
            environment: self.form_environment,
            ssl_mode: self.form_ssl_mode,
            ssl_root_cert: stored_root_cert(self.form_ssl_mode, &ssl_root_cert),
            read_only_default: self.form_read_only,
            ssh,
        };

        // Only a new connection is checked against existing profiles
        let same_target_name = if editing_id.is_none() && !self.form_is_copy {
            match self.storage.find_duplicate(&profile) {
                Ok(Some(existing_id)) => Some(
                    self.saved_connections
                        .iter()
                        .find(|saved| saved.id == existing_id)
                        .map_or_else(
                            || "another connection".to_string(),
                            |saved| saved.name.clone(),
                        ),
                ),
                Ok(None) => None,
                Err(error) => {
                    self.report_error(
                        format!("Could not check for existing connections: {error}"),
                        cx,
                    );
                    return;
                }
            }
        } else {
            None
        };
        let identity =
            match resolve_save_identity(editing_id, self.form_is_copy, same_target_name.as_deref())
            {
                Ok(identity) => identity,
                Err(message) => {
                    self.report_error(message, cx);
                    return;
                }
            };
        let profile = ConnectionProfile {
            id: match identity {
                SaveIdentity::Edit(id) => id,
                SaveIdentity::Duplicate | SaveIdentity::New => profile.id,
            },
            ..profile
        };

        if let Err(error) = self.storage.save_connection(&profile) {
            self.report_error(format!("Could not save connection: {error}"), cx);
            return;
        }

        self.editing_connection_id = None;
        self.form_is_copy = false;
        self.reload_saved_connections(cx);

        match (identity, password.is_empty()) {
            // An empty password on an edit keeps the keychain entry as it is
            (SaveIdentity::Edit(_), true) => {
                self.show_form = false;
                self.connect_with_stored_password(profile, window, cx);
            }
            // A copy with no password writes no keychain entry; the empty value is connected as is
            (SaveIdentity::Duplicate, true) => {
                self.show_form = false;
                self.connect(profile, String::new(), None, cx);
            }
            _ => self.store_password_and_connect(profile, password, cx),
        }
    }

    /// Reads the SSH section of the form. Fails with a message on an invalid port.
    fn form_ssh_config(&self, cx: &App) -> Result<SshConfig, String> {
        if !self.ssh_enabled {
            return Ok(SshConfig::default());
        }
        let key_path = self.ssh_key_editor.read(cx).text(cx);
        let auth = match &self.ssh_auth {
            SshAuth::KeyFile { .. } if !key_path.trim().is_empty() => SshAuth::KeyFile {
                path: key_path.trim().to_string(),
            },
            _ => SshAuth::Agent,
        };
        let port = parse_port(&self.ssh_port_editor.read(cx).text(cx), DEFAULT_SSH_PORT)?;
        Ok(SshConfig {
            enabled: true,
            host: self.ssh_host_editor.read(cx).text(cx),
            port,
            username: self.ssh_username_editor.read(cx).text(cx),
            auth,
        })
    }

    /// Writes the password to the OS credentials store, then connects. The form
    /// stays open with an error if the store refuses the write.
    fn store_password_and_connect(
        &mut self,
        profile: ConnectionProfile,
        password: String,
        cx: &mut Context<Self>,
    ) {
        let provider = zed_credentials_provider::global(cx);
        cx.spawn(async move |this, cx| {
            let written = provider
                .write_credentials(
                    &profile.credentials_url(),
                    &profile.username,
                    password.as_bytes(),
                    cx,
                )
                .await;
            this.update(cx, |panel, cx| match written {
                Ok(()) => {
                    panel.user_written_connection_ids.insert(profile.id);
                    // The keychain now holds the authoritative password; drop the stale legacy copy.
                    let legacy_cleared = panel.storage.clear_legacy_password(&profile.id);
                    panel.show_form = false;
                    panel.connect(profile, password, None, cx);
                    if let Err(error) = legacy_cleared {
                        panel.report_error(
                            format!(
                                "Password saved, but the old copy could not be cleared: {error}"
                            ),
                            cx,
                        );
                    }
                }
                Err(error) => {
                    tracing::error!("failed to store connection password: {error}");
                    panel.report_error(
                        format!("Could not store the password in the keychain: {error}"),
                        cx,
                    );
                }
            })
            .ok();
        })
        .detach();
    }

    /// Moves legacy SQLite passwords into the credentials store. A row is only
    /// cleared after its write succeeds, so a failed write is retried next launch.
    fn spawn_legacy_password_migration(
        migrations: Vec<LegacyPasswordMigration>,
        cx: &mut Context<Self>,
    ) {
        let provider = zed_credentials_provider::global(cx);
        cx.spawn(async move |this, cx| {
            for migration in migrations {
                let Ok(user_written) = this.update(cx, |panel, _| {
                    panel.user_written_connection_ids.contains(&migration.id)
                }) else {
                    break;
                };
                if user_written {
                    continue;
                }
                // Create-only write: if a credential already exists it is newer than this legacy copy.
                let written = provider
                    .write_credentials_if_not_exists(
                        &migration.credentials_url,
                        &migration.username,
                        migration.password.as_bytes(),
                        cx,
                    )
                    .await;
                if let Err(error) = written {
                    tracing::warn!(
                        connection_id = %migration.id.0,
                        "keeping legacy password for retry: {error}"
                    );
                    continue;
                }
                let cleared = this.update(cx, |panel, cx| {
                    if let Err(error) = panel.storage.clear_legacy_password(&migration.id) {
                        panel.report_error(
                            format!("Could not clear a migrated legacy password: {error}"),
                            cx,
                        );
                    }
                });
                if cleared.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn test_connection(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let host = self.host_editor.read(cx).text(cx);
        let port_str = self.port_editor.read(cx).text(cx);
        let database = self.database_editor.read(cx).text(cx);
        let username = self.username_editor.read(cx).text(cx);
        let password = self.password_editor.read(cx).text(cx);
        let ssl_root_cert = self.ssl_root_cert_editor.read(cx).text(cx);

        let port = match validate_target(&TargetFields {
            host: &host,
            port: &port_str,
            database: &database,
            username: &username,
            ssl_mode: self.form_ssl_mode,
            ssl_root_cert: &ssl_root_cert,
        }) {
            Ok(port) => port,
            Err(message) => {
                self.report_error(message, cx);
                return;
            }
        };

        // An empty password on an edit means the keychain copy, as it does on save
        let editing = self.editing_connection_id.is_some();
        let stored_credentials_url = self
            .editing_connection_id
            .filter(|_| password.is_empty())
            .map(|id| id.credentials_url());
        let provider = zed_credentials_provider::global(cx);

        let profile = ConnectionProfile {
            id: ConnectionId::new(),
            name: "test".to_string(),
            host,
            port,
            database,
            username,
            environment: self.form_environment,
            ssl_mode: self.form_ssl_mode,
            ssl_root_cert: stored_root_cert(self.form_ssl_mode, &ssl_root_cert),
            read_only_default: false,
            ssh: SshConfig::default(),
        };

        let driver = self.driver.clone();
        let runtime = self.runtime.clone();

        self.error_message = Some("Testing connection...".to_string());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let resolved = match stored_credentials_url {
                Some(credentials_url) if password.is_empty() => {
                    match provider.read_credentials(&credentials_url, cx).await {
                        Ok(entry) => {
                            password_for_test(password, editing, entry.map(|(_, bytes)| bytes))
                        }
                        Err(error) => Err(format!(
                            "Could not read the password from the keychain: {error}"
                        )),
                    }
                }
                _ => password_for_test(password, editing, None),
            };
            let password = match resolved {
                Ok(password) => password,
                Err(message) => {
                    this.update(cx, |panel, cx| {
                        panel.error_message = Some(message);
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };

            let result = runtime
                .spawn(async move { driver.connect(&profile, &password).await })
                .await;

            this.update(cx, |panel, cx| {
                match result {
                    Ok(Ok(session)) => {
                        let version = session.server_version().to_string();
                        panel.error_message =
                            Some(format!("Connection successful! Server: {version}"));
                        // Don't store the session -- just testing
                        drop(session);
                    }
                    Ok(Err(e)) => {
                        panel.error_message = Some(format!("Connection failed: {e}"));
                    }
                    Err(e) => {
                        panel.error_message = Some(format!("Runtime error: {e}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn connect_saved(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = self.saved_connections.get(index).cloned() else {
            return;
        };
        self.connect_with_stored_password(profile, window, cx);
    }

    /// Connects with the password held in the keychain. Opens the form to ask for it when none is stored.
    fn connect_with_stored_password(
        &mut self,
        profile: ConnectionProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !reserve_password_read(&self.connecting, &mut self.reading_passwords, profile.id) {
            self.report_error(
                format!("Connecting to {} is already in progress.", profile.name),
                cx,
            );
            return;
        }
        let provider = zed_credentials_provider::global(cx);
        let credentials_url = profile.credentials_url();
        cx.spawn_in(window, async move |this, cx| {
            let stored = provider.read_credentials(&credentials_url, cx).await;
            this.update_in(cx, |panel, window, cx| {
                panel.finish_connect_saved(profile, stored, window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_connect_saved(
        &mut self,
        profile: ConnectionProfile,
        stored: anyhow::Result<Option<(String, Vec<u8>)>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reading_passwords.remove(&profile.id);
        match stored {
            Ok(Some((_, password_bytes))) => match String::from_utf8(password_bytes) {
                Ok(password) if !password.is_empty() => self.connect(profile, password, None, cx),
                _ => {
                    self.pending_actions.remove(&profile.id);
                    self.prompt_for_password(&profile, window, cx);
                }
            },
            Ok(None) => {
                self.pending_actions.remove(&profile.id);
                self.prompt_for_password(&profile, window, cx);
            }
            Err(error) => {
                self.pending_actions.remove(&profile.id);
                tracing::error!("failed to read connection password: {error}");
                self.error_message = Some(format!(
                    "Could not read the password from the keychain: {error}"
                ));
                cx.notify();
            }
        }
    }

    /// Opens the form for a connection whose password is missing from the store.
    fn prompt_for_password(
        &mut self,
        profile: &ConnectionProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prefill_form_from_profile(profile, window, cx);
        self.show_form = true;
        self.error_message = Some(format!(
            "No saved password for {}. Enter it to connect.",
            profile.name
        ));
        cx.notify();
    }

    fn prefill_form_from_profile(
        &mut self,
        profile: &ConnectionProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing_connection_id = Some(profile.id);
        let host = profile.host.clone();
        let port = profile.port.to_string();
        let database = profile.database.clone();
        let username = profile.username.clone();
        let name = profile.name.clone();
        let ssl_root_cert = profile.ssl_root_cert.clone().unwrap_or_default();
        self.name_editor
            .update(cx, |e, cx| e.set_text(name, window, cx));
        self.ssl_root_cert_editor
            .update(cx, |e, cx| e.set_text(ssl_root_cert, window, cx));
        self.url_editor
            .update(cx, |e, cx| e.set_text("", window, cx));
        self.host_editor
            .update(cx, |e, cx| e.set_text(host, window, cx));
        self.port_editor
            .update(cx, |e, cx| e.set_text(port, window, cx));
        self.database_editor
            .update(cx, |e, cx| e.set_text(database, window, cx));
        self.username_editor
            .update(cx, |e, cx| e.set_text(username, window, cx));
        self.password_editor
            .update(cx, |e, cx| e.set_text("", window, cx));
        self.form_environment = profile.environment;
        self.form_ssl_mode = profile.ssl_mode;
        self.form_read_only = profile.read_only_default;

        if profile.ssh.enabled {
            self.ssh_enabled = true;
            let ssh_host = profile.ssh.host.clone();
            let ssh_port = profile.ssh.port.to_string();
            let ssh_username = profile.ssh.username.clone();
            self.ssh_host_editor
                .update(cx, |e, cx| e.set_text(ssh_host, window, cx));
            self.ssh_port_editor
                .update(cx, |e, cx| e.set_text(ssh_port, window, cx));
            self.ssh_username_editor
                .update(cx, |e, cx| e.set_text(ssh_username, window, cx));
            self.ssh_auth = profile.ssh.auth.clone();
            if let SshAuth::KeyFile { ref path } = profile.ssh.auth {
                let key_path = path.clone();
                self.ssh_key_editor
                    .update(cx, |e, cx| e.set_text(key_path, window, cx));
            }
        } else {
            self.ssh_enabled = false;
        }
    }

    /// Opens the form filled from a project-file URL. Nothing connects here; the user
    /// reviews the values and runs Test or Save, which validate them.
    pub fn open_form_from_env(
        &mut self,
        prefill: FormPrefill,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing_connection_id = None;
        self.form_is_copy = false;
        self.url_editor
            .update(cx, |e, cx| e.set_text("", window, cx));
        self.name_editor
            .update(cx, |e, cx| e.set_text(prefill.name, window, cx));
        self.host_editor
            .update(cx, |e, cx| e.set_text(prefill.host, window, cx));
        self.port_editor
            .update(cx, |e, cx| e.set_text(prefill.port.to_string(), window, cx));
        self.database_editor
            .update(cx, |e, cx| e.set_text(prefill.database, window, cx));
        self.username_editor
            .update(cx, |e, cx| e.set_text(prefill.username, window, cx));
        self.password_editor
            .update(cx, |e, cx| e.set_text(prefill.password, window, cx));
        self.ssl_root_cert_editor
            .update(cx, |e, cx| e.set_text(prefill.ssl_root_cert, window, cx));
        self.form_ssl_mode = prefill.ssl_mode;
        self.form_environment = if prefill.is_production {
            Environment::Production
        } else {
            Environment::Development
        };
        self.form_read_only = prefill.is_production;
        self.ssh_enabled = false;
        self.show_form = true;
        self.error_message = None;
        cx.notify();
    }

    /// Opens a connection. `parent` is set for a database opened from the navigator; such a
    /// connection is never saved.
    pub fn connect(
        &mut self,
        profile: ConnectionProfile,
        password: String,
        parent: Option<ConnectionId>,
        cx: &mut Context<Self>,
    ) {
        if !self.connecting.insert(profile.id) {
            self.report_error(
                format!("Connecting to {} is already in progress.", profile.name),
                cx,
            );
            return;
        }
        self.error_message = None;
        // A result that arrives later must not steal a selection the user made meanwhile
        let selected_when_requested = self.connections.selected();

        let tunnel_task = profile.ssh.enabled.then(|| {
            let ssh_config = profile.ssh.clone();
            let original_host = profile.host.clone();
            let original_port = profile.port;
            cx.background_spawn(async move {
                SshTunnel::start(&ssh_config, &original_host, original_port)
            })
        });
        let driver = self.driver.clone();
        let runtime = self.runtime.clone();
        let connection_id = profile.id;

        cx.spawn(async move |this, cx| {
            let mut connect_profile = profile;
            let tunnel = match tunnel_task {
                Some(task) => match task.await {
                    Ok(tunnel) => {
                        tracing::info!(
                            "SSH tunnel established: localhost:{} -> {}:{}",
                            tunnel.local_port(),
                            connect_profile.host,
                            connect_profile.port
                        );
                        connect_profile.host = "127.0.0.1".to_string();
                        connect_profile.port = tunnel.local_port();
                        Some(tunnel)
                    }
                    Err(error) => {
                        tracing::error!("SSH tunnel failed: {error}");
                        this.update(cx, |panel, cx| {
                            panel.end_connect_attempt(connection_id);
                            panel.error_message = Some(format!("SSH tunnel failed: {error}"));
                            cx.notify();
                        })
                        .ok();
                        return;
                    }
                },
                None => None,
            };

            let driver_profile = connect_profile.clone();
            let result = runtime
                .spawn(async move { driver.connect(&driver_profile, &password).await })
                .await;

            match result {
                Ok(Ok(session)) => {
                    let session: Arc<dyn DatabaseSession> = Arc::from(session);
                    let pending = this
                        .update(cx, |panel, cx| {
                            // A second open of the same derived database can finish while the
                            // first is in flight; keep the existing node and drop this session.
                            let open = panel.open_connections();
                            let existing = parent.and_then(|parent_id| {
                                existing_derived(&open, parent_id, &connect_profile.database)
                            });
                            let parent_open = parent.is_some_and(|parent_id| {
                                panel
                                    .saved_connections
                                    .iter()
                                    .any(|profile| profile.id == parent_id)
                                    && panel.connections.get(parent_id).is_some()
                            });
                            let profile_saved = panel
                                .saved_connections
                                .iter()
                                .any(|profile| profile.id == connection_id);
                            let late = late_connect(parent, profile_saved, parent_open, existing);
                            // Dropping the session and tunnel on these early returns closes them
                            match late {
                                LateConnect::ProfileRemoved => {
                                    panel.error_message = Some(format!(
                                        "{} is no longer saved, so it was not opened. Save it again to connect.",
                                        connect_profile.name
                                    ));
                                    cx.notify();
                                    return panel.finish_late_connect(connection_id, late);
                                }
                                LateConnect::ParentClosed => {
                                    panel.error_message =
                                        Some("Parent connection was closed".to_string());
                                    cx.notify();
                                    return panel.finish_late_connect(connection_id, late);
                                }
                                LateConnect::Existing(existing) => {
                                    panel
                                        .connections
                                        .select_for_request(existing, selected_when_requested);
                                    cx.notify();
                                    return panel.finish_late_connect(connection_id, late);
                                }
                                LateConnect::Insert => {}
                            }
                            // Replacing an entry drops its old session, tunnel and tasks.
                            panel.connections.insert_for_request(
                                connection_id,
                                ActiveConnection {
                                    profile: connect_profile,
                                    session,
                                    auto_commit: true,
                                    _ssh_tunnel: tunnel,
                                    schema_tree: None,
                                    connected_at: std::time::Instant::now(),
                                    health_check_task: None,
                                    schema_task: None,
                                    databases_task: None,
                                    schema_error: None,
                                    databases: None,
                                    database_error: None,
                                    parent,
                                },
                                selected_when_requested,
                            );
                            tracing::info!("database connection established");
                            panel
                                .expanded_nodes
                                .insert(NodeKey::Connection(connection_id));
                            panel
                                .expanded_nodes
                                .insert(NodeKey::Databases(connection_id));
                            cx.emit(PanelEvent::Activate);
                            cx.notify();
                            panel.fetch_schema(connection_id, cx);
                            panel.start_health_check(connection_id, cx);
                            panel.end_connect_attempt(connection_id)
                        })
                        .ok()
                        .flatten();
                    if let Some(pending) = pending {
                        Self::run_pending_action(this.clone(), pending, cx);
                    }
                }
                Ok(Err(e)) => {
                    tracing::error!("connection failed: {e}");
                    this.update(cx, |panel, cx| {
                        panel.end_connect_attempt(connection_id);
                        panel.error_message = Some(format!("Connection failed: {e}"));
                        cx.notify();
                    })
                    .ok();
                }
                Err(e) => {
                    tracing::error!("runtime error: {e}");
                    this.update(cx, |panel, cx| {
                        panel.end_connect_attempt(connection_id);
                        panel.error_message = Some(format!("Runtime error: {e}"));
                        cx.notify();
                    })
                    .ok();
                }
            }
        })
        .detach();
    }

    /// Ends a connect attempt on every exit. Returns the action that waited for it, if any.
    fn end_connect_attempt(&mut self, connection_id: ConnectionId) -> Option<PendingAction> {
        self.connecting.remove(&connection_id);
        self.pending_actions.remove(&connection_id)
    }

    /// Ends a connect whose result was matched to an existing or refused state. The queued
    /// action still runs when the connection it waited for is open.
    fn finish_late_connect(
        &mut self,
        connection_id: ConnectionId,
        late: LateConnect,
    ) -> Option<PendingAction> {
        let pending = self.end_connect_attempt(connection_id);
        let target = late.queued_action_target(connection_id)?;
        pending.map(|pending| PendingAction { target, ..pending })
    }

    /// Snapshot of the open connections for the derived-connection rules.
    fn open_connections(&self) -> Vec<OpenConnection> {
        self.connections
            .connected_ids()
            .into_iter()
            .filter_map(|id| {
                self.connections.get(id).map(|entry| OpenConnection {
                    id,
                    parent: entry.parent,
                    database: entry.profile.database.clone(),
                })
            })
            .collect()
    }

    /// Open connections derived from the saved connection `parent`, sorted by name.
    fn derived_profiles_of(&self, parent: ConnectionId) -> Vec<ConnectionProfile> {
        let mut profiles: Vec<ConnectionProfile> = self
            .connections
            .connected_ids()
            .into_iter()
            .filter_map(|id| self.connections.get(id))
            .filter(|entry| entry.parent == Some(parent))
            .map(|entry| entry.profile.clone())
            .collect();
        profiles.sort_by(|left, right| left.name.cmp(&right.name));
        profiles
    }

    fn is_derived(&self, connection_id: ConnectionId) -> bool {
        self.connections
            .get(connection_id)
            .is_some_and(|entry| entry.parent.is_some())
    }

    /// The saved connection itself, or the connection a derived one was opened from.
    fn root_connection_id(&self, connection_id: ConnectionId) -> ConnectionId {
        self.connections
            .get(connection_id)
            .and_then(|entry| entry.parent)
            .unwrap_or(connection_id)
    }

    /// Lists the databases on the server of one open connection. A result arriving after
    /// that connection was closed or replaced is dropped.
    pub fn fetch_databases(&mut self, connection_id: ConnectionId, cx: &mut Context<Self>) {
        let Some(entry) = self.connections.get(connection_id) else {
            return;
        };
        let session = entry.session.clone();
        let expected_session = session.clone();
        let runtime = self.runtime.clone();

        let task = cx.spawn(async move |this, cx| {
            let result = runtime
                .spawn(async move { session.list_databases().await })
                .await;
            let outcome = match result {
                Ok(Ok(databases)) => Ok(databases),
                Ok(Err(e)) => Err(format!("Could not list databases: {e}")),
                Err(e) => Err(format!("Could not list databases: runtime error: {e}")),
            };
            this.update(cx, |panel, cx| {
                panel.apply_databases(connection_id, &expected_session, outcome, cx);
            })
            .ok();
        });

        if let Some(entry) = self.connections.get_mut(connection_id) {
            entry.databases_task = Some(task);
        }
    }

    fn apply_databases(
        &mut self,
        connection_id: ConnectionId,
        expected_session: &Arc<dyn DatabaseSession>,
        outcome: Result<Vec<DatabaseInfo>, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.connections.get_mut(connection_id) else {
            return;
        };
        if !Arc::ptr_eq(&entry.session, expected_session) {
            return;
        }
        match outcome {
            Ok(databases) => {
                entry.databases = Some(databases);
                entry.database_error = None;
            }
            Err(message) => {
                entry.databases = None;
                entry.database_error = Some(message);
            }
        }
        cx.notify();
    }

    /// Opens another database on the server of `connection_id` as a derived connection,
    /// or focuses the one already open. The password is the saved parent's.
    pub fn open_database(
        &mut self,
        connection_id: ConnectionId,
        database: &str,
        cx: &mut Context<Self>,
    ) {
        let root_id = self.root_connection_id(connection_id);
        let Some(root_profile) = self
            .saved_connections
            .iter()
            .find(|profile| profile.id == root_id)
            .cloned()
        else {
            self.report_error("This connection is no longer saved.".to_string(), cx);
            return;
        };

        if root_profile.database == database {
            self.select_connection(root_id, cx);
            return;
        }
        if let Some(existing) = existing_derived(&self.open_connections(), root_id, database) {
            self.select_connection(existing, cx);
            return;
        }

        // A derived connection snapshots the parent profile at open time. Edits to the saved
        // parent reach it only when it is opened again; its password is read from the parent.
        let derived = derive_profile(&root_profile, database);
        let provider = zed_credentials_provider::global(cx);
        let credentials_url = root_profile.credentials_url();
        cx.spawn(async move |this, cx| {
            let stored = provider.read_credentials(&credentials_url, cx).await;
            this.update(cx, |panel, cx| {
                panel.finish_open_database(root_id, derived, stored, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_open_database(
        &mut self,
        root_id: ConnectionId,
        derived: ConnectionProfile,
        stored: anyhow::Result<Option<(String, Vec<u8>)>>,
        cx: &mut Context<Self>,
    ) {
        match stored {
            Ok(Some((_, password_bytes))) => match String::from_utf8(password_bytes) {
                Ok(password) if !password.is_empty() => {
                    self.connect(derived, password, Some(root_id), cx);
                }
                _ => self.report_missing_password_for_database(cx),
            },
            Ok(None) => self.report_missing_password_for_database(cx),
            Err(error) => {
                tracing::error!("failed to read connection password: {error}");
                self.error_message = Some(format!(
                    "Could not read the password from the keychain: {error}"
                ));
                cx.notify();
            }
        }
    }

    fn report_missing_password_for_database(&mut self, cx: &mut Context<Self>) {
        self.error_message = Some(
            "No saved password for this server. Save it in Edit Connection to open other databases."
                .to_string(),
        );
        cx.notify();
    }

    /// Introspects the schema of one open connection. A result arriving after
    /// that connection was closed or replaced is dropped.
    pub fn fetch_schema(&mut self, connection_id: ConnectionId, cx: &mut Context<Self>) {
        self.fetch_databases(connection_id, cx);
        let Some(entry) = self.connections.get(connection_id) else {
            return;
        };
        let session = entry.session.clone();
        let expected_session = session.clone();
        let runtime = self.runtime.clone();

        let task = cx.spawn(async move |this, cx| {
            let result = runtime
                .spawn(async move { session.load_schema_tree().await })
                .await;

            match result {
                Ok(Ok(tree)) => {
                    this.update(cx, |panel, cx| {
                        panel.apply_schema_tree(connection_id, &expected_session, tree, cx);
                    })
                    .ok();
                }
                Ok(Err(e)) => {
                    let message = format!("Could not load the schema: {e}");
                    this.update(cx, |panel, cx| {
                        panel.apply_schema_failure(connection_id, &expected_session, message, cx);
                    })
                    .ok();
                }
                Err(e) => {
                    let message = format!("Could not load the schema: runtime error: {e}");
                    this.update(cx, |panel, cx| {
                        panel.apply_schema_failure(connection_id, &expected_session, message, cx);
                    })
                    .ok();
                }
            }
        });

        if let Some(entry) = self.connections.get_mut(connection_id) {
            entry.schema_task = Some(task);
            entry.schema_error = None;
        }
    }

    fn apply_schema_tree(
        &mut self,
        connection_id: ConnectionId,
        expected_session: &Arc<dyn DatabaseSession>,
        tree: SchemaTree,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.connections.get_mut(connection_id) else {
            return;
        };
        if !Arc::ptr_eq(&entry.session, expected_session) {
            return;
        }
        self.expanded_nodes
            .insert(NodeKey::Connection(connection_id));
        self.expanded_nodes.insert(NodeKey::Database(connection_id));
        for schema in &tree.schemas {
            if schema.info.is_default {
                self.expanded_nodes.insert(NodeKey::Schema {
                    connection: connection_id,
                    schema: schema.info.name.clone(),
                });
                self.expanded_nodes.insert(NodeKey::Category {
                    connection: connection_id,
                    schema: schema.info.name.clone(),
                    category: Category::Tables,
                });
            }
        }
        entry.schema_tree = Some(tree);
        entry.schema_error = None;
        cx.notify();
    }

    /// Drops the schema of a connection whose introspection failed, so completions
    /// stop offering objects that may no longer be current.
    fn apply_schema_failure(
        &mut self,
        connection_id: ConnectionId,
        expected_session: &Arc<dyn DatabaseSession>,
        message: String,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.connections.get_mut(connection_id) else {
            return;
        };
        if !Arc::ptr_eq(&entry.session, expected_session) {
            return;
        }
        entry.schema_tree = None;
        entry.schema_error = Some(message.clone());
        self.report_error(message, cx);
    }

    /// Read-only lookup of the connection whose schema an editor's completions and context
    /// use. It never connects and never changes a binding.
    pub fn connection_for_context(&self, editor: Option<EditorKey>) -> Option<ConnectionId> {
        match editor {
            None => self.connections.active_id(),
            Some(key) => completion_target(self.resolve_for_editor(&key)),
        }
    }

    fn resolve_for_editor(&self, key: &EditorKey) -> ActionConnection {
        let saved: Vec<ConnectionId> = self
            .saved_connections
            .iter()
            .map(|profile| profile.id)
            .collect();
        let unreadable: Vec<ConnectionId> = self
            .unreadable_connections
            .iter()
            .filter_map(|row| row.id)
            .collect();
        resolve_editor_connection(
            self.editor_bindings.get(key).copied(),
            &saved,
            &unreadable,
            &self.connections.connected_ids(),
            self.connections.active_id(),
        )
    }

    /// Records the editor the workspace is showing. Completions and the status bar follow it.
    pub fn set_active_editor(&mut self, editor: Option<EditorKey>, cx: &mut Context<Self>) {
        if self.active_editor == editor {
            return;
        }
        self.active_editor = editor;
        cx.notify();
    }

    /// Binds an editor to a connection, or clears the binding with `None`. File
    /// bindings are saved; untitled buffers keep theirs for the session.
    pub fn bind_editor(
        &mut self,
        key: EditorKey,
        connection_id: Option<ConnectionId>,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = connection_id {
            let saved: Vec<ConnectionId> = self.saved_connections.iter().map(|p| p.id).collect();
            let open_derived: Vec<ConnectionId> = self
                .open_connections()
                .into_iter()
                .filter(|open| open.parent.is_some())
                .map(|open| open.id)
                .collect();
            if file_binding_write(id, &saved, &open_derived) == FileBindingWrite::Refuse {
                self.report_error(
                    "That connection is no longer open, so the editor was not bound to it."
                        .to_string(),
                    cx,
                );
                return;
            }
        }
        match connection_id {
            Some(id) => {
                self.editor_bindings.insert(key.clone(), id);
            }
            None => {
                self.editor_bindings.remove(&key);
            }
        }
        if let EditorKey::File(path) = &key {
            match path.to_str() {
                Some(path_text) => {
                    // Only saved connections persist; a derived one leaves the stored binding alone
                    let stored = match connection_id {
                        None => self.storage.delete_editor_binding(path_text),
                        Some(id) => {
                            let saved: Vec<ConnectionId> =
                                self.saved_connections.iter().map(|p| p.id).collect();
                            match file_binding_write(id, &saved, &[]) {
                                FileBindingWrite::Persist => {
                                    self.storage.save_editor_binding(path_text, &id)
                                }
                                FileBindingWrite::SessionOnly | FileBindingWrite::Refuse => Ok(()),
                            }
                        }
                    };
                    if let Err(error) = stored {
                        self.report_error(
                            format!("Could not save the editor binding: {error}"),
                            cx,
                        );
                    }
                }
                None => tracing::warn!(
                    "editor binding for a non-UTF-8 path is kept for this session only: {}",
                    path.display()
                ),
            }
        }
        cx.notify();
    }

    /// Moves the binding of the active editor to its new key, after save-as or a rename.
    pub fn rekey_active_editor(&mut self, new_key: EditorKey, cx: &mut Context<Self>) {
        if self.active_editor.as_ref() == Some(&new_key) {
            return;
        }
        if let Some(old_key) = self.active_editor.clone()
            && let Some(connection_id) = self.bound_connection(&old_key)
        {
            self.bind_editor(old_key, None, cx);
            self.bind_editor(new_key.clone(), Some(connection_id), cx);
        }
        self.active_editor = Some(new_key);
        cx.notify();
    }

    fn load_editor_bindings(&mut self, cx: &mut Context<Self>) {
        match self.storage.load_editor_bindings() {
            Ok(stored) => {
                let groups =
                    repair_stored_bindings(&stored, |path| canonical_path(path.to_path_buf()));
                let mut bindings = Vec::new();
                let mut dropped = Vec::new();
                let mut failures = Vec::new();
                for group in groups {
                    let save = group
                        .save
                        .then_some((group.canonical.as_str(), &group.binding));
                    match self.storage.repair_editor_bindings(save, &group.deletes) {
                        Ok(()) => {
                            dropped.extend(group.dropped.iter().cloned());
                            bindings.push((group.canonical.clone(), group.binding));
                        }
                        Err(error) => {
                            failures.push(format!("{}: {error}", group.canonical));
                            bindings.extend(group.stored.iter().cloned());
                        }
                    }
                }
                self.editor_bindings = bindings
                    .into_iter()
                    .map(|(path, id)| (EditorKey::File(PathBuf::from(path)), id))
                    .collect();
                let mut notes = Vec::new();
                if !dropped.is_empty() {
                    let names: Vec<String> = dropped
                        .iter()
                        .map(|path| {
                            Path::new(path)
                                .file_name()
                                .and_then(|name| name.to_str())
                                .unwrap_or(path)
                                .to_string()
                        })
                        .collect();
                    notes.push(format!(
                        "Dropped duplicate binding for {}",
                        names.join(", ")
                    ));
                }
                if !failures.is_empty() {
                    notes.push(format!(
                        "Could not update stored editor binding paths: {}",
                        failures.join("; ")
                    ));
                }
                if !notes.is_empty() {
                    self.report_error(notes.join(". "), cx);
                }
            }
            Err(error) => {
                self.report_error(format!("Could not load editor bindings: {error}"), cx);
            }
        }
    }

    /// The connection bound to the active editor, when it still exists in storage.
    pub fn active_editor_binding(&self) -> Option<ConnectionChoice> {
        let key = self.active_editor.as_ref()?;
        let connection_id = self.editor_bindings.get(key).copied()?;
        self.choice_for(connection_id)
    }

    /// Every saved connection, for the connection picker.
    pub fn connection_choices(&self) -> Vec<ConnectionChoice> {
        let open_derived = self
            .connections
            .connected_ids()
            .into_iter()
            .filter(|id| self.is_derived(*id))
            .filter_map(|id| self.profile(id).cloned())
            .collect::<Vec<_>>();
        self.saved_connections
            .iter()
            .chain(open_derived.iter())
            .map(|profile| self.choice(profile))
            .collect()
    }

    fn choice_for(&self, connection_id: ConnectionId) -> Option<ConnectionChoice> {
        let profile = self
            .saved_connections
            .iter()
            .find(|profile| profile.id == connection_id)
            .or_else(|| {
                self.connections
                    .get(connection_id)
                    .filter(|entry| entry.parent.is_some())
                    .map(|entry| &entry.profile)
            })?;
        Some(self.choice(profile))
    }

    fn choice(&self, profile: &ConnectionProfile) -> ConnectionChoice {
        ConnectionChoice {
            id: profile.id,
            name: profile.name.clone(),
            database: profile.database.clone(),
            environment: profile.environment,
            connected: self.connections.get(profile.id).is_some(),
        }
    }

    /// Resolves the connection for an action. Without an editor the navigator's
    /// connection is used. A bound connection that is saved but closed is connected
    /// now; the action then has to be run again.
    pub fn connection_for_action(
        &mut self,
        editor: Option<EditorKey>,
        rerun: RerunAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<ConnectionId, String> {
        let Some(key) = editor else {
            return self
                .connections
                .active_id()
                .ok_or_else(|| NOT_CONNECTED_MESSAGE.to_string());
        };
        match action_target(self.resolve_for_editor(&key)) {
            ActionTarget::Run(connection_id) => {
                if self.bound_connection(&key) != Some(connection_id) {
                    self.bind_editor(key, Some(connection_id), cx);
                }
                Ok(connection_id)
            }
            ActionTarget::Connect(connection_id) => {
                let name = self.connection_name(connection_id);
                if self.pending_actions.contains_key(&connection_id) {
                    return Err(format!(
                        "Connecting to {name} is already in progress. The action runs once it is connected."
                    ));
                }
                self.pending_actions.insert(
                    connection_id,
                    PendingAction {
                        window: window.window_handle(),
                        editor: key,
                        rerun,
                        target: connection_id,
                    },
                );
                if !self.connect_saved_by_id(connection_id, window, cx) {
                    self.pending_actions.remove(&connection_id);
                    return Err(NOT_CONNECTED_MESSAGE.to_string());
                }
                Err(format!(
                    "Connecting to {name}. The action runs once it is connected."
                ))
            }
            ActionTarget::Unreadable(connection_id) => Err(format!(
                "Bound connection '{}' cannot be loaded. Fix or delete it in the navigator.",
                self.connection_name(connection_id)
            )),
            ActionTarget::NoConnection => {
                if self.bound_connection(&key).is_some() {
                    self.bind_editor(key, None, cx);
                }
                Err(NOT_CONNECTED_MESSAGE.to_string())
            }
        }
    }

    /// The display name of a saved, derived or unreadable connection row.
    pub(crate) fn connection_name(&self, connection_id: ConnectionId) -> String {
        self.saved_connections
            .iter()
            .find(|profile| profile.id == connection_id)
            .map(|profile| profile.name.clone())
            .or_else(|| {
                self.profile(connection_id)
                    .map(|profile| profile.name.clone())
            })
            .or_else(|| {
                self.unreadable_connections
                    .iter()
                    .find(|row| row.id == Some(connection_id))
                    .map(|row| row.name.clone())
            })
            .unwrap_or_else(|| "unknown connection".to_string())
    }

    fn bound_connection(&self, key: &EditorKey) -> Option<ConnectionId> {
        self.editor_bindings.get(key).copied()
    }

    /// Starts connecting a saved profile. Returns false when no such profile is saved.
    fn connect_saved_by_id(
        &mut self,
        connection_id: ConnectionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match self
            .saved_connections
            .iter()
            .position(|profile| profile.id == connection_id)
        {
            Some(index) => {
                self.connect_saved(index, window, cx);
                true
            }
            None => false,
        }
    }

    /// Runs an action that waited for its connection, if its editor is still the active one.
    fn run_pending_action(panel: WeakEntity<Self>, pending: PendingAction, cx: &mut AsyncApp) {
        let PendingAction {
            window,
            editor,
            rerun,
            target,
        } = pending;
        let Ok((still_active, workspace, target_open)) = panel.read_with(cx, |panel, _| {
            (
                panel.active_editor.as_ref() == Some(&editor),
                panel.workspace.clone(),
                panel.session(target).is_some(),
            )
        }) else {
            return;
        };
        if !still_active {
            if let Err(error) = panel.update(cx, |panel, cx| {
                panel.report_error(
                    "The editor changed while its connection was opening, so the action did not run. Run it again."
                        .to_string(),
                    cx,
                );
            }) {
                tracing::error!("could not report a skipped action: {error}");
            }
            return;
        }
        if !target_open {
            if let Err(error) = panel.update(cx, |panel, cx| {
                panel.report_error(
                    "The connection for this action closed before it could run. Run it again."
                        .to_string(),
                    cx,
                );
            }) {
                tracing::error!("could not report a closed connection: {error}");
            }
            return;
        }
        // The rerun resolves its connection through the editor binding, so bind it first.
        // A derived target is bound for this session only.
        if let Err(error) = panel.update(cx, |panel, cx| {
            panel.bind_editor(editor.clone(), Some(target), cx);
        }) {
            tracing::error!("could not bind the editor to the action's connection: {error}");
            return;
        }
        let result = window.update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| rerun(workspace, window, cx))
        });
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) | Err(error) => {
                tracing::error!("could not run the action after connecting: {error}");
            }
        }
    }

    /// Start a background health check that pings one connection every 30 seconds.
    /// If that connection is lost, it is closed.
    fn start_health_check(&mut self, connection_id: ConnectionId, cx: &mut Context<Self>) {
        let runtime = self.runtime.clone();

        let task = cx.spawn(async move |this, cx| {
            let mut consecutive_timeouts: u32 = 0;
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(30))
                    .await;

                // Read the session each iteration so a replaced connection is followed
                let session = this
                    .update(cx, |panel, _cx| {
                        panel
                            .connections
                            .get(connection_id)
                            .map(|connection| connection.session.clone())
                    })
                    .ok()
                    .flatten();

                let Some(session) = session else {
                    // Connection was closed or the panel was dropped
                    break;
                };

                let probed_session = session.clone();
                let rt = runtime.clone();
                let probe = rt
                    .spawn(async move {
                        let is_closed = session.is_closed();
                        let ping = tokio::time::timeout(HEALTH_PING_TIMEOUT, session.ping())
                            .await
                            .ok();
                        (ping, is_closed)
                    })
                    .await;

                let outcome = match probe {
                    Ok((ping, is_closed)) => {
                        consecutive_timeouts = if ping.is_none() {
                            consecutive_timeouts.saturating_add(1)
                        } else {
                            0
                        };
                        classify_ping(ping, is_closed, consecutive_timeouts)
                    }
                    Err(_) => HealthOutcome::Lost,
                };

                match outcome {
                    HealthOutcome::Healthy => {}
                    HealthOutcome::ServerError(message) => {
                        tracing::warn!("health check returned a server error: {message}");
                    }
                    HealthOutcome::TimedOut => {
                        tracing::warn!(
                            "health check ping timed out ({consecutive_timeouts} in a row)"
                        );
                    }
                    HealthOutcome::Lost => {
                        tracing::warn!("health check failed, marking connection as lost");
                        let transaction_lost = probed_session.in_transaction();
                        this.update(cx, |panel, cx| {
                            let still_current =
                                panel
                                    .connections
                                    .get(connection_id)
                                    .is_some_and(|connection| {
                                        Arc::ptr_eq(&connection.session, &probed_session)
                                    });
                            if still_current {
                                let message = if transaction_lost {
                                    "Connection lost. An open transaction was lost with the connection."
                                } else {
                                    "Connection lost. Click a saved connection to reconnect."
                                };
                                panel.report_error(message.to_string(), cx);
                                panel.disconnect(connection_id, cx);
                            }
                        })
                        .ok();
                        break;
                    }
                }
            }
        });

        if let Some(entry) = self.connections.get_mut(connection_id) {
            entry.health_check_task = Some(task);
        }
    }

    /// Returns true if there are saved connections in storage.
    pub fn has_saved_connections(&self) -> bool {
        !self.saved_connections.is_empty() || !self.unreadable_connections.is_empty()
    }

    /// The editor the workspace is showing, as a binding key.
    pub fn active_editor(&self) -> Option<EditorKey> {
        self.active_editor.clone()
    }

    pub fn active_connection_id(&self) -> Option<ConnectionId> {
        self.connections.active_id()
    }

    pub fn selected_connection(&self) -> Option<ConnectionId> {
        self.connections.selected()
    }

    pub fn connected_ids(&self) -> Vec<ConnectionId> {
        self.connections.connected_ids()
    }

    pub fn session(&self, connection_id: ConnectionId) -> Option<Arc<dyn DatabaseSession>> {
        self.connections
            .get(connection_id)
            .map(|connection| connection.session.clone())
    }

    pub fn profile(&self, connection_id: ConnectionId) -> Option<&ConnectionProfile> {
        self.connections
            .get(connection_id)
            .map(|connection| &connection.profile)
    }

    pub fn schema_error(&self, connection_id: ConnectionId) -> Option<&str> {
        self.connections
            .get(connection_id)
            .and_then(|connection| connection.schema_error.as_deref())
    }

    pub fn schema_tree(&self, connection_id: ConnectionId) -> Option<&SchemaTree> {
        self.connections
            .get(connection_id)
            .and_then(|connection| connection.schema_tree.as_ref())
    }

    pub fn environment(&self, connection_id: ConnectionId) -> Option<Environment> {
        self.profile(connection_id)
            .map(|profile| profile.environment)
    }

    pub fn active_session(&self) -> Option<Arc<dyn DatabaseSession>> {
        self.active_connection_id()
            .and_then(|connection_id| self.session(connection_id))
    }

    pub fn active_profile(&self) -> Option<&ConnectionProfile> {
        self.active_connection()
            .map(|connection| &connection.profile)
    }

    pub fn active_schema_tree(&self) -> Option<&SchemaTree> {
        self.active_connection()
            .and_then(|connection| connection.schema_tree.as_ref())
    }

    pub fn active_environment(&self) -> Option<Environment> {
        self.active_profile().map(|profile| profile.environment)
    }

    fn active_connection(&self) -> Option<&ActiveConnection> {
        self.active_connection_id()
            .and_then(|connection_id| self.connections.get(connection_id))
    }

    /// Returns the tokio runtime used for database operations.
    pub fn runtime(&self) -> Arc<Runtime> {
        self.runtime.clone()
    }

    /// Save a query to the history store.
    pub fn save_to_history(&mut self, sql: &str, cx: &mut Context<Self>) {
        let database = self
            .active_profile()
            .map(|p| p.database.as_str())
            .unwrap_or("");
        let record = pgblade_core::query::QueryRecord {
            id: pgblade_core::query::QueryId::new(),
            sql: sql.to_string(),
            classification: pgblade_core::classifier::classify_sql(sql),
            executed_at: chrono::Utc::now(),
            duration_ms: None,
            row_count: None,
            error: None,
            database: database.to_string(),
        };
        if let Err(error) = self.storage.save_query(&record) {
            self.report_error(format!("Could not save query history: {error}"), cx);
        }
    }

    pub fn load_history(
        &self,
    ) -> Result<Vec<pgblade_core::query::QueryRecord>, pgblade_core::storage::StorageError> {
        self.storage.load_recent_history(100)
    }

    /// Saves the SQL as a bookmark, named by its first line (up to 50 chars).
    pub fn save_bookmark(&mut self, sql: &str, cx: &mut Context<Self>) {
        let name: String = sql
            .lines()
            .next()
            .unwrap_or("Query")
            .chars()
            .take(50)
            .collect();
        if let Err(error) = self.storage.save_bookmark(&name, sql) {
            self.report_error(format!("Could not save bookmark: {error}"), cx);
        }
    }

    pub fn load_bookmarks(
        &self,
    ) -> Result<Vec<(String, String, String, String)>, pgblade_core::storage::StorageError> {
        self.storage.load_bookmarks()
    }

    /// Closes one connection. Its session, SSH tunnel and background tasks are dropped.
    pub fn disconnect(&mut self, connection_id: ConnectionId, cx: &mut Context<Self>) {
        self.close_connections(connection_id);
        self.show_form = false;
        self.ssh_enabled = false;
        // Reload saved connections so the list is fresh
        self.reload_saved_connections(cx);
        tracing::info!(
            "connection closed, {} still open",
            self.connections.connected_ids().len()
        );
        cx.notify();
    }

    /// Disconnects after resolving pending table edits and an open transaction on the connection.
    pub fn request_disconnect(
        &mut self,
        connection_id: ConnectionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.resolve_before_close(connection_id, CloseIntent::Disconnect, window, cx);
    }

    /// Runs the close that `intent` names once nothing blocks it. Pending table edits are saved
    /// or discarded first, then an open transaction is committed or rolled back. A failed save
    /// or transaction end keeps the connection open and reports why.
    fn resolve_before_close(
        &mut self,
        connection_id: ConnectionId,
        intent: CloseIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dirty = self.editors_with_pending_changes(connection_id, cx);
        let session = self.session(connection_id);
        let transaction_open = session
            .as_ref()
            .is_some_and(|session| session.in_transaction());
        match next_close_prompt(!dirty.is_empty(), transaction_open) {
            ClosePrompt::Clear => self.finish_close(connection_id, intent, window, cx),
            ClosePrompt::PendingEdits => {
                self.prompt_pending_edits(dirty, connection_id, intent, window, cx)
            }
            ClosePrompt::OpenTransaction => {
                let Some(session) = session else {
                    return;
                };
                let aborted = session.transaction_aborted();
                self.prompt_open_transaction(session, aborted, connection_id, intent, window, cx)
            }
        }
    }

    fn editors_with_pending_changes(
        &self,
        connection_id: ConnectionId,
        cx: &App,
    ) -> Vec<Entity<TableDataEditor>> {
        let Some(workspace) = self.workspace.upgrade() else {
            return Vec::new();
        };
        workspace
            .read(cx)
            .items_of_type::<TableDataEditor>(cx)
            .filter(|editor| editor.read(cx).has_pending_changes_on(connection_id))
            .collect()
    }

    fn finish_close(
        &mut self,
        connection_id: ConnectionId,
        intent: CloseIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match intent {
            CloseIntent::Disconnect => self.disconnect(connection_id, cx),
            CloseIntent::Delete => self.confirm_delete(connection_id, window, cx),
        }
    }

    fn prompt_pending_edits(
        &mut self,
        dirty: Vec<Entity<TableDataEditor>>,
        connection_id: ConnectionId,
        intent: CloseIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            "Table edits are pending on this connection",
            Some("Save them, discard them, or cancel."),
            &["Save", "Discard", "Cancel"],
            cx,
        );
        let panel = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let Ok(choice) = answer.await else {
                return;
            };
            match choice {
                0 => {
                    if !save_editors_and_wait(&dirty, cx).await {
                        if let Err(error) = panel.update(cx, |panel, cx| {
                            panel.report_error(SAVE_NOT_APPLIED.to_string(), cx)
                        }) {
                            tracing::warn!(%error, "connection panel closed before the save error was shown");
                        }
                        return;
                    }
                }
                1 => {
                    for editor in dirty {
                        editor.update(cx, |editor, cx| editor.discard_pending_changes(cx));
                    }
                }
                _ => return,
            }
            if let Err(error) = panel.update_in(cx, |panel, window, cx| {
                panel.resolve_before_close(connection_id, intent, window, cx);
            }) {
                tracing::warn!(%error, "connection panel closed before the close resumed");
            }
        })
        .detach();
    }

    /// An aborted transaction cannot commit, so the prompt offers Rollback and Cancel only.
    fn prompt_open_transaction(
        &mut self,
        session: Arc<dyn DatabaseSession>,
        aborted: bool,
        connection_id: ConnectionId,
        intent: CloseIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (title, detail, labels): (&str, &str, &[&str]) = if aborted {
            (
                "The open transaction failed and cannot commit",
                "Roll it back, or cancel the close.",
                &["Rollback", "Cancel"],
            )
        } else {
            (
                "A transaction is open on this connection",
                "Commit it, roll it back, or cancel.",
                &["Commit", "Rollback", "Cancel"],
            )
        };
        let answer = window.prompt(PromptLevel::Warning, title, Some(detail), labels, cx);
        let panel = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let Ok(choice) = answer.await else {
                return;
            };
            let commit = match (aborted, choice) {
                (false, 0) => true,
                (false, 1) | (true, 0) => false,
                _ => return,
            };
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    if commit {
                        session.commit().await
                    } else {
                        session.rollback().await
                    }
                })
                .await;
            match outcome {
                Ok(()) => {
                    if let Err(error) = panel.update_in(cx, |panel, window, cx| {
                        panel.resolve_before_close(connection_id, intent, window, cx);
                    }) {
                        tracing::warn!(%error, "connection panel closed before the close resumed");
                    }
                }
                Err(error) => {
                    if let Err(update_error) = panel.update(cx, |panel, cx| {
                        panel.report_error(format!("Could not end the transaction: {error}"), cx)
                    }) {
                        tracing::warn!(%update_error, "connection panel closed before the error was shown");
                    }
                }
            }
        })
        .detach();
    }

    /// Drops a connection and every connection derived from it. Derived connections are
    /// session-only, so their editor bindings are forgotten with them.
    fn close_connections(&mut self, connection_id: ConnectionId) {
        for id in connections_to_close(connection_id, &self.open_connections()) {
            if self.is_derived(id) {
                self.editor_bindings.retain(|_, bound| *bound != id);
            }
            self.pending_actions.remove(&id);
            self.connections.remove(id);
            self.expanded_nodes.retain(|key| key.connection() != id);
        }
    }

    /// Returns a formatted status bar string for the active connection, showing its uptime.
    pub fn status_bar_text(&self) -> Option<String> {
        let connection = self.active_connection()?;
        let profile = &connection.profile;
        let secs = connection.connected_at.elapsed().as_secs();
        let uptime = if secs < 60 {
            format!("{secs}s")
        } else if secs < 3600 {
            format!("{}m", secs / 60)
        } else {
            format!("{}h", secs / 3600)
        };
        Some(format!("{}@{} ({uptime})", profile.database, profile.host))
    }

    /// Deletes a saved connection after resolving its pending edits and open transaction, then
    /// asks for confirmation. The profile is captured by id, so the answer cannot delete a
    /// different row if the list changes while the prompt is open.
    fn delete_connection(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(conn) = self.saved_connections.get(index) else {
            return;
        };
        let id = conn.id;
        self.resolve_before_close(id, CloseIntent::Delete, window, cx);
    }

    fn confirm_delete(&mut self, id: ConnectionId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self
            .saved_connections
            .iter()
            .find(|conn| conn.id == id)
            .map(|conn| conn.name.clone())
        else {
            tracing::warn!("delete requested for a connection that no longer exists");
            return;
        };
        let message = format!("Delete connection '{name}'?");
        let answer = window.prompt(
            PromptLevel::Warning,
            &message,
            Some("Its saved password will be removed from the keychain."),
            &["Delete", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if let Ok(0) = answer.await {
                this.update(cx, |panel, cx| panel.remove_connection(id, cx))
                    .ok();
            }
        })
        .detach();
    }

    fn remove_connection(&mut self, id: ConnectionId, cx: &mut Context<Self>) {
        if let Err(error) = self.storage.delete_connection(&id) {
            self.error_message = Some(format!("Could not delete connection: {error}"));
            cx.notify();
            return;
        }
        self.reload_saved_connections(cx);
        if let Err(error) = self.storage.delete_editor_bindings_for_connection(&id) {
            self.report_error(
                format!("Could not remove the editor bindings of the deleted connection: {error}"),
                cx,
            );
        }
        self.editor_bindings.retain(|_, bound| *bound != id);
        self.pending_actions.remove(&id);
        self.close_connections(id);
        Self::delete_stored_password(id.credentials_url(), cx);
        cx.notify();
    }

    fn delete_unreadable_connection(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.unreadable_connections.get(index).cloned() else {
            return;
        };
        if let Err(error) = self.storage.delete_connection_row(row.rowid) {
            self.report_error(
                format!("Could not delete connection '{}': {error}", row.name),
                cx,
            );
            return;
        }
        if let Some(id) = row.id {
            Self::delete_stored_password(id.credentials_url(), cx);
        }
        self.reload_saved_connections(cx);
        cx.notify();
    }

    fn delete_stored_password(credentials_url: String, cx: &mut Context<Self>) {
        let provider = zed_credentials_provider::global(cx);
        cx.spawn(async move |this, cx| {
            if let Err(error) = provider.delete_credentials(&credentials_url, cx).await {
                tracing::warn!("failed to delete connection password: {error}");
                this.update(cx, |panel, cx| {
                    panel.error_message = Some(format!(
                        "Connection was deleted but its keychain password could not be removed: {error}"
                    ));
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Child-row actions (SQL generation, previews, admin queries) run on the
    /// active connection, so they are offered only for it.
    fn is_actionable(&self, connection_id: ConnectionId) -> bool {
        self.active_connection_id() == Some(connection_id)
    }

    fn toggle_node(&mut self, key: &NodeKey, cx: &mut Context<Self>) {
        if !self.expanded_nodes.remove(key) {
            self.expanded_nodes.insert(key.clone());
        }
        cx.notify();
    }

    /// Selects an open connection and points completions at its schema.
    pub fn select_connection(&mut self, connection_id: ConnectionId, cx: &mut Context<Self>) {
        if !self.connections.select(connection_id) {
            return;
        }
        cx.notify();
    }

    /// The connection a workspace action acts on: the selected one, or the only
    /// open one. With several open and none selected, the user is asked to select.
    fn target_connection(&mut self, cx: &mut Context<Self>) -> Option<ConnectionId> {
        if let Some(connection_id) = self.connections.active_id() {
            return Some(connection_id);
        }
        if self.connections.connected_ids().len() > 1 {
            self.report_error(
                "Select a connection in the navigator first.".to_string(),
                cx,
            );
        }
        None
    }

    /// Whether the connection commits each statement itself (auto-commit) or keeps one
    /// transaction open until it is committed or rolled back.
    pub fn auto_commit(&self, connection_id: ConnectionId) -> bool {
        self.connections
            .get(connection_id)
            .is_some_and(|connection| connection.auto_commit)
    }

    pub fn toggle_auto_commit(&mut self, connection_id: ConnectionId, cx: &mut Context<Self>) {
        let Some(connection) = self.connections.get(connection_id) else {
            return;
        };
        // Auto-commit would apply the next statement inside the open transaction without saying so
        if !connection.auto_commit && connection.session.in_transaction() {
            self.report_error(
                "Commit or roll back the open transaction first".to_string(),
                cx,
            );
            return;
        }
        let Some(connection) = self.connections.get_mut(connection_id) else {
            return;
        };
        connection.auto_commit = !connection.auto_commit;
        connection.session.set_auto_commit(connection.auto_commit);
        cx.notify();
    }

    /// Commits or rolls back the open transaction of a connection. A failure is reported
    /// and leaves the transaction as the session tracks it.
    pub fn end_transaction(
        &mut self,
        connection_id: ConnectionId,
        commit: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session(connection_id) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    if commit {
                        session.commit().await
                    } else {
                        session.rollback().await
                    }
                })
                .await;
            if let Err(error) = outcome {
                this.update(cx, |panel, cx| {
                    panel.report_error(format!("Could not end the transaction: {error}"), cx)
                })
                .ok();
            }
            this.update(cx, |_, cx| cx.notify()).ok();
        })
        .detach();
    }

    pub fn disconnect_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(connection_id) = self.target_connection(cx) {
            self.request_disconnect(connection_id, window, cx);
        }
    }

    pub fn refresh_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(connection_id) = self.target_connection(cx) {
            self.fetch_schema(connection_id, cx);
        }
    }

    /// The open connection that owns `session`, if any.
    pub fn connection_for_session(
        &self,
        session: &Arc<dyn DatabaseSession>,
    ) -> Option<ConnectionId> {
        self.connections
            .connected_ids()
            .into_iter()
            .find(|connection_id| {
                self.session(*connection_id)
                    .is_some_and(|open| Arc::ptr_eq(&open, session))
            })
    }

    fn edit_connection(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = self.saved_connections.get(index).cloned() else {
            return;
        };
        self.prefill_form_from_profile(&profile, window, cx);
        self.form_is_copy = false;
        self.show_form = true;
        self.error_message = None;
        cx.notify();
    }

    /// Opens the form with a copy of a saved connection under a new id. The
    /// keychain password is not copied, so it has to be entered again.
    fn duplicate_connection(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = self.saved_connections.get(index).cloned() else {
            return;
        };
        let copy = ConnectionProfile {
            id: ConnectionId::new(),
            name: format!("{} (copy)", profile.name),
            ..profile
        };
        self.prefill_form_from_profile(&copy, window, cx);
        self.editing_connection_id = None;
        self.form_is_copy = true;
        self.show_form = true;
        self.error_message = None;
        cx.notify();
    }

    fn is_expanded(&self, key: &NodeKey) -> bool {
        self.expanded_nodes.contains(key)
    }

    /// What a table's data editor reads from this panel's connection for `connection_id`. None
    /// while that connection is not open.
    pub(crate) fn data_editor_source(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        table: &str,
    ) -> Option<EditorSource> {
        let session = self.session(connection_id)?;
        Some(EditorSource {
            target: TableTarget {
                connection_id,
                schema: schema.to_string(),
                table: table.to_string(),
            },
            connection_name: self.connection_name(connection_id),
            // An unknown environment is treated as production, so saves always confirm.
            environment: self
                .environment(connection_id)
                .unwrap_or(Environment::Production),
            session,
            runtime: self.runtime(),
            meta: TableMeta::for_table(self.schema_tree(connection_id), schema, table),
        })
    }

    /// Opens the data editor for a table on `connection_id`, or focuses the one already open.
    pub(crate) fn open_data_editor(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        table: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let Some(source) = self.data_editor_source(connection_id, schema, table) else {
            return;
        };
        let panel = cx.entity();
        workspace.update(cx, |workspace, cx| {
            open_table_data_editor(workspace, source, Some(panel), window, cx);
        });
    }

    /// Opens the structure view for a table on `connection_id`, or focuses the one already open.
    pub(crate) fn open_structure_view(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        table: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let Some(source) = self.structure_source(connection_id, schema, table) else {
            return;
        };
        let panel = cx.entity();
        workspace.update(cx, |workspace, cx| {
            crate::structure_view::open_structure_view(workspace, source, Some(panel), window, cx);
        });
    }

    /// Generate a SELECT statement for a table and insert it into the active editor.
    fn generate_select(
        &self,
        schema: &str,
        table: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = select_preview_sql(schema, table);

        if let Some(workspace) = self.workspace.upgrade() {
            workspace.update(cx, |workspace, cx| {
                if let Some(active_item) = workspace.active_item(cx)
                    && let Some(editor) = active_item.act_as::<Editor>(cx)
                {
                    editor.update(cx, |editor, cx| {
                        let text = editor.text(cx);
                        let insert_text = if text.is_empty() {
                            sql
                        } else {
                            format!("\n\n{sql}")
                        };
                        editor.move_to_end(&editor::actions::MoveToEnd, window, cx);
                        editor.insert(&insert_text, window, cx);
                    });
                }
            });
        }
    }

    /// Generate an INSERT statement template for a table and insert it into the active editor.
    fn generate_insert(
        &self,
        schema: &str,
        table: &str,
        columns: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = insert_template_sql(schema, table, columns);
        self.insert_sql_into_editor(&sql, window, cx);
    }

    /// Generate an UPDATE statement template for a table and insert it into the active editor.
    fn generate_update(
        &self,
        schema: &str,
        table: &str,
        columns: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = update_template_sql(schema, table, columns);
        self.insert_sql_into_editor(&sql, window, cx);
    }

    /// Generate a CREATE INDEX template for a table and insert it into the active editor.
    fn generate_create_index(
        &self,
        schema: &str,
        table: &str,
        columns: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = create_index_template_sql(schema, table, columns);
        self.insert_sql_into_editor(&sql, window, cx);
    }

    /// Insert SQL text into the active editor at the end.
    fn insert_sql_into_editor(&self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(workspace) = self.workspace.upgrade() {
            let sql = sql.to_string();
            workspace.update(cx, |workspace, cx| {
                if let Some(active_item) = workspace.active_item(cx)
                    && let Some(editor) = active_item.act_as::<Editor>(cx)
                {
                    editor.update(cx, |editor, cx| {
                        let text = editor.text(cx);
                        let prefix = if text.is_empty() { "" } else { "\n\n" };
                        editor.move_to_end(&editor::actions::MoveToEnd, window, cx);
                        editor.insert(&format!("{prefix}{sql}"), window, cx);
                    });
                }
            });
        }
    }

    /// The result tab label for an admin action on the active connection.
    fn admin_result_label(&self, title: &str) -> Option<String> {
        let connection_id = self.active_connection_id()?;
        Some(crate::metadata_result_label(
            title,
            &self.connection_name(connection_id),
        ))
    }

    /// Run a catalog or admin query on the active connection and show it in the result panel.
    fn execute_metadata_in_result_panel(
        &self,
        sql: &str,
        label: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(connection_id) = self.active_connection_id() else {
            return;
        };
        self.execute_metadata_on_connection(connection_id, sql, label, window, cx);
    }

    /// Exports every row of a table through the save dialog, on the table's connection.
    fn export_table(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        table: &str,
        format: ExportFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session(connection_id) else {
            return;
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let job = ExportJob {
            session,
            runtime: self.runtime.clone(),
            sql: format!("SELECT * FROM {}", qualified_table_name(schema, table)),
            format,
            source_table: Some((schema.to_string(), table.to_string())),
            directory: project_root_directory(workspace.read(cx).project(), cx),
        };
        workspace.update(cx, |workspace, cx| {
            workspace.open_panel::<ResultPanel>(window, cx);
            if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
                result_panel.update(cx, |panel, cx| panel.start_export(job, cx));
            }
        });
    }

    /// Run a catalog or admin query on the given connection and show it in the result panel.
    fn execute_metadata_on_connection(
        &self,
        connection_id: ConnectionId,
        sql: &str,
        label: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session(connection_id) else {
            return;
        };
        let runtime = self.runtime.clone();
        let sql = sql.to_string();
        if let Some(workspace) = self.workspace.upgrade() {
            workspace.update(cx, |workspace, cx| {
                workspace.open_panel::<ResultPanel>(window, cx);
                if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
                    result_panel.update(cx, |panel, cx| {
                        panel.run_metadata_query(sql, label, session, runtime, cx);
                    });
                }
            });
        }
    }

    /// Run a write action on the given connection. The statement goes through the same
    /// confirmation prompt as the run commands, using that connection's environment.
    fn run_write_action(
        &self,
        connection_id: ConnectionId,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session(connection_id) else {
            return;
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let runtime = self.runtime.clone();
        let environment = self
            .environment(connection_id)
            .unwrap_or(Environment::Production);

        let result_panel = workspace.update(cx, |workspace, cx| {
            workspace.open_panel::<ResultPanel>(window, cx);
            workspace.panel::<ResultPanel>(cx)
        });
        let Some(result_panel) = result_panel else {
            return;
        };

        let statements = vec![sql];
        let confirmed_statements = statements.clone();
        crate::run_with_confirmation(&statements, environment, false, window, cx, move |app| {
            result_panel.update(app, |panel, cx| {
                panel.run_statements(confirmed_statements, session, runtime, None, cx);
            });
        });
    }

    /// Run SELECT COUNT(*) for a table and show the result.
    fn count_table(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        table: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = format!(
            "SELECT COUNT(*) AS row_count FROM {}",
            qualified_table_name(schema, table)
        );
        self.execute_metadata_on_connection(connection_id, &sql, None, window, cx);
    }

    /// Run TRUNCATE TABLE for a table.
    fn truncate_table(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        table: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = format!("TRUNCATE TABLE {}", qualified_table_name(schema, table));
        self.run_write_action(connection_id, sql, window, cx);
    }

    /// Run ANALYZE for a table (VACUUM cannot run inside a transaction).
    fn vacuum_table(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        table: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = format!("ANALYZE {}", qualified_table_name(schema, table));
        self.run_write_action(connection_id, sql, window, cx);
    }

    /// Refresh a materialized view.
    fn refresh_materialized_view(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = format!(
            "REFRESH MATERIALIZED VIEW {}",
            qualified_table_name(schema, name)
        );
        self.run_write_action(connection_id, sql, window, cx);
    }

    /// The CREATE statement for a table, view, or materialized view of `connection_id`, from
    /// that connection's schema tree.
    pub(crate) fn table_ddl(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        table: &str,
    ) -> Option<String> {
        table_ddl(self.schema_tree(connection_id)?, schema, table)
    }

    /// Show DDL for a table of `connection_id`. Each connection has its own schema tree, so
    /// the object's own connection is used rather than the active one.
    fn show_ddl(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        table: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ddl) = self.table_ddl(connection_id, schema, table) else {
            return;
        };

        if let Some(workspace) = self.workspace.upgrade() {
            workspace.update(cx, |workspace, cx| {
                workspace.open_panel::<ResultPanel>(window, cx);
                if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
                    result_panel.update(cx, |panel, cx| {
                        panel.show_ddl(ddl, cx);
                    });
                }
            });
        }
    }

    /// Show the SQL definition of a view or materialized view.
    fn show_view_definition(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        view_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let safe_schema = sql_string_literal(schema);
        let safe_name = sql_string_literal(view_name);
        let sql = format!(
            "SELECT definition FROM pg_views WHERE schemaname = {safe_schema} AND viewname = {safe_name} \
             UNION ALL \
             SELECT definition FROM pg_matviews WHERE schemaname = {safe_schema} AND matviewname = {safe_name}"
        );
        self.execute_metadata_on_connection(connection_id, &sql, None, window, cx);
    }

    /// Shows the source of one overload. The identity arguments select it, because overloads
    /// share a name.
    pub(crate) fn show_function_source(
        &self,
        connection_id: ConnectionId,
        func_name: &str,
        schema: &str,
        arguments: &str,
        cx: &mut Context<Self>,
    ) {
        let sql =
            pgblade_postgres::introspection::function_definition_sql(schema, func_name, arguments);
        let subject = format!("the source of {schema}.{func_name}({arguments})");
        let header = format!(
            "-- Function: {schema}.{func_name}({arguments})\n\
             -- Edit below and execute with Cmd+Enter to update\n\n"
        );
        self.show_definition(connection_id, sql, subject, header, cx);
    }

    /// Runs the action chosen in the database object search. Each action names its own
    /// connection, so a search across databases never acts on the active one by accident.
    pub(crate) fn perform_object_action(
        &mut self,
        action: ObjectAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ObjectAction::OpenData {
                connection_id,
                schema,
                name,
            } => self.open_data_editor(connection_id, &schema, &name, window, cx),
            ObjectAction::ShowSource {
                connection_id,
                schema,
                name,
                arguments,
            } => self.show_function_source(connection_id, &name, &schema, &arguments, cx),
            ObjectAction::ShowDdl {
                connection_id,
                schema,
                name,
            } => self.show_sequence_ddl(connection_id, &schema, &name, cx),
            ObjectAction::Reveal {
                connection_id,
                schema,
                kind,
            } => self.reveal_object(connection_id, &schema, kind, cx),
        }
    }

    /// Sequence DDL is read from the connection's own catalog, so it works for any open
    /// connection, not only the active one.
    pub(crate) fn show_sequence_ddl(
        &self,
        connection_id: ConnectionId,
        schema: &str,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        let sql = format!(
            "SELECT format('CREATE SEQUENCE %I.%I AS %s START WITH %s INCREMENT BY %s \
             MINVALUE %s MAXVALUE %s CACHE %s%s;', schemaname, sequencename, data_type, \
             start_value, increment_by, min_value, max_value, cache_size, \
             CASE WHEN cycle THEN ' CYCLE' ELSE '' END) AS definition \
             FROM pg_sequences WHERE schemaname = {} AND sequencename = {}",
            sql_string_literal(schema),
            sql_string_literal(name),
        );
        let subject = format!("the DDL of sequence {schema}.{name}");
        self.show_definition(connection_id, sql, subject, String::new(), cx);
    }

    /// Runs a definition query on `connection_id` and shows the text in the result panel.
    /// Every failure is reported to the user, not only logged.
    fn show_definition(
        &self,
        connection_id: ConnectionId,
        sql: String,
        subject: String,
        header: String,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session(connection_id) else {
            self.notify_failure(
                format!("Could not load {subject}: the connection is not open."),
                cx,
            );
            return;
        };
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .spawn(async move { session.execute(&sql).await })
                .await;
            let outcome = match result {
                Ok(Ok(result_set)) => match result_set.rows.first().and_then(|row| row.first()) {
                    Some(cell) => Ok(format!("{header}{}", cell.display())),
                    None => Err(format!("No definition was returned for {subject}.")),
                },
                Ok(Err(error)) => Err(format!("Could not load {subject}: {error}")),
                Err(error) => Err(format!("Could not load {subject}: {error}")),
            };
            this.update(&mut *cx, |panel, cx| match outcome {
                Ok(ddl) => panel.show_in_result_panel(ddl, cx),
                Err(message) => panel.notify_failure(message, cx),
            })
            .ok();
        })
        .detach();
    }

    fn show_in_result_panel(&self, ddl: String, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            tracing::error!("workspace closed before the definition could be shown");
            return;
        };
        workspace.update(cx, |workspace, cx| {
            match workspace.panel::<ResultPanel>(cx) {
                Some(result_panel) => {
                    result_panel.update(cx, |panel, cx| panel.show_ddl(ddl, cx));
                }
                None => {
                    workspace.show_toast(
                        workspace::Toast::new(
                            workspace::notifications::NotificationId::unique::<Self>(),
                            "The result panel is not available to show this definition."
                                .to_string(),
                        ),
                        cx,
                    );
                }
            }
        });
    }

    /// Logs a failure and shows it in a workspace toast.
    fn notify_failure(&self, message: String, cx: &mut Context<Self>) {
        tracing::error!("{message}");
        if let Some(workspace) = self.workspace.upgrade() {
            workspace.update(cx, |workspace, cx| {
                workspace.show_toast(
                    workspace::Toast::new(
                        workspace::notifications::NotificationId::unique::<Self>(),
                        message,
                    ),
                    cx,
                );
            });
        }
    }

    /// Makes `connection_id` the active connection and expands its navigator path down to the
    /// category of `kind`. The navigator has no row selection, so expanding is the reveal.
    fn reveal_object(
        &mut self,
        connection_id: ConnectionId,
        schema: &str,
        kind: ObjectKind,
        cx: &mut Context<Self>,
    ) {
        self.select_connection(connection_id, cx);
        self.expanded_nodes
            .insert(NodeKey::Connection(connection_id));
        self.expanded_nodes.insert(NodeKey::Database(connection_id));
        self.expanded_nodes.insert(NodeKey::Schema {
            connection: connection_id,
            schema: schema.to_string(),
        });
        self.expanded_nodes.insert(NodeKey::Category {
            connection: connection_id,
            schema: schema.to_string(),
            category: kind.category(),
        });
        cx.notify();
    }

    /// Show the source code of a trigger as DDL in the result panel.
    fn show_trigger_source(
        &self,
        connection_id: ConnectionId,
        trigger_name: &str,
        table_name: &str,
        schema: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session(connection_id) else {
            return;
        };
        let runtime = self.runtime.clone();
        let safe_trigger = sql_string_literal(trigger_name);
        let safe_table = sql_string_literal(table_name);
        let safe_schema = sql_string_literal(schema);
        let sql = format!(
            "SELECT pg_get_triggerdef(t.oid, true) AS definition \
             FROM pg_trigger t \
             JOIN pg_class c ON c.oid = t.tgrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE t.tgname = {safe_trigger} \
             AND c.relname = {safe_table} \
             AND n.nspname = {safe_schema}"
        );
        let trigger_display = format!("{schema}.{table_name}.{trigger_name}");

        cx.spawn(async move |this, cx| {
            let result = runtime
                .spawn(async move { session.execute(&sql).await })
                .await;

            match result {
                Ok(Ok(result_set)) => {
                    let definition = result_set
                        .rows
                        .first()
                        .and_then(|row| row.first())
                        .map(|cell| cell.display())
                        .unwrap_or_else(|| {
                            format!("-- Could not fetch definition for {trigger_display}")
                        });

                    let ddl = format!(
                        "-- Trigger: {trigger_display}\n\
                         -- Edit below and execute with Cmd+Enter to update\n\n\
                         {definition}"
                    );

                    this.update(&mut *cx, |panel, cx| {
                        if let Some(workspace) = panel.workspace.upgrade() {
                            workspace.update(cx, |workspace, cx| {
                                if let Some(result_panel) = workspace.panel::<ResultPanel>(cx) {
                                    result_panel.update(cx, |rpanel, cx| {
                                        rpanel.show_ddl(ddl, cx);
                                    });
                                }
                            });
                        }
                    })
                    .ok();
                }
                Ok(Err(e)) => {
                    tracing::error!("failed to fetch trigger source: {e}");
                }
                Err(e) => {
                    tracing::error!("runtime error fetching trigger source: {e}");
                }
            }
        })
        .detach();
    }

    /// Render a trigger row with a SRC button that fetches the trigger definition.
    #[allow(clippy::too_many_arguments)]
    fn render_trigger_row(
        &self,
        key: &NodeKey,
        label: &str,
        trigger_name: &str,
        table_name: &str,
        schema_name: &str,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let actionable = self.is_actionable(key.connection());
        let connection_id = key.connection();
        let node_id = key.element_id();
        let id = SharedString::from(format!("tree-{node_id}"));
        let trigger_for_src = trigger_name.to_string();
        let table_for_src = table_name.to_string();
        let schema_for_src = schema_name.to_string();

        ListItem::new(id)
            .indent_level(depth)
            .indent_step_size(px(12.))
            .spacing(ListItemSpacing::ExtraDense)
            .when(actionable, |item| {
                item.end_slot_on_hover(
                    IconButton::new(SharedString::from(format!("src-{node_id}")), IconName::Code)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .style(ButtonStyle::Subtle)
                        .tooltip(Tooltip::text("View Source"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.show_trigger_source(
                                connection_id,
                                &trigger_for_src,
                                &table_for_src,
                                &schema_for_src,
                                window,
                                cx,
                            );
                        })),
                )
            })
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Icon::new(IconName::DatabaseZap)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(Label::new(label.to_string()).size(LabelSize::Small)),
            )
            .into_any_element()
    }

    /// Generate CREATE TABLE DDL from introspected schema information.
    pub fn generate_ddl(table: &TableEntry) -> String {
        let kind_keyword = match table.info.kind {
            TableKind::View => "VIEW",
            TableKind::MaterializedView => "MATERIALIZED VIEW",
            TableKind::Table => "TABLE",
        };

        if matches!(
            table.info.kind,
            TableKind::View | TableKind::MaterializedView
        ) {
            // For views we don't have the SELECT definition, show a placeholder. The name stays out
            // of the comment line, where a newline in it would turn the rest into live SQL.
            return format!(
                "-- DDL for {kind_keyword} (view definition not available via introspection)\n\
                 CREATE {kind_keyword} {qualified} AS\n  SELECT ...;\n",
                qualified = qualified_table_name(&table.info.schema, &table.info.name),
            );
        }

        let mut ddl = format!(
            "CREATE TABLE {} (\n",
            qualified_table_name(&table.info.schema, &table.info.name)
        );

        let col_count = table.columns.len();
        for (i, col) in table.columns.iter().enumerate() {
            let not_null = if col.nullable { "" } else { " NOT NULL" };
            let default = col
                .default_value
                .as_ref()
                .map(|d| format!(" DEFAULT {d}"))
                .unwrap_or_default();
            let trailing_comma = if i + 1 < col_count { "," } else { "" };
            ddl.push_str(&format!(
                "    {} {}{}{}{}\n",
                quoted_identifier(&col.name),
                col.data_type,
                not_null,
                default,
                trailing_comma
            ));
        }

        // Primary key constraint
        let pk_cols: Vec<&str> = table
            .columns
            .iter()
            .filter(|c| c.is_primary_key)
            .map(|c| c.name.as_str())
            .collect();
        if !pk_cols.is_empty() {
            let pk_list = pk_cols
                .iter()
                .map(|c| quoted_identifier(c))
                .collect::<Vec<_>>()
                .join(", ");
            // Add comma after last column if we have a PK
            if col_count > 0 {
                // Replace last newline to add comma
                if ddl.ends_with('\n') {
                    ddl.pop();
                    // Find and replace the last non-comma character before newline
                    if !ddl.ends_with(',') {
                        ddl.push(',');
                    }
                    ddl.push('\n');
                }
            }
            ddl.push_str(&format!(
                "    CONSTRAINT {} PRIMARY KEY ({})\n",
                quoted_identifier(&format!("{}_pkey", table.info.name)),
                pk_list
            ));
        }

        ddl.push_str(");\n");

        // Indexes (non-PK)
        for idx in &table.indexes {
            let unique = if idx.is_unique { "UNIQUE " } else { "" };
            let cols = idx
                .columns
                .iter()
                .map(|c| quoted_identifier(c))
                .collect::<Vec<_>>()
                .join(", ");
            ddl.push_str(&format!(
                "\nCREATE {}INDEX {} ON {} USING {} ({});",
                unique,
                quoted_identifier(&idx.name),
                qualified_table_name(&table.info.schema, &table.info.name),
                index_method_sql(&idx.index_type),
                cols
            ));
        }

        if !table.indexes.is_empty() {
            ddl.push('\n');
        }

        ddl
    }

    fn render_tree_row(
        &self,
        key: &NodeKey,
        label: &str,
        depth: usize,
        has_children: bool,
        icon: Option<IconName>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let node_id = key.element_id();
        let is_expanded = self.expanded_nodes.contains(key);
        let id = SharedString::from(format!("tree-{node_id}"));
        let key_owned = key.clone();

        ListItem::new(id)
            .indent_level(depth)
            .indent_step_size(px(12.))
            .spacing(ListItemSpacing::ExtraDense)
            .toggle(has_children.then_some(is_expanded))
            .on_toggle(cx.listener({
                let node_id = key_owned.clone();
                move |this, _, _window, cx| {
                    this.toggle_node(&node_id, cx);
                }
            }))
            .on_click(cx.listener(move |this, _, _window, cx| {
                if has_children {
                    this.toggle_node(&key_owned, cx);
                }
            }))
            .child(
                h_flex()
                    .gap_1()
                    .children(icon.map(|i| Icon::new(i).size(IconSize::XSmall).color(Color::Muted)))
                    .child(Label::new(label.to_string()).size(LabelSize::Small)),
            )
            .into_any_element()
    }

    /// Render a function row with a SRC button that fetches the function source code.
    fn render_function_row(
        &self,
        key: &NodeKey,
        label: &str,
        function: &FunctionInfo,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let actionable = self.is_actionable(key.connection());
        let connection_id = key.connection();
        let node_id = key.element_id();
        let id = SharedString::from(format!("tree-{node_id}"));
        let func_for_src = function.name.clone();
        let schema_for_src = function.schema.clone();
        let arguments_for_src = function.arguments.clone();

        ListItem::new(id)
            .indent_level(depth)
            .indent_step_size(px(12.))
            .spacing(ListItemSpacing::ExtraDense)
            .when(actionable, |item| {
                item.end_slot_on_hover(
                    IconButton::new(SharedString::from(format!("src-{node_id}")), IconName::Code)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .style(ButtonStyle::Subtle)
                        .tooltip(Tooltip::text("View Source"))
                        .on_click(cx.listener(move |this, _, _window, cx| {
                            this.show_function_source(
                                connection_id,
                                &func_for_src,
                                &schema_for_src,
                                &arguments_for_src,
                                cx,
                            );
                        })),
                )
            })
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Icon::new(IconName::Code)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(Label::new(label.to_string()).size(LabelSize::Small)),
            )
            .into_any_element()
    }

    /// Format a number with K/M suffixes for display.
    fn format_number(n: i64) -> String {
        if n >= 1_000_000 {
            format!("{:.1}M", n as f64 / 1_000_000.0)
        } else if n >= 1_000 {
            format!("{:.1}K", n as f64 / 1_000.0)
        } else {
            n.to_string()
        }
    }

    /// Render a table row that expands on click AND triggers data preview.
    /// Also includes action buttons visible on hover.
    /// For views/materialized views, a DEF button is shown to fetch the view definition.
    #[allow(clippy::too_many_arguments)]
    fn render_table_row(
        &self,
        key: &NodeKey,
        label: &str,
        table_name: &str,
        schema_name: &str,
        columns: &[String],
        kind: TableKind,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let connection_id = key.connection();
        let node_id = key.element_id();
        let is_expanded = self.expanded_nodes.contains(key);
        let id = SharedString::from(format!("tree-{node_id}"));
        let actionable = self.is_actionable(key.connection());
        let key_owned = key.clone();
        let schema_owned = schema_name.to_string();
        let table_owned = table_name.to_string();

        // Build hover action buttons
        let schema_for_sql = schema_name.to_string();
        let table_for_sql = table_name.to_string();
        let schema_for_ins = schema_name.to_string();
        let table_for_ins = table_name.to_string();
        let cols_for_ins = columns.to_vec();
        let schema_for_upd = schema_name.to_string();
        let table_for_upd = table_name.to_string();
        let cols_for_upd = columns.to_vec();
        let schema_for_idx = schema_name.to_string();
        let table_for_idx = table_name.to_string();
        let cols_for_idx = columns.to_vec();
        let schema_for_ddl = schema_name.to_string();
        let table_for_ddl = table_name.to_string();
        let schema_for_cnt = schema_name.to_string();
        let table_for_cnt = table_name.to_string();
        let schema_for_trunc = schema_name.to_string();
        let table_for_trunc = table_name.to_string();
        let schema_for_vac = schema_name.to_string();
        let table_for_vac = table_name.to_string();
        let schema_for_def = schema_name.to_string();
        let table_for_def = table_name.to_string();
        let schema_for_ref = schema_name.to_string();
        let table_for_ref = table_name.to_string();
        let show_def_button = matches!(kind, TableKind::View | TableKind::MaterializedView);
        let show_ref_button = matches!(kind, TableKind::MaterializedView);

        let icon = match kind {
            TableKind::View | TableKind::MaterializedView => IconName::Eye,
            TableKind::Table => IconName::ListTree,
        };

        let mut hover_actions = h_flex().gap_0p5();

        hover_actions = hover_actions
            .child(
                Button::new(SharedString::from(format!("sql-{node_id}")), "SEL")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.generate_select(&schema_for_sql, &table_for_sql, window, cx);
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("ins-{node_id}")), "INS")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.generate_insert(
                            &schema_for_ins,
                            &table_for_ins,
                            &cols_for_ins,
                            window,
                            cx,
                        );
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("upd-{node_id}")), "UPD")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.generate_update(
                            &schema_for_upd,
                            &table_for_upd,
                            &cols_for_upd,
                            window,
                            cx,
                        );
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("idx-{node_id}")), "IDX")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.generate_create_index(
                            &schema_for_idx,
                            &table_for_idx,
                            &cols_for_idx,
                            window,
                            cx,
                        );
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("ddl-{node_id}")), "DDL")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_ddl(connection_id, &schema_for_ddl, &table_for_ddl, window, cx);
                    })),
            );

        if show_def_button {
            hover_actions = hover_actions.child(
                Button::new(SharedString::from(format!("def-{node_id}")), "DEF")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_view_definition(
                            connection_id,
                            &schema_for_def,
                            &table_for_def,
                            window,
                            cx,
                        );
                    })),
            );
        }

        if show_ref_button {
            hover_actions = hover_actions.child(
                Button::new(SharedString::from(format!("ref-{node_id}")), "REF")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.refresh_materialized_view(
                            connection_id,
                            &schema_for_ref,
                            &table_for_ref,
                            window,
                            cx,
                        );
                    })),
            );
        }

        hover_actions = hover_actions
            .child(
                Button::new(SharedString::from(format!("cnt-{node_id}")), "CNT")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.count_table(
                            connection_id,
                            &schema_for_cnt,
                            &table_for_cnt,
                            window,
                            cx,
                        );
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("trunc-{node_id}")), "TRC")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.truncate_table(
                            connection_id,
                            &schema_for_trunc,
                            &table_for_trunc,
                            window,
                            cx,
                        );
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("vac-{node_id}")), "VAC")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::XSmall)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.vacuum_table(
                            connection_id,
                            &schema_for_vac,
                            &table_for_vac,
                            window,
                            cx,
                        );
                    })),
            );

        let table_row = ListItem::new(id)
            .indent_level(depth)
            .indent_step_size(px(12.))
            .spacing(ListItemSpacing::ExtraDense)
            .toggle(Some(is_expanded))
            .on_toggle(cx.listener({
                let node_id = key_owned.clone();
                move |this, _, _window, cx| {
                    this.toggle_node(&node_id, cx);
                }
            }))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if event.click_count() >= 2 && actionable {
                    this.open_data_editor(
                        key_owned.connection(),
                        &schema_owned,
                        &table_owned,
                        window,
                        cx,
                    );
                } else {
                    this.toggle_node(&key_owned, cx);
                }
            }))
            .when(actionable, |item| item.end_slot_on_hover(hover_actions))
            .child(
                h_flex()
                    .gap_1()
                    .child(Icon::new(icon).size(IconSize::XSmall).color(Color::Muted))
                    .child(Label::new(label.to_string()).size(LabelSize::Small)),
            );

        if !actionable {
            return table_row.into_any_element();
        }

        let panel_handle = cx.entity().downgrade();
        let menu_schema = schema_name.to_string();
        let menu_table = table_name.to_string();
        right_click_menu(SharedString::from(format!("table-ctx-{node_id}")))
            .trigger(move |_, _, _| table_row)
            .menu(move |window, cx| {
                let open_handle = panel_handle.clone();
                let schema = menu_schema.clone();
                let table = menu_table.clone();
                ContextMenu::build(window, cx, move |menu, _window, _cx| {
                    let export_handle = open_handle.clone();
                    let export_schema = schema.clone();
                    let export_table = table.clone();
                    let structure_handle = open_handle.clone();
                    let structure_schema = schema.clone();
                    let structure_table = table.clone();
                    menu.entry("Structure", None, move |window, cx| {
                        Self::run_on_panel(&structure_handle, window, cx, |panel, window, cx| {
                            panel.open_structure_view(
                                connection_id,
                                &structure_schema,
                                &structure_table,
                                window,
                                cx,
                            );
                        });
                    })
                    .entry("Open data", None, move |window, cx| {
                        Self::run_on_panel(&open_handle, window, cx, |panel, window, cx| {
                            panel.open_data_editor(connection_id, &schema, &table, window, cx);
                        });
                    })
                    .submenu("Export data", move |submenu, _window, _cx| {
                        EXPORT_FORMAT_CHOICES
                            .iter()
                            .fold(submenu, |submenu, &(label, format)| {
                                let handle = export_handle.clone();
                                let schema = export_schema.clone();
                                let table = export_table.clone();
                                submenu.entry(label, None, move |window, cx| {
                                    Self::run_on_panel(&handle, window, cx, |panel, window, cx| {
                                        panel.export_table(
                                            connection_id,
                                            &schema,
                                            &table,
                                            format,
                                            window,
                                            cx,
                                        );
                                    });
                                })
                            })
                    })
                })
            })
            .into_any_element()
    }

    fn category_label(category: Category) -> (&'static str, IconName) {
        match category {
            Category::Tables => ("Tables", IconName::ListTree),
            Category::Views => ("Views", IconName::Eye),
            Category::MaterializedViews => ("Materialized Views", IconName::Eye),
            Category::Functions => ("Functions", IconName::Code),
            Category::Sequences => ("Sequences", IconName::Hash),
        }
    }

    fn render_schema_rows(
        &self,
        connection_id: ConnectionId,
        schema: &pgblade_core::schema::SchemaEntry,
        rows: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let schema_name = schema.info.name.as_str();
        let schema_key = NodeKey::Schema {
            connection: connection_id,
            schema: schema_name.to_string(),
        };
        rows.push(self.render_tree_row(
            &schema_key,
            schema_name,
            2,
            true,
            Some(IconName::Folder),
            cx,
        ));
        if !self.is_expanded(&schema_key) {
            return;
        }
        for (category, tables) in [
            (Category::Tables, &schema.tables),
            (Category::Views, &schema.views),
            (Category::MaterializedViews, &schema.materialized_views),
        ] {
            self.render_table_category(connection_id, schema_name, category, tables, rows, cx);
        }
        self.render_function_category(connection_id, schema_name, &schema.functions, rows, cx);
        self.render_sequence_category(connection_id, schema_name, &schema.sequences, rows, cx);
    }

    fn render_table_category(
        &self,
        connection_id: ConnectionId,
        schema_name: &str,
        category: Category,
        tables: &[TableEntry],
        rows: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let key = NodeKey::Category {
            connection: connection_id,
            schema: schema_name.to_string(),
            category,
        };
        let (label, icon) = Self::category_label(category);
        rows.push(self.render_tree_row(
            &key,
            &format!("{label} ({})", tables.len()),
            3,
            !tables.is_empty(),
            Some(icon),
            cx,
        ));
        if self.is_expanded(&key) {
            for table in tables {
                self.render_table_entry(connection_id, table, schema_name, 4, rows, cx);
            }
        }
    }

    fn render_function_category(
        &self,
        connection_id: ConnectionId,
        schema_name: &str,
        functions: &[pgblade_core::schema::FunctionInfo],
        rows: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let key = NodeKey::Category {
            connection: connection_id,
            schema: schema_name.to_string(),
            category: Category::Functions,
        };
        let (label, icon) = Self::category_label(Category::Functions);
        rows.push(self.render_tree_row(
            &key,
            &format!("{label} ({})", functions.len()),
            3,
            !functions.is_empty(),
            Some(icon),
            cx,
        ));
        if !self.is_expanded(&key) {
            return;
        }
        for func in functions {
            let label = format!("{}({}) -> {}", func.name, func.arguments, func.return_type);
            let func_key = NodeKey::Object {
                connection: connection_id,
                path: vec![
                    "function".to_string(),
                    schema_name.to_string(),
                    func.name.clone(),
                    func.arguments.clone(),
                ],
            };
            rows.push(self.render_function_row(&func_key, &label, func, 4, cx));
        }
    }

    fn render_sequence_category(
        &self,
        connection_id: ConnectionId,
        schema_name: &str,
        sequences: &[pgblade_core::schema::SequenceInfo],
        rows: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let key = NodeKey::Category {
            connection: connection_id,
            schema: schema_name.to_string(),
            category: Category::Sequences,
        };
        let (label, icon) = Self::category_label(Category::Sequences);
        rows.push(self.render_tree_row(
            &key,
            &format!("{label} ({})", sequences.len()),
            3,
            !sequences.is_empty(),
            Some(icon),
            cx,
        ));
        if !self.is_expanded(&key) {
            return;
        }
        for seq in sequences {
            let seq_key = NodeKey::Object {
                connection: connection_id,
                path: vec![
                    "sequence".to_string(),
                    schema_name.to_string(),
                    seq.name.clone(),
                ],
            };
            rows.push(self.render_tree_row(&seq_key, &seq.name, 4, false, Some(icon), cx));
        }
    }

    fn render_table_entry(
        &self,
        connection_id: ConnectionId,
        table: &TableEntry,
        schema_name: &str,
        depth: usize,
        rows: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let relation_key = NodeKey::Relation {
            connection: connection_id,
            schema: schema_name.to_string(),
            name: table.info.name.clone(),
        };
        let col_names: Vec<String> = table.columns.iter().map(|c| c.name.clone()).collect();
        let row_estimate = table
            .info
            .row_estimate
            .map(|r| format!(" (~{})", Self::format_number(r)))
            .unwrap_or_default();
        let label = format!("{}{}", table.info.name, row_estimate);
        rows.push(self.render_table_row(
            &relation_key,
            &label,
            &table.info.name,
            schema_name,
            &col_names,
            table.info.kind,
            depth,
            cx,
        ));
        if self.is_expanded(&relation_key) {
            self.render_table_sections(connection_id, table, schema_name, depth, rows, cx);
        }
    }

    fn render_table_sections(
        &self,
        connection_id: ConnectionId,
        table: &TableEntry,
        schema_name: &str,
        depth: usize,
        rows: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let table_name = table.info.name.as_str();
        let section_key = |section: Section| NodeKey::Section {
            connection: connection_id,
            schema: schema_name.to_string(),
            relation: table_name.to_string(),
            section,
        };
        let object_key = |path: &[&str]| NodeKey::Object {
            connection: connection_id,
            path: path.iter().map(|part| part.to_string()).collect(),
        };

        let columns_key = section_key(Section::Columns);
        rows.push(self.render_tree_row(
            &columns_key,
            &format!("Columns ({})", table.columns.len()),
            depth + 1,
            !table.columns.is_empty(),
            Some(IconName::ListTree),
            cx,
        ));
        if self.is_expanded(&columns_key) {
            for col in &table.columns {
                let col_icon = if col.is_primary_key {
                    IconName::Lock
                } else {
                    IconName::Dash
                };
                let null = if col.nullable { "?" } else { "" };
                rows.push(self.render_tree_row(
                    &object_key(&["column", schema_name, table_name, col.name.as_str()]),
                    &format!("{} ({}){null}", col.name, col.data_type),
                    depth + 2,
                    false,
                    Some(col_icon),
                    cx,
                ));
            }
        }

        let constraints_key = section_key(Section::Constraints);
        rows.push(self.render_tree_row(
            &constraints_key,
            &format!("Constraints ({})", table.constraints.len()),
            depth + 1,
            !table.constraints.is_empty(),
            Some(IconName::Lock),
            cx,
        ));
        if self.is_expanded(&constraints_key) {
            for constraint in &table.constraints {
                rows.push(self.render_tree_row(
                    &object_key(&[
                        "constraint",
                        schema_name,
                        table_name,
                        constraint.name.as_str(),
                    ]),
                    &format!("{} ({})", constraint.name, constraint.kind.label()),
                    depth + 2,
                    false,
                    Some(IconName::Lock),
                    cx,
                ));
            }
        }

        let fk_key = section_key(Section::ForeignKeys);
        rows.push(self.render_tree_row(
            &fk_key,
            &format!("Foreign Keys ({})", table.foreign_keys.len()),
            depth + 1,
            !table.foreign_keys.is_empty(),
            Some(IconName::Link),
            cx,
        ));
        if self.is_expanded(&fk_key) {
            for fk in &table.foreign_keys {
                rows.push(self.render_tree_row(
                    &object_key(&["foreign_key", schema_name, table_name, fk.name.as_str()]),
                    &format!("{} -> {}", fk.name, fk.referenced_table),
                    depth + 2,
                    false,
                    Some(IconName::Link),
                    cx,
                ));
            }
        }

        let index_key = section_key(Section::Indexes);
        rows.push(self.render_tree_row(
            &index_key,
            &format!("Indexes ({})", table.indexes.len()),
            depth + 1,
            !table.indexes.is_empty(),
            Some(IconName::Filter),
            cx,
        ));
        if self.is_expanded(&index_key) {
            for idx in &table.indexes {
                let unique = if idx.is_unique { ", unique" } else { "" };
                rows.push(self.render_tree_row(
                    &object_key(&["index", schema_name, table_name, idx.name.as_str()]),
                    &format!("{} ({}{})", idx.name, idx.index_type, unique),
                    depth + 2,
                    false,
                    Some(IconName::Filter),
                    cx,
                ));
            }
        }

        let trigger_key = section_key(Section::Triggers);
        rows.push(self.render_tree_row(
            &trigger_key,
            &format!("Triggers ({})", table.triggers.len()),
            depth + 1,
            !table.triggers.is_empty(),
            Some(IconName::DatabaseZap),
            cx,
        ));
        if self.is_expanded(&trigger_key) {
            for trigger in &table.triggers {
                rows.push(self.render_trigger_row(
                    &object_key(&["trigger", schema_name, table_name, trigger.name.as_str()]),
                    &format!("{} ({} {})", trigger.name, trigger.timing, trigger.event),
                    &trigger.name,
                    table_name,
                    schema_name,
                    depth + 2,
                    cx,
                ));
            }
        }
    }

    /// The schema tree of one open connection, shown below its navigator row.
    fn render_connection_subtree(
        &self,
        connection_id: ConnectionId,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = Vec::new();
        if !self.is_expanded(&NodeKey::Connection(connection_id)) {
            return rows;
        }
        let databases_key = NodeKey::Databases(connection_id);
        rows.push(self.render_tree_row(
            &databases_key,
            "Databases",
            1,
            true,
            Some(IconName::DatabaseZap),
            cx,
        ));
        if self.is_expanded(&databases_key) {
            rows.extend(self.render_database_rows(connection_id, cx));
        }
        let Some(tree) = self.schema_tree(connection_id) else {
            let status = match self.schema_error(connection_id) {
                Some(message) => div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().status().error)
                    .child(message.to_string()),
                None => div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().colors().text_disabled)
                    .child("Loading schema..."),
            };
            rows.push(status.into_any_element());
            return rows;
        };
        let Some(profile) = self.profile(connection_id) else {
            return rows;
        };

        let database_key = NodeKey::Database(connection_id);
        rows.push(self.render_tree_row(
            &database_key,
            &profile.database,
            1,
            true,
            Some(IconName::Server),
            cx,
        ));
        if self.is_expanded(&database_key) {
            for schema in &tree.schemas {
                self.render_schema_rows(connection_id, schema, &mut rows, cx);
            }
        }

        if self.is_actionable(connection_id) {
            // Server admin section divider and nodes
            rows.push(
                div()
                    .h(px(1.))
                    .w_full()
                    .my_1()
                    .bg(cx.theme().colors().border)
                    .into_any_element(),
            );

            rows.push(
                div()
                    .px_2()
                    .py_1()
                    .child(
                        Label::new("SERVER")
                            .size(LabelSize::XSmall)
                            .weight(FontWeight::SEMIBOLD)
                            .color(Color::Muted),
                    )
                    .into_any_element(),
            );

            let admin_items: Vec<(&str, &str, IconName, &str)> = vec![
                (
                    "admin:roles",
                    "Roles & Users",
                    IconName::Person,
                    "SELECT rolname AS role, rolsuper AS superuser, \
                     rolcreaterole AS can_create_role, rolcreatedb AS can_create_db, \
                     rolcanlogin AS can_login, rolconnlimit AS conn_limit \
                     FROM pg_roles WHERE rolname NOT LIKE 'pg_%' ORDER BY rolname",
                ),
                (
                    "admin:sessions",
                    "Active Sessions",
                    IconName::Clock,
                    "SELECT pid, usename AS user_name, datname AS database, state, \
                     CASE WHEN state = 'active' THEN (now() - query_start)::text \
                     ELSE '' END AS duration, LEFT(query, 200) AS query \
                     FROM pg_stat_activity WHERE datname IS NOT NULL \
                     ORDER BY state DESC, query_start",
                ),
                (
                    "admin:settings",
                    "Server Settings",
                    IconName::Filter,
                    "SELECT name, setting, unit, short_desc \
                     FROM pg_settings WHERE source != 'default' ORDER BY name",
                ),
                (
                    "admin:extensions",
                    "Extensions",
                    IconName::Plus,
                    "SELECT extname AS name, extversion AS version, \
                     n.nspname AS schema \
                     FROM pg_extension e \
                     JOIN pg_namespace n ON n.oid = e.extnamespace \
                     ORDER BY extname",
                ),
                (
                    "admin:tablespaces",
                    "Tablespaces",
                    IconName::Server,
                    "SELECT spcname AS tablespace, \
                     pg_size_pretty(pg_tablespace_size(spcname)) AS size, \
                     spcowner::regrole AS owner \
                     FROM pg_tablespace ORDER BY spcname",
                ),
                (
                    "admin:locks",
                    "Lock Monitor",
                    IconName::Lock,
                    "SELECT blocked_locks.pid AS blocked_pid, \
                     LEFT(blocked_activity.query, 100) AS blocked_query, \
                     blocking_locks.pid AS blocking_pid, \
                     LEFT(blocking_activity.query, 100) AS blocking_query \
                     FROM pg_catalog.pg_locks blocked_locks \
                     JOIN pg_catalog.pg_stat_activity blocked_activity \
                         ON blocked_activity.pid = blocked_locks.pid \
                     JOIN pg_catalog.pg_locks blocking_locks \
                         ON blocking_locks.locktype = blocked_locks.locktype \
                         AND blocking_locks.database IS NOT DISTINCT FROM blocked_locks.database \
                         AND blocking_locks.relation IS NOT DISTINCT FROM blocked_locks.relation \
                         AND blocking_locks.pid != blocked_locks.pid \
                     JOIN pg_catalog.pg_stat_activity blocking_activity \
                         ON blocking_activity.pid = blocking_locks.pid \
                     WHERE NOT blocked_locks.granted",
                ),
                (
                    "admin:activity",
                    "Database Activity",
                    IconName::DatabaseZap,
                    "SELECT datname AS database, numbackends AS connections, \
                     xact_commit AS commits, xact_rollback AS rollbacks, \
                     blks_read AS disk_reads, blks_hit AS cache_hits, \
                     CASE WHEN blks_read + blks_hit > 0 \
                     THEN round(100.0 * blks_hit / (blks_read + blks_hit), 2) \
                     ELSE 0 END AS cache_hit_pct, \
                     tup_inserted + tup_updated + tup_deleted AS dml_ops \
                     FROM pg_stat_database WHERE datname NOT LIKE 'template%' \
                     ORDER BY numbackends DESC",
                ),
                (
                    "admin:health",
                    "Health Check",
                    IconName::Info,
                    "WITH db_size AS (\
                         SELECT pg_size_pretty(pg_database_size(current_database())) AS database_size\
                     ), connections AS (\
                         SELECT count(*) AS total, \
                         count(*) FILTER (WHERE state = 'active') AS active, \
                         count(*) FILTER (WHERE state = 'idle') AS idle \
                         FROM pg_stat_activity WHERE datname = current_database()\
                     ), cache AS (\
                         SELECT CASE WHEN sum(blks_hit) + sum(blks_read) > 0 \
                         THEN round(100.0 * sum(blks_hit) / (sum(blks_hit) + sum(blks_read)), 2) \
                         ELSE 0 END AS hit_pct \
                         FROM pg_stat_database WHERE datname = current_database()\
                     ), tables AS (\
                         SELECT count(*) AS total, sum(n_dead_tup) AS dead_tuples \
                         FROM pg_stat_user_tables\
                     ) \
                     SELECT 'Size' AS metric, database_size AS value FROM db_size \
                     UNION ALL SELECT 'Connections', total::text FROM connections \
                     UNION ALL SELECT 'Active', active::text FROM connections \
                     UNION ALL SELECT 'Cache Hit %', hit_pct::text FROM cache \
                     UNION ALL SELECT 'Tables', total::text FROM tables \
                     UNION ALL SELECT 'Dead Tuples', dead_tuples::text FROM tables",
                ),
            ];

            for (id, label, icon, sql) in &admin_items {
                let sql_owned = sql.to_string();

                rows.push(
                    ListItem::new(SharedString::from(format!("tree-{id}")))
                        .indent_level(1)
                        .indent_step_size(px(12.))
                        .spacing(ListItemSpacing::ExtraDense)
                        .child(
                            h_flex()
                                .gap_1()
                                .child(Icon::new(*icon).size(IconSize::XSmall).color(Color::Muted))
                                .child(Label::new(label.to_string()).size(LabelSize::Small)),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.execute_metadata_in_result_panel(&sql_owned, None, window, cx);
                        }))
                        .into_any_element(),
                );
            }
        }
        rows
    }

    /// The rows of the "Databases" group. The current database and databases the role
    /// cannot connect to are shown without an open action.
    fn render_database_rows(
        &self,
        connection_id: ConnectionId,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(entry) = self.connections.get(connection_id) else {
            return Vec::new();
        };
        if let Some(message) = &entry.database_error {
            return vec![
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().status().error)
                    .child(message.clone())
                    .into_any_element(),
            ];
        }
        let Some(databases) = &entry.databases else {
            return vec![
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().colors().text_disabled)
                    .child("Loading databases...")
                    .into_any_element(),
            ];
        };
        databases
            .iter()
            .map(|database| {
                let name = database.name.clone();
                let label_color = if database.can_connect {
                    Color::Default
                } else {
                    Color::Disabled
                };
                let mut row = ListItem::new(SharedString::from(format!(
                    "db-{}-{}",
                    connection_id.0, database.name
                )))
                .indent_level(2)
                .indent_step_size(px(12.))
                .spacing(ListItemSpacing::ExtraDense)
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            Icon::new(IconName::Server)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .child(
                            Label::new(database.name.clone())
                                .size(LabelSize::Small)
                                .color(label_color),
                        )
                        .when(database.is_current, |this| {
                            this.child(
                                Label::new("current")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                        })
                        .when(!database.can_connect, |this| {
                            this.child(
                                Label::new("no access")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Disabled),
                            )
                        }),
                );
                if database.can_connect && !database.is_current {
                    row = row.on_click(cx.listener(move |this, _, _window, cx| {
                        this.open_database(connection_id, &name, cx);
                    }));
                }
                row.into_any_element()
            })
            .collect()
    }

    /// Render a compact toolbar with quick action icon buttons for common database tasks.
    /// Shown when connected, between the connection info bar and the schema tree.
    /// Row 1: Query/performance tools. Row 2: Server admin tools.
    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            // Row 1: Query tools
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        IconButton::new("tb-sessions", IconName::Person)
                            .icon_size(IconSize::XSmall)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Active Sessions"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.execute_metadata_in_result_panel(
                                    "SELECT pid, usename AS user_name, datname AS database, state, \
                                     CASE WHEN state = 'active' THEN (now() - query_start)::text ELSE '' END AS duration, \
                                     LEFT(query, 200) AS query \
                                     FROM pg_stat_activity WHERE datname IS NOT NULL ORDER BY state DESC, query_start",
                                    this.admin_result_label("Active Sessions"),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        IconButton::new("tb-locks", IconName::Lock)
                            .icon_size(IconSize::XSmall)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("View Locks"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.execute_metadata_in_result_panel(
                                    "SELECT blocked_locks.pid AS blocked_pid, \
                                     LEFT(blocked_activity.query, 100) AS blocked_query, \
                                     blocking_locks.pid AS blocking_pid, \
                                     LEFT(blocking_activity.query, 100) AS blocking_query \
                                     FROM pg_catalog.pg_locks blocked_locks \
                                     JOIN pg_catalog.pg_stat_activity blocked_activity ON blocked_activity.pid = blocked_locks.pid \
                                     JOIN pg_catalog.pg_locks blocking_locks ON blocking_locks.locktype = blocked_locks.locktype \
                                         AND blocking_locks.database IS NOT DISTINCT FROM blocked_locks.database \
                                         AND blocking_locks.relation IS NOT DISTINCT FROM blocked_locks.relation \
                                         AND blocking_locks.pid != blocked_locks.pid \
                                     JOIN pg_catalog.pg_stat_activity blocking_activity ON blocking_activity.pid = blocking_locks.pid \
                                     WHERE NOT blocked_locks.granted",
                                    this.admin_result_label("View Locks"),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        IconButton::new("tb-sizes", IconName::DatabaseZap)
                            .icon_size(IconSize::XSmall)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Table Sizes"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.execute_metadata_in_result_panel(
                                    "SELECT schemaname || '.' || tablename AS table_name, \
                                     pg_size_pretty(pg_total_relation_size(schemaname || '.' || tablename)) AS total_size, \
                                     (SELECT c.reltuples::bigint FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = pg_tables.schemaname AND c.relname = pg_tables.tablename) AS est_rows \
                                     FROM pg_tables WHERE schemaname NOT IN ('pg_catalog', 'information_schema') \
                                     ORDER BY pg_total_relation_size(schemaname || '.' || tablename) DESC LIMIT 20",
                                    this.admin_result_label("Table Sizes"),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        IconButton::new("tb-slow", IconName::Clock)
                            .icon_size(IconSize::XSmall)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Slow Queries"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.execute_metadata_in_result_panel(
                                    "SELECT pid, now() - query_start AS duration, usename, LEFT(query, 200) AS query \
                                     FROM pg_stat_activity WHERE state != 'idle' AND query NOT ILIKE '%pg_stat_activity%' \
                                     ORDER BY duration DESC LIMIT 10",
                                    this.admin_result_label("Slow Queries"),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        IconButton::new("tb-bloat", IconName::Flame)
                            .icon_size(IconSize::XSmall)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Table Bloat"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.execute_metadata_in_result_panel(
                                    "SELECT schemaname || '.' || tablename AS table_name, \
                                     n_dead_tup AS dead_rows, n_live_tup AS live_rows, \
                                     CASE WHEN n_live_tup > 0 THEN round(100.0 * n_dead_tup / n_live_tup, 1) ELSE 0 END AS bloat_pct \
                                     FROM pg_stat_user_tables WHERE n_dead_tup > 100 ORDER BY n_dead_tup DESC LIMIT 10",
                                    this.admin_result_label("Table Bloat"),
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
            // Row 2: Admin tools
            .child(
                h_flex()
                    .px_2()
                    .pb_1()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        IconButton::new("tb-health", IconName::Info)
                            .icon_size(IconSize::XSmall)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Health Check"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.execute_metadata_in_result_panel(
                                    "WITH db_size AS (\
                                         SELECT pg_size_pretty(pg_database_size(current_database())) AS database_size\
                                     ), connections AS (\
                                         SELECT count(*) AS total, \
                                         count(*) FILTER (WHERE state = 'active') AS active, \
                                         count(*) FILTER (WHERE state = 'idle') AS idle \
                                         FROM pg_stat_activity WHERE datname = current_database()\
                                     ), cache AS (\
                                         SELECT CASE WHEN sum(blks_hit) + sum(blks_read) > 0 \
                                         THEN round(100.0 * sum(blks_hit) / (sum(blks_hit) + sum(blks_read)), 2) \
                                         ELSE 0 END AS hit_pct \
                                         FROM pg_stat_database WHERE datname = current_database()\
                                     ), tables AS (\
                                         SELECT count(*) AS total, sum(n_dead_tup) AS dead_tuples \
                                         FROM pg_stat_user_tables\
                                     ) \
                                     SELECT 'Size' AS metric, database_size AS value FROM db_size \
                                     UNION ALL SELECT 'Connections', total::text FROM connections \
                                     UNION ALL SELECT 'Active', active::text FROM connections \
                                     UNION ALL SELECT 'Cache Hit %', hit_pct::text FROM cache \
                                     UNION ALL SELECT 'Tables', total::text FROM tables \
                                     UNION ALL SELECT 'Dead Tuples', dead_tuples::text FROM tables",
                                    this.admin_result_label("Health Check"),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        IconButton::new("tb-roles", IconName::Person)
                            .icon_size(IconSize::XSmall)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Roles & Users"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.execute_metadata_in_result_panel(
                                    "SELECT rolname AS role, rolsuper AS superuser, \
                                     rolcreaterole AS can_create_role, rolcreatedb AS can_create_db, \
                                     rolcanlogin AS can_login, rolconnlimit AS conn_limit \
                                     FROM pg_roles WHERE rolname NOT LIKE 'pg_%' ORDER BY rolname",
                                    this.admin_result_label("Roles & Users"),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        IconButton::new("tb-settings", IconName::Filter)
                            .icon_size(IconSize::XSmall)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Server Settings"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.execute_metadata_in_result_panel(
                                    "SELECT name, setting, unit, short_desc \
                                     FROM pg_settings WHERE source != 'default' ORDER BY name",
                                    this.admin_result_label("Server Settings"),
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let header = h_flex()
            .items_center()
            .justify_between()
            .px_2()
            .h(px(30.))
            .border_b_1()
            .border_color(cx.theme().colors().border);

        if let Some(profile) = self.active_profile() {
            // Connected: show database name + schema summary + disconnect/refresh buttons
            let profile_name = profile.name.clone();

            // Build schema summary string
            let schema_summary = self.active_schema_tree().map(|tree| {
                let mut table_count = 0;
                let mut view_count = 0;
                let mut func_count = 0;
                for schema in &tree.schemas {
                    table_count += schema.tables.len();
                    view_count += schema.views.len();
                    func_count += schema.functions.len();
                }
                format!(
                    "{} tables, {} views, {} functions",
                    table_count, view_count, func_count
                )
            });

            header
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .w(px(6.))
                                .h(px(6.))
                                .rounded_full()
                                .bg(cx.theme().status().success),
                        )
                        .child(
                            Label::new(profile_name)
                                .size(LabelSize::Small)
                                .weight(FontWeight::SEMIBOLD),
                        )
                        .children(schema_summary.map(|summary| {
                            Label::new(summary)
                                .size(LabelSize::XSmall)
                                .color(Color::Muted)
                        })),
                )
                .child(
                    h_flex()
                        .gap_0p5()
                        .child(
                            IconButton::new("refresh-btn", IconName::RefreshTitle)
                                .icon_size(IconSize::XSmall)
                                .icon_color(Color::Muted)
                                .style(ButtonStyle::Subtle)
                                .tooltip(Tooltip::text("Refresh Schema"))
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    if let Some(connection_id) = this.active_connection_id() {
                                        this.fetch_schema(connection_id, cx);
                                    }
                                })),
                        )
                        .child(
                            IconButton::new("disconnect-btn", IconName::XCircle)
                                .icon_size(IconSize::XSmall)
                                .icon_color(Color::Muted)
                                .style(ButtonStyle::Subtle)
                                .tooltip(Tooltip::text("Disconnect"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(connection_id) = this.active_connection_id() {
                                        this.request_disconnect(connection_id, window, cx);
                                    }
                                })),
                        )
                        .child(
                            IconButton::new("add-connection-btn", IconName::Plus)
                                .icon_size(IconSize::XSmall)
                                .icon_color(Color::Muted)
                                .style(ButtonStyle::Subtle)
                                .tooltip(Tooltip::text("New Connection"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_form(window, cx);
                                })),
                        ),
                )
        } else {
            // Not connected: show title + add button
            header
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            Icon::new(IconName::DatabaseZap)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .child(
                            Label::new("DATABASE")
                                .size(LabelSize::XSmall)
                                .weight(FontWeight::SEMIBOLD)
                                .color(Color::Muted),
                        ),
                )
                .child(
                    IconButton::new("add-connection-btn", IconName::Plus)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .style(ButtonStyle::Subtle)
                        .tooltip(Tooltip::text("New Connection"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_form(window, cx);
                        })),
                )
        }
    }

    /// Every saved connection as a top-level row. Connected ones expand into
    /// their schema tree. Saved rows that could not be read come last.
    fn render_navigator(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = v_flex();
        if self.saved_connections.is_empty() && self.unreadable_connections.is_empty() {
            list = list.child(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .py_4()
                    .gap_2()
                    .child(
                        Icon::new(IconName::DatabaseZap)
                            .size(IconSize::Medium)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new("No connections")
                            .size(LabelSize::Default)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new("Click + to add a PostgreSQL connection")
                            .size(LabelSize::XSmall)
                            .color(Color::Disabled),
                    ),
            );
        }
        for (index, profile) in self.saved_connections.iter().enumerate() {
            list = list.child(self.render_connection_node(Some(index), profile, cx));
            for derived in self.derived_profiles_of(profile.id) {
                list = list.child(self.render_connection_node(None, &derived, cx));
            }
        }
        for (index, row) in self.unreadable_connections.iter().enumerate() {
            list = list.child(self.render_unreadable_node(index, row, cx));
        }
        list
    }

    fn environment_label(environment: Environment) -> &'static str {
        match environment {
            Environment::Production => "PROD",
            Environment::Staging => "STG",
            Environment::Development => "DEV",
            Environment::Local => "LOCAL",
        }
    }

    /// One connection row. `index` is the saved row; `None` marks a derived connection,
    /// which is never saved, so its row only disconnects instead of editing or deleting.
    fn render_connection_node(
        &self,
        index: Option<usize>,
        profile: &ConnectionProfile,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let connection_id = profile.id;
        let row_id = match index {
            Some(index) => format!("conn-{index}"),
            None => format!("derived-conn-{}", connection_id.0),
        };
        let connected = self.connections.get(connection_id).is_some();
        let expanded = self.is_expanded(&NodeKey::Connection(connection_id));
        let env_color = environment_color(profile.environment).color(cx);
        let host_info = format!("{}:{} / {}", profile.host, profile.port, profile.database);
        let badge_bg = env_color;
        let faded_bg = Hsla {
            a: 0.15,
            ..badge_bg
        };
        let end_button = match index {
            Some(index) => {
                IconButton::new(SharedString::from(format!("del-{row_id}")), IconName::Trash)
                    .icon_size(IconSize::XSmall)
                    .icon_color(Color::Error)
                    .style(ButtonStyle::Subtle)
                    .tooltip(Tooltip::text("Delete Connection"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.delete_connection(index, window, cx);
                    }))
            }
            None => IconButton::new(
                SharedString::from(format!("disconnect-{row_id}")),
                IconName::XCircle,
            )
            .icon_size(IconSize::XSmall)
            .icon_color(Color::Muted)
            .style(ButtonStyle::Subtle)
            .tooltip(Tooltip::text("Disconnect"))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.request_disconnect(connection_id, window, cx);
            })),
        };
        let connection_row = ListItem::new(SharedString::from(row_id.clone()))
            .spacing(ListItemSpacing::Dense)
            .inset(true)
            .toggle(connected.then_some(expanded))
            .on_toggle(cx.listener(move |this, _, _window, cx| {
                this.toggle_node(&NodeKey::Connection(connection_id), cx);
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                if connected {
                    this.toggle_node(&NodeKey::Connection(connection_id), cx);
                } else if let Some(index) = index {
                    this.connect_saved(index, window, cx);
                }
            }))
            .start_slot(
                div()
                    .w(px(8.))
                    .h(px(8.))
                    .rounded_full()
                    .bg(env_color)
                    .flex_shrink_0(),
            )
            .end_slot_on_hover(end_button)
            .child(
                v_flex()
                    .child(
                        h_flex()
                            .gap_1()
                            .child(Label::new(profile.name.clone()).size(LabelSize::Small))
                            .child(
                                div()
                                    .px(px(4.))
                                    .py(px(1.))
                                    .rounded(px(3.))
                                    .bg(faded_bg)
                                    .child(
                                        Label::new(Self::environment_label(profile.environment))
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted),
                                    ),
                            ),
                    )
                    .child(
                        Label::new(host_info)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .when(connected, |this| {
                        this.child(
                            Label::new("Connected")
                                .size(LabelSize::XSmall)
                                .color(Color::Success),
                        )
                    }),
            );

        let panel_handle = cx.entity().downgrade();
        let menu_row = right_click_menu(SharedString::from(format!("ctx-{row_id}")))
            .trigger(move |_, _, _| connection_row)
            .menu(move |window, cx| {
                let connect_handle = panel_handle.clone();
                let disconnect_handle = panel_handle.clone();
                let refresh_handle = panel_handle.clone();
                let menu_panel_handle = panel_handle.clone();
                ContextMenu::build(window, cx, move |menu, _window, _cx| {
                    let menu = if connected {
                        menu.entry("Disconnect", None, move |window, cx| {
                            Self::run_on_panel(
                                &disconnect_handle,
                                window,
                                cx,
                                |panel, window, cx| {
                                    panel.request_disconnect(connection_id, window, cx);
                                },
                            );
                        })
                        .entry(
                            "Refresh Schema",
                            None,
                            move |window, cx| {
                                Self::run_on_panel(
                                    &refresh_handle,
                                    window,
                                    cx,
                                    |panel, _window, cx| {
                                        panel.fetch_schema(connection_id, cx);
                                    },
                                );
                            },
                        )
                    } else if let Some(index) = index {
                        menu.entry("Connect", None, move |window, cx| {
                            Self::run_on_panel(&connect_handle, window, cx, |panel, window, cx| {
                                panel.connect_saved(index, window, cx);
                            });
                        })
                    } else {
                        menu
                    };
                    match index {
                        Some(index) => {
                            let edit_handle = menu_panel_handle.clone();
                            let duplicate_handle = menu_panel_handle.clone();
                            let delete_handle = menu_panel_handle.clone();
                            menu.entry("Edit Connection", None, move |window, cx| {
                                Self::run_on_panel(
                                    &edit_handle,
                                    window,
                                    cx,
                                    |panel, window, cx| {
                                        panel.edit_connection(index, window, cx);
                                    },
                                );
                            })
                            .entry("Duplicate Connection", None, move |window, cx| {
                                Self::run_on_panel(
                                    &duplicate_handle,
                                    window,
                                    cx,
                                    |panel, window, cx| {
                                        panel.duplicate_connection(index, window, cx);
                                    },
                                );
                            })
                            .separator()
                            .entry(
                                "Delete Connection",
                                None,
                                move |window, cx| {
                                    Self::run_on_panel(
                                        &delete_handle,
                                        window,
                                        cx,
                                        |panel, window, cx| {
                                            panel.delete_connection(index, window, cx);
                                        },
                                    );
                                },
                            )
                        }
                        None => menu,
                    }
                })
            });

        // Only the header row selects: rows of the schema tree below never
        // change the selection, so a query cannot silently run on another connection.
        let header = if connected {
            div().child(menu_row).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _window, cx| {
                    this.select_connection(connection_id, cx);
                }),
            )
        } else {
            div().child(menu_row)
        };
        let mut node = v_flex().child(header);
        if connected {
            node = node.children(self.render_connection_subtree(connection_id, cx));
        }
        node.into_any_element()
    }

    fn render_unreadable_node(
        &self,
        index: usize,
        row: &UnreadableConnection,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let message = format!(
            "Cannot be loaded. Delete it and add it again. ({})",
            row.name
        );
        let unreadable_row = ListItem::new(SharedString::from(format!("unreadable-conn-{index}")))
            .spacing(ListItemSpacing::Dense)
            .inset(true)
            .start_slot(
                div()
                    .w(px(8.))
                    .h(px(8.))
                    .rounded_full()
                    .bg(cx.theme().status().error)
                    .flex_shrink_0(),
            )
            .end_slot_on_hover(
                IconButton::new(
                    SharedString::from(format!("del-unreadable-conn-{index}")),
                    IconName::Trash,
                )
                .icon_size(IconSize::XSmall)
                .icon_color(Color::Error)
                .style(ButtonStyle::Subtle)
                .tooltip(Tooltip::text("Delete Connection"))
                .on_click(cx.listener(move |this, _, _window, cx| {
                    this.delete_unreadable_connection(index, cx);
                })),
            )
            .child(
                v_flex()
                    .child(Label::new(row.name.clone()).size(LabelSize::Small))
                    .child(
                        Label::new(message)
                            .size(LabelSize::XSmall)
                            .color(Color::Error),
                    ),
            );

        let panel_handle = cx.entity().downgrade();
        right_click_menu(SharedString::from(format!("unreadable-ctx-{index}")))
            .trigger(move |_, _, _| unreadable_row)
            .menu(move |window, cx| {
                let delete_handle = panel_handle.clone();
                ContextMenu::build(window, cx, move |menu, _window, _cx| {
                    menu.entry("Delete Connection", None, move |window, cx| {
                        Self::run_on_panel(&delete_handle, window, cx, |panel, _window, cx| {
                            panel.delete_unreadable_connection(index, cx);
                        });
                    })
                })
            })
            .into_any_element()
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

    fn render_editor_field(
        &self,
        label: &str,
        editor: &Entity<Editor>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .gap(px(4.))
            .child(
                Label::new(label.to_string())
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                div()
                    .h(px(28.))
                    .px_1()
                    .bg(cx.theme().colors().editor_background)
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .rounded_sm()
                    .child(editor.clone()),
            )
    }

    fn render_environment_selector(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let environments = [
            (Environment::Local, "Local"),
            (Environment::Development, "Dev"),
            (Environment::Staging, "Staging"),
            (Environment::Production, "Prod"),
        ];

        let mut row = h_flex().gap_1();

        for (env, label) in environments {
            let is_selected = self.form_environment == env;
            row = row.child(
                Button::new(SharedString::from(format!("env-{label}")), label)
                    .label_size(LabelSize::XSmall)
                    .style(if is_selected {
                        ButtonStyle::Filled
                    } else {
                        ButtonStyle::Subtle
                    })
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.form_environment = env;
                        if env.is_production() {
                            this.form_read_only = true;
                        }
                        cx.notify();
                    })),
            );
        }

        v_flex()
            .gap(px(4.))
            .child(
                Label::new("Environment")
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(row)
    }

    fn render_url_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap(px(4.))
            .child(
                Label::new("Paste URL")
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .h(px(28.))
                            .px_1()
                            .bg(cx.theme().colors().editor_background)
                            .border_1()
                            .border_color(cx.theme().colors().border)
                            .rounded_sm()
                            .child(self.url_editor.clone()),
                    )
                    .child(
                        Button::new("fill-from-url", "Fill")
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::XSmall)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.apply_url_to_form(window, cx);
                            })),
                    ),
            )
    }

    fn render_read_only_toggle(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_read_only = self.form_read_only;
        v_flex()
            .gap(px(4.))
            .child(
                Label::new("Access")
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                Button::new(
                    "read-only-toggle",
                    if is_read_only {
                        "Read-only"
                    } else {
                        "Read-write"
                    },
                )
                .label_size(LabelSize::XSmall)
                .style(if is_read_only {
                    ButtonStyle::Filled
                } else {
                    ButtonStyle::Subtle
                })
                .on_click(cx.listener(|this, _, _window, cx| {
                    this.form_read_only = !this.form_read_only;
                    cx.notify();
                })),
            )
    }

    fn render_ssl_mode_selector(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let modes = [
            (SslMode::Disable, "Disable"),
            (SslMode::Prefer, "Prefer"),
            (SslMode::Require, "Require"),
            (SslMode::VerifyCa, "Verify CA"),
            (SslMode::VerifyFull, "Verify Full"),
        ];

        let mut row = h_flex().gap_1();

        for (mode, label) in modes {
            let is_selected = self.form_ssl_mode == mode;
            row = row.child(
                Button::new(SharedString::from(format!("ssl-{label}")), label)
                    .label_size(LabelSize::XSmall)
                    .style(if is_selected {
                        ButtonStyle::Filled
                    } else {
                        ButtonStyle::Subtle
                    })
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.form_ssl_mode = mode;
                        cx.notify();
                    })),
            );
        }

        v_flex()
            .gap(px(4.))
            .child(
                Label::new("SSL Mode")
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(row)
    }

    fn render_ssh_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ssh_enabled = self.ssh_enabled;
        let ssh_auth = self.ssh_auth.clone();

        let mut section = v_flex().gap_2().child(
            h_flex()
                .id("ssh-toggle")
                .items_center()
                .gap_2()
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _window, cx| {
                    this.ssh_enabled = !this.ssh_enabled;
                    cx.notify();
                }))
                .child(
                    div()
                        .w(px(14.))
                        .h(px(14.))
                        .rounded_sm()
                        .border_1()
                        .border_color(cx.theme().colors().border)
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(ssh_enabled, |s| {
                            s.bg(cx.theme().colors().element_active).child(
                                Icon::new(IconName::Check)
                                    .size(IconSize::XSmall)
                                    .color(Color::Default),
                            )
                        }),
                )
                .child(Label::new("SSH Tunnel").size(LabelSize::Small)),
        );

        if self.ssh_enabled {
            section = section
                .child(self.render_editor_field("SSH Host", &self.ssh_host_editor, cx))
                .child(self.render_editor_field("SSH Port", &self.ssh_port_editor, cx))
                .child(self.render_editor_field("SSH Username", &self.ssh_username_editor, cx))
                .child(self.render_ssh_auth_selector(cx))
                .when(matches!(ssh_auth, SshAuth::KeyFile { .. }), |s| {
                    s.child(self.render_editor_field("Key File Path", &self.ssh_key_editor, cx))
                });
        }

        section
    }

    fn render_ssh_auth_selector(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_agent = matches!(self.ssh_auth, SshAuth::Agent);
        let is_keyfile = matches!(self.ssh_auth, SshAuth::KeyFile { .. });

        v_flex()
            .gap(px(4.))
            .child(
                Label::new("Auth Method")
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("ssh-auth-agent", "Agent")
                            .label_size(LabelSize::XSmall)
                            .style(if is_agent {
                                ButtonStyle::Filled
                            } else {
                                ButtonStyle::Subtle
                            })
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.ssh_auth = SshAuth::Agent;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ssh-auth-keyfile", "Key File")
                            .label_size(LabelSize::XSmall)
                            .style(if is_keyfile {
                                ButtonStyle::Filled
                            } else {
                                ButtonStyle::Subtle
                            })
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.ssh_auth = SshAuth::KeyFile {
                                    path: String::new(),
                                };
                                cx.notify();
                            })),
                    ),
            )
    }

    fn render_password_field(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let hint = if self.editing_connection_id.is_some() {
            Some("Stored in the keychain. Leave empty to keep it.")
        } else if self.form_is_copy {
            Some("Not copied from the original. Enter the password for this connection.")
        } else {
            None
        };
        v_flex()
            .gap(px(4.))
            .child(self.render_editor_field("Password", &self.password_editor, cx))
            .children(hint.map(|text| Label::new(text).size(LabelSize::XSmall).color(Color::Muted)))
    }

    fn render_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let form_title = if self.editing_connection_id.is_some() {
            "Edit Connection"
        } else {
            "New Connection"
        };
        let save_label = if self.editing_connection_id.is_some() {
            "Update & Connect"
        } else {
            "Save & Connect"
        };

        v_flex()
            .p_2()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().surface_background)
            .child(
                Label::new(form_title)
                    .size(LabelSize::Small)
                    .weight(FontWeight::SEMIBOLD),
            )
            .child(self.render_url_row(cx))
            .child(self.render_editor_field("Name", &self.name_editor, cx))
            .child(self.render_editor_field("Host", &self.host_editor, cx))
            .child(self.render_editor_field("Port", &self.port_editor, cx))
            .child(self.render_editor_field("Database", &self.database_editor, cx))
            .child(self.render_editor_field("Username", &self.username_editor, cx))
            .child(self.render_password_field(cx))
            .child(self.render_environment_selector(cx))
            .child(self.render_read_only_toggle(cx))
            .child(self.render_ssl_mode_selector(cx))
            .when(ssl_mode_uses_root_cert(self.form_ssl_mode), |form| {
                form.child(self.render_editor_field(
                    "Root certificate",
                    &self.ssl_root_cert_editor,
                    cx,
                ))
            })
            .child(self.render_ssh_section(cx))
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("cancel", "Cancel")
                            .style(ButtonStyle::Subtle)
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.show_form = false;
                                this.editing_connection_id = None;
                                this.error_message = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("test-connection", "Test")
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::XSmall)
                            .tooltip(Tooltip::text("Test connection without saving"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.test_connection(window, cx);
                            })),
                    )
                    .child(
                        Button::new("save-connect", save_label)
                            .style(ButtonStyle::Filled)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_connection(window, cx);
                            })),
                    ),
            )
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
    use super::{
        ClosePrompt, LegacyPasswordMigration, connect_in_flight, legacy_password_migrations,
        next_close_prompt, qualified_name_sql, reserve_password_read, schema_and_table_literals,
        sql_string_literal,
    };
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

    use super::{
        ConnectionPanel, HealthOutcome, classify_ping, create_index_template_sql,
        insert_template_sql, parse_port, select_preview_sql, update_template_sql,
    };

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
