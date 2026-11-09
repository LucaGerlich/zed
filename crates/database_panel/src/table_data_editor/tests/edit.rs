use super::*;

use crate::cell_viewer::{CellViewer, ViewerWrite, focused_cell_request};
use crate::data_grid::CellClick;

#[gpui::test]
async fn editing_a_cell_and_saving_sends_the_update(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        assert_eq!(editor.pending.change_count(), 1);
        editor.save(window, cx);
    });
    cx.run_until_parked();

    let applied = session.applied();
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0].len(), 1);
    assert!(applied[0][0].starts_with("UPDATE \"public\".\"orders\" SET \"status\" = 'closed'"));
    editor.read_with(cx, |editor, _| {
        assert!(editor.pending.is_empty());
        assert!(editor.failed_target.is_none());
    });
}

#[gpui::test]
async fn row_count_mismatch_keeps_changes_and_highlights_the_row(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.fail_apply_with(ApplyErrorKind::RowCountMismatch {
        expected: 1,
        actual: 0,
    });
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        editor.save(window, cx);
    });
    cx.run_until_parked();

    editor.read_with(cx, |editor, _| {
        assert_eq!(editor.pending.change_count(), 1);
        assert_eq!(
            editor.failed_target,
            Some(CellTarget::Existing(orders_key(1)))
        );
        let message = editor.save_error.as_deref().expect("a save error");
        assert!(message.contains("refresh and retry"), "{message}");
    });
}

#[gpui::test]
async fn revert_all_clears_pending_changes(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        editor.revert_all(cx);
        assert!(editor.pending.is_empty());
    });
    cx.run_until_parked();
    assert!(session.applied().is_empty());
}

#[gpui::test]
async fn deleting_a_row_and_saving_sends_the_delete(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_row(1, cx);
        editor.delete_selected_row(cx);
        assert_eq!(editor.pending.change_count(), 1);
        editor.save(window, cx);
    });
    cx.run_until_parked();

    let applied = session.applied();
    assert_eq!(applied.len(), 1);
    assert!(applied[0][0].starts_with("DELETE FROM \"public\".\"orders\""));
}

#[gpui::test]
async fn saving_on_a_production_connection_waits_for_confirmation(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) =
        loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Production).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        editor.save(window, cx);
    });
    cx.run_until_parked();
    assert!(session.applied().is_empty());

    cx.simulate_prompt_answer("Execute");
    cx.run_until_parked();
    assert_eq!(session.applied().len(), 1);
}

#[gpui::test]
async fn cancelling_an_inline_edit_records_nothing(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.cancel_inline_edit(cx);
        assert!(editor.inline_edit.is_none());
        assert!(editor.pending.is_empty());
    });
}

#[gpui::test]
async fn editing_a_primary_key_shows_the_model_error_inline(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 0, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "9", window, cx);
        editor.commit_inline_edit(window, cx);
        assert!(editor.pending.is_empty());
        let message = editor.edit_message.as_deref().expect("an inline message");
        assert!(message.contains("primary key"), "{message}");
    });
}

#[gpui::test]
async fn added_row_is_inserted_on_save(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.add_row(cx);
        assert_eq!(editor.grid.as_ref().map(DataGrid::row_count), Some(3));
        editor.select_cell(2, 0, cx);
        editor.edit_active_cell(CellEdit::Value("7".to_string()), cx);
        editor.select_cell(2, 1, cx);
        editor.edit_active_cell(CellEdit::Value("new".to_string()), cx);
        editor.save(window, cx);
    });
    cx.run_until_parked();

    let applied = session.applied();
    assert_eq!(applied.len(), 1);
    assert!(applied[0][0].starts_with("INSERT INTO \"public\".\"orders\""));
}

#[gpui::test]
async fn tables_without_a_primary_key_cannot_be_edited(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) =
        loaded_editor(cx, session.clone(), &keyless_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        assert!(editor.inline_edit.is_none());
        editor.add_row(cx);
        assert!(editor.pending.is_empty());
    });
}

#[gpui::test]
async fn preview_shows_the_statements_without_running_them(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        editor.preview_sql(window, cx);
        let preview = editor.preview_text(cx).expect("the preview is open");
        assert!(
            preview.contains("UPDATE \"public\".\"orders\""),
            "{preview}"
        );
    });
    cx.run_until_parked();
    assert!(session.applied().is_empty());
}

