use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use editor::CompletionContext;
use editor::CompletionProvider;
use editor::Editor;
use gpui::{App, Context, Entity, Task, WeakEntity, Window};
use language::{Buffer, CodeLabel};
use pgblade_core::completion::{CompletionCandidate, CompletionResult, complete};
use pgblade_core::schema::SchemaTree;
use project::{Completion, CompletionDisplayOptions, CompletionResponse, CompletionSource};
use text::{Anchor, ToOffset};

use crate::connection_panel::ConnectionPanel;
use crate::editor_binding::buffer_key;

/// The connection panel that owns the schemas, shared by every editor's wrapper. It is filled
/// once the workspace creates the panel, so wrappers created earlier still see it.
#[derive(Clone, Default)]
pub struct ConnectionPanelHandle(Rc<RefCell<Option<WeakEntity<ConnectionPanel>>>>);

impl ConnectionPanelHandle {
    pub fn set(&self, panel: WeakEntity<ConnectionPanel>) {
        *self.0.borrow_mut() = Some(panel);
    }

    fn upgrade(&self) -> Option<Entity<ConnectionPanel>> {
        self.0.borrow().as_ref()?.upgrade()
    }
}

/// Completes SQL buffers from the schema of the connection the buffer is bound to, and
/// delegates everything else, and every LSP response, to the inner provider. Each editor
/// gets its own instance, because the inner provider belongs to that editor.
pub struct SqlCompletionProvider {
    inner: Option<Rc<dyn CompletionProvider>>,
    connection_panel: ConnectionPanelHandle,
}

/// Wraps the provider an editor already has. Read on every request, so schema reloads apply to
/// the next keystroke.
pub fn wrap_completion_provider(
    connection_panel: &ConnectionPanelHandle,
    existing: Option<Rc<dyn CompletionProvider>>,
) -> Rc<SqlCompletionProvider> {
    Rc::new(SqlCompletionProvider {
        inner: existing,
        connection_panel: connection_panel.clone(),
    })
}

impl SqlCompletionProvider {
    /// The SQL response for `buffer`, resolved against the connection the buffer is bound to.
    /// The editor entity is never read here: it is being updated while completions run.
    fn sql_response(
        &self,
        buffer: &Entity<Buffer>,
        buffer_position: Anchor,
        cx: &App,
    ) -> Option<CompletionResponse> {
        let buffer_ref = buffer.read(cx);
        if !crate::buffer_is_sql(buffer_ref) {
            return None;
        }
        let panel_entity = self.connection_panel.upgrade()?;
        let panel = panel_entity.read(cx);
        let connection_id = panel.connection_for_context(Some(buffer_key(buffer, cx)))?;
        sql_response(
            buffer_ref,
            buffer_position,
            panel.schema_tree(connection_id),
        )
    }
}

