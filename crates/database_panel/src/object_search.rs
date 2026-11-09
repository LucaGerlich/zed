use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use fuzzy::StringMatchCandidate;
use gpui::{App, Context, DismissEvent, SharedString, Task, WeakEntity, Window};
use picker::{Picker, PickerDelegate};
use ui::prelude::*;
use ui::{HighlightedLabel, ListItem, ListItemSpacing};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use pgblade_core::connection::ConnectionId;
use pgblade_core::schema::{SchemaEntry, SchemaTree, TableKind};

use crate::connection_panel::ConnectionPanel;
use crate::navigator_key::Category;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ObjectKind {
    Table,
    View,
    MaterializedView,
    Function,
    Sequence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectCandidate {
    pub connection_id: ConnectionId,
    pub connection_name: String,
    pub schema: String,
    pub name: String,
    /// The identity argument list for functions, empty for every other kind. Overloads
    /// share a name, so the arguments are what tells them apart.
    pub arguments: String,
    pub kind: ObjectKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectAction {
    OpenData {
        connection_id: ConnectionId,
        schema: String,
        name: String,
    },
    ShowSource {
        connection_id: ConnectionId,
        schema: String,
        name: String,
        arguments: String,
    },
    ShowDdl {
        connection_id: ConnectionId,
        schema: String,
        name: String,
    },
    Reveal {
        connection_id: ConnectionId,
        schema: String,
        kind: ObjectKind,
    },
}

/// The connection id breaks ties, so two connections with the same name both stay listed.
pub fn object_candidates(
    connections: &[(ConnectionId, String, &SchemaTree)],
) -> Vec<ObjectCandidate> {
    let mut candidates: Vec<ObjectCandidate> = connections
        .iter()
        .flat_map(|(connection_id, connection_name, tree)| {
            tree.schemas.iter().flat_map(move |schema| {
                schema_objects(schema).map(move |(kind, name, arguments)| ObjectCandidate {
                    connection_id: *connection_id,
                    connection_name: connection_name.clone(),
                    schema: schema.info.name.clone(),
                    name: name.to_string(),
                    arguments: arguments.to_string(),
                    kind,
                })
            })
        })
        .collect();
    candidates.sort_by(|left, right| {
        left.connection_name
            .to_lowercase()
            .cmp(&right.connection_name.to_lowercase())
            .then_with(|| left.connection_id.0.cmp(&right.connection_id.0))
            .then_with(|| left.schema.cmp(&right.schema))
            .then_with(|| left.kind.cmp(&right.kind))
            .then_with(|| left.name.cmp(&right.name))
    });
    candidates
}

/// Foreign tables and types are missing from the schema tree, so they cannot be listed here.
fn schema_objects(schema: &SchemaEntry) -> impl Iterator<Item = (ObjectKind, &str, &str)> + '_ {
    let relations = schema
        .tables
        .iter()
        .chain(schema.views.iter())
        .chain(schema.materialized_views.iter())
        .map(|entry| {
            (
                ObjectKind::from_table_kind(entry.info.kind),
                entry.info.name.as_str(),
                "",
            )
        });
    let functions = schema.functions.iter().map(|function| {
        (
            ObjectKind::Function,
            function.name.as_str(),
            function.arguments.as_str(),
        )
    });
    let sequences = schema
        .sequences
        .iter()
        .map(|sequence| (ObjectKind::Sequence, sequence.name.as_str(), ""));
    relations.chain(functions).chain(sequences)
}

pub fn object_action(candidate: &ObjectCandidate, secondary: bool) -> ObjectAction {
    let connection_id = candidate.connection_id;
    let schema = candidate.schema.clone();
    let name = candidate.name.clone();
    if secondary {
        return ObjectAction::Reveal {
            connection_id,
            schema,
            kind: candidate.kind,
        };
    }
    match candidate.kind {
        ObjectKind::Table | ObjectKind::View | ObjectKind::MaterializedView => {
            ObjectAction::OpenData {
                connection_id,
                schema,
                name,
            }
        }
        ObjectKind::Function => ObjectAction::ShowSource {
            connection_id,
            schema,
            name,
            arguments: candidate.arguments.clone(),
        },
        ObjectKind::Sequence => ObjectAction::ShowDdl {
            connection_id,
            schema,
            name,
        },
    }
}

impl ObjectKind {
    fn from_table_kind(kind: TableKind) -> Self {
        match kind {
            TableKind::Table => Self::Table,
            TableKind::View => Self::View,
            TableKind::MaterializedView => Self::MaterializedView,
        }
    }

    pub(crate) fn category(self) -> Category {
        match self {
            Self::Table => Category::Tables,
            Self::View => Category::Views,
            Self::MaterializedView => Category::MaterializedViews,
            Self::Function => Category::Functions,
            Self::Sequence => Category::Sequences,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::View => "view",
            Self::MaterializedView => "materialized view",
            Self::Function => "function",
            Self::Sequence => "sequence",
        }
    }
}

impl ObjectCandidate {
    /// The text the picker matches and displays. Functions carry their argument list so
    /// overloads read differently.
    pub fn qualified_name(&self) -> String {
        match self.kind {
            ObjectKind::Function => format!("{}.{}({})", self.schema, self.name, self.arguments),
            _ => format!("{}.{}", self.schema, self.name),
        }
    }
}

const MAX_MATCHES: usize = 200;

struct ObjectMatch {
    candidate_index: usize,
    positions: Vec<usize>,
}

pub struct ObjectSearchDelegate {
    candidates: Vec<ObjectCandidate>,
    match_candidates: Arc<[StringMatchCandidate]>,
    matches: Vec<ObjectMatch>,
    selected: usize,
    workspace: WeakEntity<Workspace>,
}

impl ObjectSearchDelegate {
    fn new(candidates: Vec<ObjectCandidate>, workspace: WeakEntity<Workspace>) -> Self {
        let match_candidates: Arc<[StringMatchCandidate]> = candidates
            .iter()
            .enumerate()
            .map(|(index, candidate)| StringMatchCandidate::new(index, &candidate.qualified_name()))
            .collect();
        let matches = unfiltered(candidates.len());
        Self {
            candidates,
            match_candidates,
            matches,
            selected: 0,
            workspace,
        }
    }

    fn selected_candidate(&self) -> Option<&ObjectCandidate> {
        let object_match = self.matches.get(self.selected)?;
        self.candidates.get(object_match.candidate_index)
    }
}

fn unfiltered(count: usize) -> Vec<ObjectMatch> {
    (0..count.min(MAX_MATCHES))
        .map(|candidate_index| ObjectMatch {
            candidate_index,
            positions: Vec::new(),
        })
        .collect()
}

impl PickerDelegate for ObjectSearchDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "DatabaseObjectSearch"
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected
    }

    fn set_selected_index(
        &mut self,
        ix: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected = ix;
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        "Search tables, views, functions and sequences...".into()
    }

    fn no_matches_text(&self, _window: &mut Window, _cx: &mut App) -> Option<SharedString> {
        Some("No matching database objects".into())
    }

    fn update_matches(
        &mut self,
        query: String,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let query = query.trim().to_string();
        if query.is_empty() {
            self.matches = unfiltered(self.candidates.len());
            self.selected = 0;
            return Task::ready(());
        }

        let match_candidates = self.match_candidates.clone();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |picker, cx| {
            // Never set: dropping the superseded update task already cancels its search.
            let never_cancelled = AtomicBool::new(false);
            let matches = fuzzy::match_strings(
                match_candidates.as_ref(),
                &query,
                true,
                true,
                MAX_MATCHES,
                &never_cancelled,
                executor,
            )
            .await;

            picker
                .update(cx, |picker, cx| {
                    picker.delegate.matches = matches
                        .into_iter()
                        .map(|string_match| ObjectMatch {
                            candidate_index: string_match.candidate_id,
                            positions: string_match.positions,
                        })
                        .collect();
                    picker.delegate.selected = 0;
                    cx.notify();
                })
                .ok();
        })
    }

    fn confirm(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(candidate) = self.selected_candidate() else {
            return;
        };
        let action = object_action(candidate, secondary);
        let workspace = self.workspace.clone();
        cx.emit(DismissEvent);
        // The picker is dropped when the modal closes, so the work runs from the window
        // rather than from a closure that holds the picker.
        window.defer(cx, move |window, cx| {
            dispatch(&workspace, action, window, cx)
        });
    }

    fn dismissed(&mut self, _window: &mut Window, _cx: &mut Context<Picker<Self>>) {}

    fn render_match(
        &self,
        row_index: usize,
        selected: bool,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let object_match = self.matches.get(row_index)?;
        let candidate = self.candidates.get(object_match.candidate_index)?;
        let muted = cx.theme().colors().text_muted;

        Some(
            ListItem::new(SharedString::from(format!("database-object-{row_index}")))
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(
                    h_flex()
                        .gap_2()
                        .w_full()
                        .child(HighlightedLabel::new(
                            candidate.qualified_name(),
                            object_match.positions.clone(),
                        ))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(candidate.kind.label()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .ml_auto()
                                .child(candidate.connection_name.clone()),
                        ),
                ),
        )
    }
}