#[gpui::test]
async fn committing_an_untouched_null_cell_writes_nothing(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.queue_rows(status_rows(CellValue::Null));
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        editor.commit_inline_edit(window, cx);
        assert!(editor.pending.is_empty());
    });
}

#[gpui::test]
async fn an_array_cell_opens_as_its_array_literal_and_round_trips(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.queue_rows(status_rows(CellValue::Array(vec![CellValue::Text(
        "a,b".to_string(),
    )])));
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        let text = editor
            .inline_edit_input()
            .expect("an inline edit is open")
            .read(cx)
            .text(cx);
        assert_eq!(text, "{\"a,b\"}");
        editor.commit_inline_edit(window, cx);
        assert!(editor.pending.is_empty());
    });
}

#[gpui::test]
async fn restoring_the_original_text_leaves_no_pending_change(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        assert_eq!(editor.pending.change_count(), 1);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "open", window, cx);
        editor.commit_inline_edit(window, cx);
        assert!(editor.pending.is_empty());
    });
}

#[gpui::test]
async fn unsupported_cells_are_refused_inline(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.queue_rows(status_rows(CellValue::Unsupported {
        type_name: "money".to_string(),
    }));
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        assert!(editor.inline_edit.is_none());
        let message = editor.edit_message.as_deref().expect("a message");
        assert!(message.contains("cannot be edited"), "{message}");
    });
}

#[gpui::test]
async fn a_refresh_clears_the_selected_cell_instead_of_moving_the_edit(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    session.queue_rows(vec![
        vec![CellValue::Integer(2), CellValue::Text("open".to_string())],
        vec![CellValue::Integer(1), CellValue::Text("open".to_string())],
    ]);
    editor.update_in(cx, |editor, _window, cx| {
        editor.select_cell(1, 1, cx);
        editor.apply_inputs(cx);
    });
    cx.run_until_parked();
    editor.update_in(cx, |editor, _window, cx| {
        editor.edit_active_cell(CellEdit::Null, cx);
        assert!(editor.pending.is_empty());
    });
}

#[gpui::test]
async fn set_empty_string_saves_an_empty_string_not_null(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, _window, cx| {
        editor.select_cell(0, 1, cx);
        editor.edit_active_cell(CellEdit::Value(String::new()), cx);
    });
    editor.update_in(cx, |editor, window, cx| editor.save(window, cx));
    cx.run_until_parked();

    let applied = session.applied();
    assert_eq!(applied.len(), 1);
    assert!(
        applied[0][0].contains("SET \"status\" = ''"),
        "{}",
        applied[0][0]
    );
}

#[gpui::test]
async fn an_always_identity_column_refuses_edits_inline(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.queue_result(identity_columns(), identity_rows());
    let (editor, cx) =
        loaded_editor(cx, session.clone(), &identity_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 2, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "99", window, cx);
        editor.commit_inline_edit(window, cx);
        assert!(editor.pending.is_empty());
        let message = editor.edit_message.as_deref().expect("an inline message");
        assert!(
            message.contains("is generated and cannot be edited"),
            "{message}"
        );
    });
}

#[gpui::test]
async fn inserts_leave_always_identity_columns_out(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.queue_result(identity_columns(), identity_rows());
    let (editor, cx) =
        loaded_editor(cx, session.clone(), &identity_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.add_row(cx);
        editor.select_cell(2, 0, cx);
        editor.edit_active_cell(CellEdit::Value("7".to_string()), cx);
        editor.select_cell(2, 1, cx);
        editor.edit_active_cell(CellEdit::Value("new".to_string()), cx);
        editor.select_cell(2, 2, cx);
        editor.edit_active_cell(CellEdit::Value("5".to_string()), cx);
        let message = editor.edit_message.clone().expect("an inline message");
        assert!(
            message.contains("is generated and cannot be edited"),
            "{message}"
        );
        editor.save(window, cx);
    });
    cx.run_until_parked();

    let applied = session.applied();
    assert_eq!(applied.len(), 1);
    assert!(applied[0][0].starts_with("INSERT INTO \"public\".\"orders\""));
    assert!(!applied[0][0].contains("serial_id"), "{}", applied[0][0]);
}

