use super::ConnectionPanel;
use super::{NOT_CONNECTED_MESSAGE, PendingAction, RerunAction};
use crate::connection_picker::ConnectionChoice;
use crate::derived_connection::{FileBindingWrite, file_binding_write};
use crate::editor_binding::{
    ActionConnection, ActionTarget, EditorKey, action_target, canonical_path, completion_target,
    repair_stored_bindings, resolve_editor_connection,
};
use gpui::*;
use pgblade_core::connection::{ConnectionId, ConnectionProfile};
use std::path::{Path, PathBuf};

impl ConnectionPanel {
    /// Read-only lookup of the connection whose schema an editor's completions and context
    /// use. It never connects and never changes a binding.
    pub fn connection_for_context(&self, editor: Option<EditorKey>) -> Option<ConnectionId> {
        match editor {
            None => self.connections.active_id(),
            Some(key) => completion_target(self.resolve_for_editor(&key)),
        }
    }

    pub(super) fn resolve_for_editor(&self, key: &EditorKey) -> ActionConnection {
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

    pub(super) fn load_editor_bindings(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn choice_for(&self, connection_id: ConnectionId) -> Option<ConnectionChoice> {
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

    pub(super) fn choice(&self, profile: &ConnectionProfile) -> ConnectionChoice {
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

    pub(super) fn bound_connection(&self, key: &EditorKey) -> Option<ConnectionId> {
        self.editor_bindings.get(key).copied()
    }
}