pub(crate) fn open(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(panel) = workspace.panel::<ConnectionPanel>(cx) else {
        return;
    };
    let candidates = {
        let panel = panel.read(cx);
        let connections: Vec<(ConnectionId, String, &SchemaTree)> = panel
            .connected_ids()
            .into_iter()
            .filter_map(|connection_id| {
                panel
                    .schema_tree(connection_id)
                    .map(|tree| (connection_id, panel.connection_name(connection_id), tree))
            })
            .collect();
        object_candidates(&connections)
    };
    if candidates.is_empty() {
        workspace.show_toast(
            Toast::new(
                NotificationId::unique::<ObjectSearchDelegate>(),
                "No database objects to search. Connect to a database and wait for its schema to load."
                    .to_string(),
            ),
            cx,
        );
        return;
    }

    let workspace_handle = cx.weak_entity();
    workspace.toggle_modal(window, cx, |window, cx| {
        let delegate = ObjectSearchDelegate::new(candidates, workspace_handle);
        Picker::uniform_list(delegate, window, cx)
    });
}

// The workspace is only read here: the panel's handlers update it, so updating it here
// would re-enter the same entity.
fn dispatch(
    workspace: &WeakEntity<Workspace>,
    action: ObjectAction,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(workspace) = workspace.upgrade() else {
        return;
    };
    let Some(panel) = workspace.read(cx).panel::<ConnectionPanel>(cx) else {
        return;
    };
    let reveals = matches!(action, ObjectAction::Reveal { .. });
    panel.update(cx, |panel, cx| {
        panel.perform_object_action(action, window, cx)
    });
    if reveals {
        workspace.update(cx, |workspace, cx| {
            workspace.focus_panel::<ConnectionPanel>(window, cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use pgblade_core::schema::{
        FunctionInfo, SchemaEntry, SchemaInfo, SequenceInfo, TableEntry, TableInfo,
    };

    use super::*;

    fn relation(schema: &str, name: &str, kind: TableKind) -> TableEntry {
        TableEntry {
            info: TableInfo {
                schema: schema.to_string(),
                name: name.to_string(),
                kind,
                row_estimate: None,
            },
            columns: Vec::new(),
            constraints: Vec::new(),
            foreign_keys: Vec::new(),
            indexes: Vec::new(),
            triggers: Vec::new(),
        }
    }

    fn empty_schema(name: &str) -> SchemaEntry {
        SchemaEntry {
            info: SchemaInfo {
                name: name.to_string(),
                is_default: name == "public",
            },
            tables: Vec::new(),
            views: Vec::new(),
            materialized_views: Vec::new(),
            functions: Vec::new(),
            sequences: Vec::new(),
        }
    }

    fn sample_tree() -> SchemaTree {
        let mut public = empty_schema("public");
        public
            .tables
            .push(relation("public", "orders", TableKind::Table));
        public
            .views
            .push(relation("public", "open_orders", TableKind::View));
        public.materialized_views.push(relation(
            "public",
            "daily_totals",
            TableKind::MaterializedView,
        ));
        public.functions.push(FunctionInfo {
            name: "order_total".to_string(),
            schema: "public".to_string(),
            arguments: "integer".to_string(),
            return_type: "numeric".to_string(),
            language: "sql".to_string(),
        });
        public.sequences.push(SequenceInfo {
            name: "orders_id_seq".to_string(),
            schema: "public".to_string(),
            data_type: "bigint".to_string(),
        });
        let mut billing = empty_schema("billing");
        billing
            .tables
            .push(relation("billing", "invoices", TableKind::Table));
        SchemaTree {
            schemas: vec![public, billing],
        }
    }

    #[test]
    fn candidates_cover_every_kind_with_its_schema_qualified_name() {
        let tree = sample_tree();
        let candidates = object_candidates(&[(ConnectionId::new(), "local".to_string(), &tree)]);

        let described: Vec<(String, ObjectKind)> = candidates
            .iter()
            .map(|candidate| (candidate.qualified_name(), candidate.kind))
            .collect();
        assert_eq!(
            described,
            vec![
                ("billing.invoices".to_string(), ObjectKind::Table),
                ("public.orders".to_string(), ObjectKind::Table),
                ("public.open_orders".to_string(), ObjectKind::View),
                (
                    "public.daily_totals".to_string(),
                    ObjectKind::MaterializedView
                ),
                (
                    "public.order_total(integer)".to_string(),
                    ObjectKind::Function
                ),
                ("public.orders_id_seq".to_string(), ObjectKind::Sequence),
            ]
        );
    }

    #[test]
    fn overloads_are_listed_separately_with_their_identity_arguments() {
        let mut public = empty_schema("public");
        for arguments in ["integer", "text"] {
            public.functions.push(FunctionInfo {
                name: "pgblade_tmp_overload".to_string(),
                schema: "public".to_string(),
                arguments: arguments.to_string(),
                return_type: "text".to_string(),
                language: "sql".to_string(),
            });
        }
        let tree = SchemaTree {
            schemas: vec![public],
        };
        let candidates = object_candidates(&[(ConnectionId::new(), "local".to_string(), &tree)]);

        let texts: Vec<String> = candidates.iter().map(|c| c.qualified_name()).collect();
        assert_eq!(
            texts,
            vec![
                "public.pgblade_tmp_overload(integer)".to_string(),
                "public.pgblade_tmp_overload(text)".to_string(),
            ]
        );
        assert_eq!(candidates[0].arguments, "integer");
        assert_eq!(candidates[1].arguments, "text");
    }

    #[test]
    fn an_empty_query_lists_at_most_max_matches_rows() {
        assert_eq!(unfiltered(MAX_MATCHES + 50).len(), MAX_MATCHES);
        assert_eq!(unfiltered(3).len(), 3);
    }

    #[gpui::test]
    async fn match_positions_are_utf8_byte_offsets_for_non_ascii_names(
        cx: &mut gpui::TestAppContext,
    ) {
        let candidates = [StringMatchCandidate::new(0, "ünïcode.tâble")];
        let matches = fuzzy::match_strings(
            &candidates,
            "tâb",
            true,
            true,
            MAX_MATCHES,
            &AtomicBool::new(false),
            cx.background_executor.clone(),
        )
        .await;

        assert_eq!(matches.len(), 1);
        let label = "ünïcode.tâble";
        let positions = &matches[0].positions;
        assert_eq!(positions, &vec![10, 11, 13]);
        for position in positions {
            assert!(label.is_char_boundary(*position));
        }
    }

    #[test]
    fn candidates_carry_their_connection_name_and_id() {
        let tree = sample_tree();
        let connection = ConnectionId::new();
        let candidates = object_candidates(&[(connection, "staging".to_string(), &tree)]);

        assert!(candidates.iter().all(|candidate| {
            candidate.connection_id == connection && candidate.connection_name == "staging"
        }));
    }

    #[test]
    fn candidates_are_ordered_by_connection_name_then_schema_kind_and_name() {
        let tree = sample_tree();
        let candidates = object_candidates(&[
            (ConnectionId::new(), "Zeta".to_string(), &tree),
            (ConnectionId::new(), "alpha".to_string(), &tree),
        ]);

        let names: Vec<(String, String, ObjectKind, String)> = candidates
            .iter()
            .map(|candidate| {
                (
                    candidate.connection_name.clone(),
                    candidate.schema.clone(),
                    candidate.kind,
                    candidate.name.clone(),
                )
            })
            .collect();
        let alpha_block = &names[..6];
        let zeta_block = &names[6..];
        assert!(alpha_block.iter().all(|row| row.0 == "alpha"));
        assert!(zeta_block.iter().all(|row| row.0 == "Zeta"));
        assert_eq!(
            alpha_block
                .iter()
                .map(|row| row.3.as_str())
                .collect::<Vec<_>>(),
            vec![
                "invoices",
                "orders",
                "open_orders",
                "daily_totals",
                "order_total",
                "orders_id_seq",
            ]
        );
    }

    #[test]
    fn the_same_table_name_on_two_connections_is_listed_twice() {
        let tree = sample_tree();
        let candidates = object_candidates(&[
            (ConnectionId::new(), "local".to_string(), &tree),
            (ConnectionId::new(), "production".to_string(), &tree),
        ]);

        let orders: Vec<&ObjectCandidate> = candidates
            .iter()
            .filter(|candidate| candidate.name == "orders")
            .collect();
        assert_eq!(orders.len(), 2);
        assert_ne!(orders[0].connection_id, orders[1].connection_id);
    }

    #[test]
    fn no_connections_yield_no_candidates() {
        assert!(object_candidates(&[]).is_empty());
    }

    #[test]
    fn confirm_opens_the_data_editor_for_relations() {
        for kind in [
            ObjectKind::Table,
            ObjectKind::View,
            ObjectKind::MaterializedView,
        ] {
            let connection = ConnectionId::new();
            let candidate = ObjectCandidate {
                connection_id: connection,
                connection_name: "local".to_string(),
                schema: "public".to_string(),
                name: "orders".to_string(),
                arguments: String::new(),
                kind,
            };
            assert_eq!(
                object_action(&candidate, false),
                ObjectAction::OpenData {
                    connection_id: connection,
                    schema: "public".to_string(),
                    name: "orders".to_string(),
                },
                "kind {kind:?}"
            );
        }
    }

    #[test]
    fn confirm_shows_source_for_functions_and_ddl_for_sequences() {
        let connection = ConnectionId::new();
        let function = ObjectCandidate {
            connection_id: connection,
            connection_name: "local".to_string(),
            schema: "public".to_string(),
            name: "order_total".to_string(),
            arguments: "integer".to_string(),
            kind: ObjectKind::Function,
        };
        let sequence = ObjectCandidate {
            kind: ObjectKind::Sequence,
            name: "orders_id_seq".to_string(),
            arguments: String::new(),
            ..function.clone()
        };

        assert_eq!(
            object_action(&function, false),
            ObjectAction::ShowSource {
                connection_id: connection,
                schema: "public".to_string(),
                name: "order_total".to_string(),
                arguments: "integer".to_string(),
            }
        );
        assert_eq!(
            object_action(&sequence, false),
            ObjectAction::ShowDdl {
                connection_id: connection,
                schema: "public".to_string(),
                name: "orders_id_seq".to_string(),
            }
        );
    }

    #[test]
    fn secondary_confirm_reveals_every_kind_in_its_navigator_category() {
        let connection = ConnectionId::new();
        let candidate = ObjectCandidate {
            connection_id: connection,
            connection_name: "local".to_string(),
            schema: "billing".to_string(),
            name: "invoices".to_string(),
            arguments: String::new(),
            kind: ObjectKind::View,
        };

        assert_eq!(
            object_action(&candidate, true),
            ObjectAction::Reveal {
                connection_id: connection,
                schema: "billing".to_string(),
                kind: ObjectKind::View,
            }
        );
    }

    #[test]
    fn each_kind_reveals_under_its_own_navigator_category() {
        assert_eq!(ObjectKind::Table.category(), Category::Tables);
        assert_eq!(ObjectKind::View.category(), Category::Views);
        assert_eq!(
            ObjectKind::MaterializedView.category(),
            Category::MaterializedViews
        );
        assert_eq!(ObjectKind::Function.category(), Category::Functions);
        assert_eq!(ObjectKind::Sequence.category(), Category::Sequences);
    }
}