impl CompletionProvider for SqlCompletionProvider {
    fn completions(
        &self,
        buffer: &Entity<Buffer>,
        buffer_position: text::Anchor,
        trigger: CompletionContext,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> Task<anyhow::Result<Vec<CompletionResponse>>> {
        let inner_task = if let Some(inner) = self.inner.as_ref() {
            inner.completions(buffer, buffer_position, trigger.clone(), window, cx)
        } else {
            Task::ready(Ok(Vec::new()))
        };

        let Some(sql_response) = self.sql_response(buffer, buffer_position, cx) else {
            return inner_task;
        };

        cx.foreground_executor().spawn(async move {
            let mut responses = inner_task.await.unwrap_or_else(|error| {
                tracing::warn!("inner completion provider failed: {error:#}");
                Vec::new()
            });
            responses.push(sql_response);
            Ok(responses)
        })
    }

    fn is_completion_trigger(
        &self,
        buffer: &Entity<Buffer>,
        position: language::Anchor,
        text: &str,
        trigger_in_words: bool,
        cx: &mut Context<Editor>,
    ) -> bool {
        let inner_trigger = if let Some(inner) = self.inner.as_ref() {
            inner.is_completion_trigger(buffer, position, text, trigger_in_words, cx)
        } else {
            false
        };

        let sql_trigger = (trigger_in_words || text == "." || text == "_")
            && crate::buffer_is_sql(buffer.read(cx));

        inner_trigger || sql_trigger
    }

    fn resolve_completions(
        &self,
        buffer: Entity<Buffer>,
        completion_indices: Vec<usize>,
        completions: Rc<RefCell<Box<[Completion]>>>,
        cx: &mut Context<Editor>,
    ) -> Task<anyhow::Result<bool>> {
        if let Some(inner) = self.inner.as_ref() {
            inner.resolve_completions(buffer, completion_indices, completions, cx)
        } else {
            Task::ready(Ok(false))
        }
    }

    fn apply_additional_edits_for_completion(
        &self,
        buffer: Entity<Buffer>,
        completions: Rc<RefCell<Box<[Completion]>>>,
        completion_index: usize,
        push_to_history: bool,
        all_commit_ranges: Vec<std::ops::Range<language::Anchor>>,
        cx: &mut Context<Editor>,
    ) -> Task<anyhow::Result<Option<language::Transaction>>> {
        if let Some(inner) = self.inner.as_ref() {
            inner.apply_additional_edits_for_completion(
                buffer,
                completions,
                completion_index,
                push_to_history,
                all_commit_ranges,
                cx,
            )
        } else {
            Task::ready(Ok(None))
        }
    }

    fn sort_completions(&self) -> bool {
        if let Some(inner) = self.inner.as_ref() {
            inner.sort_completions()
        } else {
            true
        }
    }

    fn filter_completions(&self) -> bool {
        if let Some(inner) = self.inner.as_ref() {
            inner.filter_completions()
        } else {
            true
        }
    }
}

/// The engine's suggestions for `buffer`, or `None` when there is no schema or nothing to
/// offer (inside a string or comment, for example).
fn sql_response(
    buffer: &Buffer,
    buffer_position: Anchor,
    schema: Option<&SchemaTree>,
) -> Option<CompletionResponse> {
    let source = buffer.text();
    let offset = buffer_position.to_offset(buffer);
    let result = engine_result(&source, offset, schema?)?;
    let replace_start = buffer.anchor_before(result.replace_start);
    let replace_range = replace_start..buffer_position;
    let completions = result
        .items
        .iter()
        .map(|candidate| project_completion(candidate, replace_range.clone(), replace_start))
        .collect();
    Some(CompletionResponse {
        completions,
        display_options: CompletionDisplayOptions::default(),
        is_incomplete: false,
    })
}

fn engine_result(source: &str, offset: usize, schema: &SchemaTree) -> Option<CompletionResult> {
    let result = complete(source, offset, schema);
    (!result.items.is_empty()).then_some(result)
}

fn project_completion(
    candidate: &CompletionCandidate,
    replace_range: Range<Anchor>,
    match_start: Anchor,
) -> Completion {
    let label_text = completion_label(candidate);
    Completion {
        replace_range,
        new_text: candidate.insert_text.clone(),
        label: CodeLabel::plain(label_text, Some(&candidate.label)),
        documentation: None,
        source: CompletionSource::Custom,
        icon_path: None,
        match_start: Some(match_start),
        snippet_deduplication_key: None,
        insert_text_mode: None,
        confirm: None,
        group: None,
        icon_color: None,
    }
}

fn completion_label(candidate: &CompletionCandidate) -> String {
    match &candidate.detail {
        Some(detail) => format!("{}  {detail}", candidate.label),
        None => candidate.label.clone(),
    }
}

#[cfg(test)]
mod completion_tests {
    use super::{completion_label, sql_response};
    use gpui::{AppContext as _, TestAppContext};
    use language::Buffer;
    use pgblade_core::completion::{CompletionCandidate, CompletionKind};
    use pgblade_core::schema::{
        ColumnInfo, SchemaEntry, SchemaInfo, SchemaTree, TableEntry, TableInfo, TableKind,
    };
    use text::ToOffset;

    fn column(name: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: "text".into(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            ordinal_position: 1,
            identity: false,
            identity_always: false,
            generated: false,
        }
    }

    fn users_tree() -> SchemaTree {
        let table = TableEntry {
            info: TableInfo {
                schema: "public".into(),
                name: "users".into(),
                kind: TableKind::Table,
                row_estimate: None,
            },
            columns: vec![column("id"), column("name"), column("email")],
            constraints: Vec::new(),
            foreign_keys: Vec::new(),
            indexes: Vec::new(),
            triggers: Vec::new(),
        };
        SchemaTree {
            schemas: vec![SchemaEntry {
                info: SchemaInfo {
                    name: "public".into(),
                    is_default: true,
                },
                tables: vec![table],
                views: Vec::new(),
                materialized_views: Vec::new(),
                functions: Vec::new(),
                sequences: Vec::new(),
            }],
        }
    }

