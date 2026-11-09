use editor::Editor;
use gpui::{App, Context, Entity, Window};
use pgblade_core::completion::{Resolution, resolve_object_at};
use pgblade_core::connection::ConnectionId;
use workspace::Workspace;
use workspace::notifications::NotificationId;

use crate::connection_panel::ConnectionPanel;
use crate::{
    GoToDatabaseObject, focused_editor, resolve_editor_target, show_result_message,
    statement_source_from_editor,
};

pub(crate) fn go_to_object_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(editor) = focused_editor(workspace, window, cx) else {
        show_go_to_message(workspace, "Focus a SQL editor to go to an object.", cx);
        return;
    };
    go_to_object_in_editor(workspace, &editor, window, cx);
}

// The rerun resolves against the editor that started the action, not whichever editor
// has focus once the binding has connected.
fn go_to_object_in_editor(
    workspace: &mut Workspace,
    editor: &Entity<Editor>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let (text, _selection, cursor, _is_sql) = statement_source_from_editor(editor, cx);
    let rerun_editor = editor.downgrade();
    let target = match resolve_editor_target(
        workspace,
        Some(editor),
        move |workspace, window, cx| {
            if let Some(editor) = rerun_editor.upgrade() {
                go_to_object_in_editor(workspace, &editor, window, cx);
            }
        },
        window,
        cx,
    ) {
        Ok(target) => target,
        Err(message) => {
            show_go_to_message(workspace, &message, cx);
            return;
        }
    };
    let connection_id = target.connection_id;
    let resolution = workspace.panel::<ConnectionPanel>(cx).and_then(|panel| {
        panel
            .read(cx)
            .schema_tree(connection_id)
            .map(|tree| resolve_object_at(&text, cursor, tree))
    });
    let Some(resolution) = resolution else {
        let message = format!("The schema of {} is still loading.", target.connection_name);
        show_go_to_message(workspace, &message, cx);
        return;
    };
    let workspace_handle = cx.entity();
    window.defer(cx, move |window, cx| {
        open_resolution(&workspace_handle, connection_id, resolution, window, cx);
    });
}

fn open_resolution(
    workspace: &Entity<Workspace>,
    connection_id: ConnectionId,
    resolution: Resolution,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(panel) = workspace.read(cx).panel::<ConnectionPanel>(cx) else {
        return;
    };
    match resolution {
        Resolution::Table { schema, name }
        | Resolution::View { schema, name }
        | Resolution::MaterializedView { schema, name } => {
            let ddl = panel.read(cx).table_ddl(connection_id, &schema, &name);
            match ddl {
                Some(ddl) => workspace.update(cx, |workspace, cx| {
                    show_result_message(workspace, &ddl, window, cx);
                }),
                None => show_go_to_toast(workspace, "The object is no longer in the schema.", cx),
            }
        }
        Resolution::Function {
            schema,
            name,
            identity_arguments,
        } => panel.update(cx, |panel, cx| {
            panel.show_function_source(connection_id, &name, &schema, &identity_arguments, cx);
        }),
        Resolution::Sequence { schema, name } => panel.update(cx, |panel, cx| {
            panel.show_sequence_ddl(connection_id, &schema, &name, cx);
        }),
        other => {
            let message = other
                .message()
                .unwrap_or_else(|| "No database object under the cursor".to_string());
            show_go_to_toast(workspace, &message, cx);
        }
    }
}

fn show_go_to_message(workspace: &mut Workspace, message: &str, cx: &mut Context<Workspace>) {
    workspace.show_toast(
        workspace::Toast::new(
            NotificationId::unique::<GoToDatabaseObject>(),
            message.to_string(),
        ),
        cx,
    );
}

fn show_go_to_toast(workspace: &Entity<Workspace>, message: &str, cx: &mut App) {
    workspace.update(cx, |workspace, cx| {
        show_go_to_message(workspace, message, cx)
    });
}