#[gpui::test]
async fn the_cell_viewer_applies_text_through_the_pending_changes(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    let writer = editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        window.focus(&editor.grid_focus, cx);
        let request = editor
            .cell_viewer_request(window, cx)
            .expect("a request for the focused cell");
        request.editing.expect("an editable cell").write
    });
    cx.update(|_window, cx| writer(ViewerWrite::Text("closed".to_string()), cx))
        .expect("the text applies");
    editor.read_with(cx, |editor, _| assert_eq!(editor.pending.change_count(), 1));
    editor.update_in(cx, |editor, window, cx| editor.save(window, cx));
    cx.run_until_parked();

    let applied = session.applied();
    assert!(applied[0][0].starts_with("UPDATE \"public\".\"orders\" SET \"status\" = 'closed'"));
}

#[gpui::test]
async fn the_cell_viewer_sets_null_through_the_pending_changes(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    let writer = editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        window.focus(&editor.grid_focus, cx);
        let request = editor
            .cell_viewer_request(window, cx)
            .expect("a request for the focused cell");
        request.editing.expect("an editable cell").write
    });
    cx.update(|_window, cx| writer(ViewerWrite::Null, cx))
        .expect("NULL applies");
    editor.update_in(cx, |editor, window, cx| editor.save(window, cx));
    cx.run_until_parked();

    let applied = session.applied();
    assert!(applied[0][0].contains("\"status\" = NULL"));
}

#[gpui::test]
async fn the_cell_viewer_on_a_generated_column_is_read_only(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.queue_result(identity_columns(), identity_rows());
    let (editor, cx) =
        loaded_editor(cx, session.clone(), &identity_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 2, cx);
        window.focus(&editor.grid_focus, cx);
        let request = editor
            .cell_viewer_request(window, cx)
            .expect("a request for the focused cell");
        assert!(request.editing.is_none());
    });
}

#[gpui::test]
async fn a_click_on_a_cell_without_a_key_opens_the_full_value_read_only(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let long = format!("{}END", "y".repeat(800));
    session.queue_result(
        columns(),
        vec![vec![CellValue::Integer(1), CellValue::Text(long.clone())]],
    );
    let (editor, cx) =
        loaded_editor(cx, session.clone(), &keyless_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.cell_clicked(0, 1, CellClick::default(), window, cx);
        let request = editor
            .cell_viewer_request(window, cx)
            .expect("a read-only request for the clicked cell");
        assert!(request.editing.is_none());
        assert!(matches!(request.value, CellValue::Text(ref text) if *text == long));
    });
}

#[gpui::test]
async fn view_cell_on_a_table_without_a_key_opens_the_read_only_viewer(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;
    let window = cx.add_window(|window, cx| Workspace::test_new(project.clone(), window, cx));
    let session = FakeSession::new(false);
    let long = format!("{}END", "z".repeat(800));
    session.queue_result(
        columns(),
        vec![vec![CellValue::Integer(1), CellValue::Text(long.clone())]],
    );
    let shared: Arc<dyn DatabaseSession> = session.clone();
    let tree = keyless_tree();
    let source = source(shared, Some(&tree));
    window
        .update(cx, |workspace, window, cx| {
            open_table_data_editor(workspace, source, None, window, cx);
        })
        .expect("workspace window");
    cx.run_until_parked();

    window
        .update(cx, |workspace, window, cx| {
            let editor = workspace
                .items_of_type::<TableDataEditor>(cx)
                .next()
                .expect("an open data editor");
            editor.update(cx, |editor, cx| {
                editor.cell_clicked(0, 1, CellClick::default(), window, cx)
            });
            let request = focused_cell_request(workspace, window, cx)
                .expect("a read-only request for the clicked cell");
            assert!(request.editing.is_none());
            assert!(matches!(request.value, CellValue::Text(ref text) if *text == long));
        })
        .expect("workspace window");
}

#[gpui::test]
async fn enter_on_a_long_value_opens_the_cell_viewer(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;
    let window = cx.add_window(|window, cx| Workspace::test_new(project.clone(), window, cx));
    let session = FakeSession::new(false);
    session.queue_result(
        columns(),
        vec![vec![
            CellValue::Integer(1),
            CellValue::Text("line one\nline two".to_string()),
        ]],
    );
    let shared: Arc<dyn DatabaseSession> = session.clone();
    let tree = keyed_tree();
    let source = source(shared, Some(&tree));
    window
        .update(cx, |workspace, window, cx| {
            open_table_data_editor(workspace, source, None, window, cx);
        })
        .expect("workspace window");
    cx.run_until_parked();

    let editor = window
        .read_with(cx, |workspace, cx| {
            workspace.items_of_type::<TableDataEditor>(cx).next()
        })
        .expect("workspace window")
        .expect("an open data editor");
    cx.update_window(window.into(), |_, window, cx| {
        editor.update(cx, |editor, cx| {
            editor.select_cell(0, 1, cx);
            window.focus(&editor.grid_focus, cx);
            editor.begin_inline_edit(window, cx);
        });
    })
    .expect("workspace window");
    cx.run_until_parked();

    let opened = window
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<CellViewer>(cx).is_some()
        })
        .expect("workspace window");
    assert!(opened);
}