    #[gpui::test]
    fn alias_completion_maps_columns_of_the_aliased_table(cx: &mut TestAppContext) {
        let tree = users_tree();
        let text = "SELECT u. FROM users u";
        let cursor = "SELECT u.".len();
        let buffer = cx.new(|cx| Buffer::local(text, cx));
        let response = buffer.read_with(cx, |buffer, _| {
            let position = buffer.anchor_after(cursor);
            sql_response(buffer, position, Some(&tree))
        });
        let response = response.expect("alias columns should be offered");
        let names: Vec<&str> = response
            .completions
            .iter()
            .map(|completion| completion.new_text.as_str())
            .collect();
        assert!(names.contains(&"name"), "got {names:?}");
        assert!(names.contains(&"email"), "got {names:?}");
    }

    #[gpui::test]
    fn completion_replaces_the_typed_prefix(cx: &mut TestAppContext) {
        let tree = users_tree();
        let text = "SELECT * FROM us";
        let buffer = cx.new(|cx| Buffer::local(text, cx));
        let (start, end, label) = buffer.read_with(cx, |buffer, _| {
            let position = buffer.anchor_after(text.len());
            let response = sql_response(buffer, position, Some(&tree))
                .expect("table prefix should be offered");
            let completion = response
                .completions
                .into_iter()
                .find(|completion| completion.new_text == "users")
                .expect("users should be offered");
            (
                completion.replace_range.start.to_offset(buffer),
                completion.replace_range.end.to_offset(buffer),
                completion.label.text().to_string(),
            )
        });
        assert_eq!((start, end), ("SELECT * FROM ".len(), text.len()));
        assert!(label.starts_with("users"), "got {label}");
    }

    #[gpui::test]
    fn nothing_is_offered_inside_a_string(cx: &mut TestAppContext) {
        let tree = users_tree();
        let text = "SELECT 'u.' FROM users u";
        let cursor = "SELECT 'u.".len();
        let buffer = cx.new(|cx| Buffer::local(text, cx));
        let response = buffer.read_with(cx, |buffer, _| {
            let position = buffer.anchor_after(cursor);
            sql_response(buffer, position, Some(&tree))
        });
        assert!(response.is_none());
    }

    #[gpui::test]
    fn no_schema_means_no_sql_response(cx: &mut TestAppContext) {
        let text = "SELECT u. FROM users u";
        let buffer = cx.new(|cx| Buffer::local(text, cx));
        let response = buffer.read_with(cx, |buffer, _| {
            let position = buffer.anchor_after("SELECT u.".len());
            sql_response(buffer, position, None)
        });
        assert!(response.is_none());
    }

    #[test]
    fn label_shows_the_detail_after_the_label() {
        let with_detail = CompletionCandidate {
            label: "email".into(),
            insert_text: "email".into(),
            kind: CompletionKind::Column,
            detail: Some("text".into()),
        };
        assert_eq!(completion_label(&with_detail), "email  text");

        let without_detail = CompletionCandidate {
            detail: None,
            ..with_detail
        };
        assert_eq!(completion_label(&without_detail), "email");
    }
}

#[cfg(test)]
mod wrapper_tests {
    use super::*;

    struct FixedSortProvider(bool);

    impl CompletionProvider for FixedSortProvider {
        fn completions(
            &self,
            _buffer: &Entity<Buffer>,
            _buffer_position: text::Anchor,
            _trigger: CompletionContext,
            _window: &mut Window,
            _cx: &mut Context<Editor>,
        ) -> Task<anyhow::Result<Vec<CompletionResponse>>> {
            Task::ready(Ok(Vec::new()))
        }

        fn is_completion_trigger(
            &self,
            _buffer: &Entity<Buffer>,
            _position: language::Anchor,
            _text: &str,
            _trigger_in_words: bool,
            _cx: &mut Context<Editor>,
        ) -> bool {
            false
        }

        fn sort_completions(&self) -> bool {
            self.0
        }
    }

    #[test]
    fn each_editor_wrapper_delegates_to_its_own_inner_provider() {
        let panel = ConnectionPanelHandle::default();
        let first = wrap_completion_provider(
            &panel,
            Some(Rc::new(FixedSortProvider(false)) as Rc<dyn CompletionProvider>),
        );
        let second = wrap_completion_provider(
            &panel,
            Some(Rc::new(FixedSortProvider(true)) as Rc<dyn CompletionProvider>),
        );

        assert!(!first.sort_completions());
        assert!(second.sort_completions());
    }
}