#[gpui::test]
async fn set_empty_stores_an_empty_string_and_not_null(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    let writer = editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        window.focus(&editor.grid_focus, cx);
        let request = editor
            .cell_viewer_request(window, cx)
            .expect("a request for the focused cell");
        request.editing.expect("an editable cell").write
    });
    cx.update(|_window, cx| writer(ViewerWrite::Empty, cx))
        .expect("the empty string applies");
    editor.update_in(cx, |editor, window, cx| editor.save(window, cx));
    cx.run_until_parked();

    let applied = session.applied();
    assert!(applied[0][0].contains("\"status\" = ''"));
    assert!(!applied[0][0].contains("= NULL"));
}

#[gpui::test]
async fn the_cell_viewer_applies_text_to_an_inserted_row(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    let writer = editor.update_in(cx, |editor, window, cx| {
        editor.add_row(cx);
        editor.select_cell(2, 1, cx);
        window.focus(&editor.grid_focus, cx);
        let request = editor
            .cell_viewer_request(window, cx)
            .expect("a request for the inserted cell");
        request.editing.expect("an editable inserted cell").write
    });
    cx.update(|_window, cx| writer(ViewerWrite::Text("draft".to_string()), cx))
        .expect("the text applies");
    editor.update_in(cx, |editor, window, cx| editor.save(window, cx));
    cx.run_until_parked();

    let applied = session.applied();
    assert!(applied[0][0].starts_with("INSERT INTO \"public\".\"orders\""));
    assert!(applied[0][0].contains("'draft'"));
}

#[gpui::test]
async fn view_cell_reads_the_focused_grid_cell_and_refuses_an_open_inline_edit(
    cx: &mut TestAppContext,
) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;
    let window = cx.add_window(|window, cx| Workspace::test_new(project.clone(), window, cx));
    let session: Arc<dyn DatabaseSession> = FakeSession::new(false);
    let tree = keyed_tree();
    let source = source(session, Some(&tree));
    window
        .update(cx, |workspace, window, cx| {
            open_table_data_editor(workspace, source, None, window, cx);
        })
        .expect("workspace window");
    cx.run_until_parked();

    window
        .update(cx, |workspace, window, cx| {
            let editor = workspace
                .items_of_type::<TableDataEditor>(cx)
                .next()
                .expect("an open data editor");
            editor.update(cx, |editor, cx| {
                editor.select_cell(0, 1, cx);
                window.focus(&editor.grid_focus, cx);
            });
            let request = focused_cell_request(workspace, window, cx)
                .expect("a request for the focused grid cell");
            assert!(request.editing.is_some());

            editor.update(cx, |editor, cx| editor.begin_inline_edit(window, cx));
            assert!(focused_cell_request(workspace, window, cx).is_err());
        })
        .expect("workspace window");
}

#[gpui::test]
async fn cmd_c_copies_the_loaded_value_of_a_selected_cell(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    let loaded = editor.read_with(cx, |editor, _| {
        editor.grid.as_ref().and_then(|grid| {
            grid.rows()
                .first()
                .and_then(|row| row.get(1))
                .map(CellValue::display)
        })
    });
    editor.update_in(cx, |editor, _window, cx| {
        editor.select_cell(0, 1, cx);
        editor.copy_selection(cx);
    });
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied, loaded);
    assert!(copied.is_some());
}

#[gpui::test]
async fn shift_click_range_copies_every_loaded_row_of_the_range(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    let loaded_rows = editor.read_with(cx, |editor, _| {
        editor.grid.as_ref().map_or(0, DataGrid::row_count)
    });
    assert!(loaded_rows >= 2, "the fixture loads at least two rows");
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.cell_clicked(
            1,
            1,
            CellClick {
                double: false,
                shift: true,
            },
            window,
            cx,
        );
        editor.copy_selection(cx);
    });
    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("a range copies text");
    assert_eq!(
        copied.lines().count(),
        3,
        "header plus two rows: {copied:?}"
    );
    assert!(
        copied.lines().skip(1).all(|line| line.contains("open")),
        "{copied:?}"
    );
}
