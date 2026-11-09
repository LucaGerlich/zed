use super::*;

#[gpui::test]
async fn load_more_keeps_a_delete_on_the_same_row_key(cx: &mut TestAppContext) {
    let session = FakeSession::new(true);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, _window, cx| {
        editor.select_row(0, cx);
        editor.load_next_page(cx);
    });
    cx.run_until_parked();
    editor.update_in(cx, |editor, _window, cx| {
        editor.delete_selected_row(cx);
        assert_eq!(editor.pending.deletes(), &[orders_key(1)]);
    });
}

#[gpui::test]
async fn load_more_keeps_a_selected_insert_row(cx: &mut TestAppContext) {
    let session = FakeSession::new(true);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, _window, cx| {
        editor.add_row(cx);
        editor.load_next_page(cx);
    });
    cx.run_until_parked();
    editor.update_in(cx, |editor, _window, cx| {
        editor.delete_selected_row(cx);
        assert_eq!(editor.pending.inserts().count(), 0);
    });
}

#[gpui::test]
async fn a_save_reloads_the_page_and_keeps_edits_made_while_its_prompt_was_open(
    cx: &mut TestAppContext,
) {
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
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(1, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "later", window, cx);
        editor.commit_inline_edit(window, cx);
    });
    cx.simulate_prompt_answer("Execute");
    cx.run_until_parked();

    assert_eq!(session.applied().len(), 1);
    assert!(
        session.executed().len() >= 2,
        "the page reloads after a save"
    );
    editor.read_with(cx, |editor, _| {
        assert_eq!(editor.pending.change_count(), 1);
        assert_eq!(
            editor.pending.updates().next().map(|(key, _)| key.clone()),
            Some(orders_key(2))
        );
    });
}

#[gpui::test]
async fn a_rolled_back_failure_blocks_saving_until_a_reload(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.fail_apply_with(ApplyErrorKind::RollbackFailed {
        cause: Box::new(ApplyErrorKind::RowCountMismatch {
            expected: 1,
            actual: 0,
        }),
        rollback: QueryError::Other {
            message: "connection lost".to_string(),
        },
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
    editor.update_in(cx, |editor, window, cx| {
        editor.save(window, cx);
    });
    cx.run_until_parked();

    assert_eq!(session.applied().len(), 1, "a second save must not run");
    editor.read_with(cx, |editor, _| {
        let message = editor.save_error.as_deref().expect("a save error");
        assert!(message.contains("uncertain"), "{message}");
        assert_eq!(editor.pending.change_count(), 1);
    });
}

#[gpui::test]
async fn reloading_with_pending_edits_asks_and_discard_drops_them(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        editor.request_reload(window, cx);
    });
    cx.simulate_prompt_answer("Discard");
    cx.run_until_parked();

    assert_eq!(session.executed().len(), 2, "the page reloads");
    editor.read_with(cx, |editor, _| assert!(editor.pending.is_empty()));
}

#[gpui::test]
async fn cancelling_a_reload_keeps_pending_edits(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        editor.request_reload(window, cx);
    });
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();

    assert_eq!(
        session.executed().len(),
        1,
        "a cancelled reload does not run"
    );
    editor.read_with(cx, |editor, _| assert_eq!(editor.pending.change_count(), 1));
}

#[gpui::test]
async fn deleting_a_row_with_cell_edits_says_they_were_dropped(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        editor.delete_selected_row(cx);
        let message = editor.edit_message.as_deref().expect("a notice");
        assert!(message.contains("dropped"), "{message}");
    });
}

#[gpui::test]
async fn an_uncertain_outcome_that_lands_while_the_prompt_is_open_blocks_the_confirmed_save(
    cx: &mut TestAppContext,
) {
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
    editor.update(cx, |editor, _| editor.save_uncertain = true);
    cx.simulate_prompt_answer("Execute");
    cx.run_until_parked();

    assert!(
        session.applied().is_empty(),
        "an uncertain editor must not apply a save confirmed after the uncertainty"
    );
    editor.read_with(cx, |editor, _| {
        let message = editor.save_error.as_deref().expect("a save error");
        assert!(message.contains("uncertain"), "{message}");
        assert_eq!(editor.pending.change_count(), 1);
    });
}

#[gpui::test]
async fn a_save_that_started_while_the_prompt_was_open_is_refused_when_confirmed(
    cx: &mut TestAppContext,
) {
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
    editor.update(cx, |editor, _| editor.busy = true);
    cx.simulate_prompt_answer("Execute");
    cx.run_until_parked();

    assert!(session.applied().is_empty(), "a busy editor must not apply");
    editor.read_with(cx, |editor, _| {
        assert_eq!(
            editor.save_error.as_deref(),
            Some(crate::table_data_editor::save::BUSY_SAVE)
        );
    });
}

#[gpui::test]
async fn discarding_after_an_uncertain_save_reloads_and_clears_the_block(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.fail_apply_with(ApplyErrorKind::RollbackFailed {
        cause: Box::new(ApplyErrorKind::RowCountMismatch {
            expected: 1,
            actual: 0,
        }),
        rollback: QueryError::Other {
            message: "connection lost".to_string(),
        },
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
    editor.update_in(cx, |editor, window, cx| {
        editor.request_reload(window, cx);
    });
    // The prompt offers only Discard and Cancel, so the reload waits for Discard.
    cx.run_until_parked();
    assert_eq!(session.executed().len(), 1);
    editor.read_with(cx, |editor, _| assert_eq!(editor.pending.change_count(), 1));

    cx.simulate_prompt_answer("Discard");
    cx.run_until_parked();
    assert_eq!(session.executed().len(), 2, "Discard reloads the page");
    editor.read_with(cx, |editor, _| {
        assert!(editor.pending.is_empty());
        assert!(!editor.save_uncertain, "a reload clears the uncertainty");
    });
}

#[gpui::test]
async fn set_null_on_an_untouched_null_cell_changes_nothing(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.queue_rows(status_rows(CellValue::Null));
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, _window, cx| {
        editor.select_cell(0, 1, cx);
        editor.edit_active_cell(CellEdit::Null, cx);
        assert!(editor.pending.is_empty());
    });
}

#[gpui::test]
async fn set_null_on_a_value_cell_records_null(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, _window, cx| {
        editor.select_cell(0, 1, cx);
        editor.edit_active_cell(CellEdit::Null, cx);
        assert_eq!(editor.pending.change_count(), 1);
    });
}

#[gpui::test]
async fn set_null_on_an_original_null_clears_a_typed_edit(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.queue_rows(status_rows(CellValue::Null));
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "x", window, cx);
        editor.commit_inline_edit(window, cx);
        assert_eq!(editor.pending.change_count(), 1);
        editor.edit_active_cell(CellEdit::Null, cx);
        assert!(editor.pending.is_empty());
    });
}

#[gpui::test]
async fn set_null_on_an_unsupported_cell_is_refused(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.queue_rows(status_rows(CellValue::Unsupported {
        type_name: "money".to_string(),
    }));
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, _window, cx| {
        editor.select_cell(0, 1, cx);
        editor.edit_active_cell(CellEdit::Null, cx);
        assert!(editor.pending.is_empty());
        let message = editor.edit_message.as_deref().expect("a message");
        assert!(message.contains("cannot be edited"), "{message}");
    });
}

#[gpui::test]
async fn set_default_on_an_untouched_added_cell_records_nothing(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, _window, cx| {
        editor.add_row(cx);
        editor.select_cell(2, 1, cx);
        editor.edit_active_cell(CellEdit::Default, cx);
        let id = editor
            .pending
            .inserts()
            .next()
            .map(|(id, _)| id)
            .expect("an insert row");
        assert!(
            editor
                .pending
                .edit_for(&CellTarget::Inserted(id), "status")
                .is_none()
        );
    });
}

#[gpui::test]
async fn edits_on_rows_that_left_the_page_are_counted(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "closed", window, cx);
        editor.commit_inline_edit(window, cx);
        assert_eq!(editor.off_page_pending_rows(), 0);
    });
    session.queue_rows(vec![
        vec![CellValue::Integer(2), CellValue::Text("open".to_string())],
        vec![CellValue::Integer(3), CellValue::Text("open".to_string())],
    ]);
    editor.update_in(cx, |editor, _window, cx| editor.apply_inputs(cx));
    cx.run_until_parked();
    editor.read_with(cx, |editor, _| {
        assert_eq!(editor.pending.change_count(), 1);
        assert_eq!(editor.off_page_pending_rows(), 1);
    });
}

#[gpui::test]
async fn set_empty_string_on_a_value_cell_records_an_empty_string(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, _window, cx| {
        editor.select_cell(0, 1, cx);
        editor.edit_active_cell(CellEdit::Value(String::new()), cx);
        assert_eq!(editor.pending.change_count(), 1);
        assert!(editor.edit_message.is_none());
    });
}

#[gpui::test]
async fn set_empty_string_on_an_original_empty_string_changes_nothing(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.queue_rows(status_rows(CellValue::Text(String::new())));
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, _window, cx| {
        editor.select_cell(0, 1, cx);
        editor.edit_active_cell(CellEdit::Value(String::new()), cx);
        assert!(editor.pending.is_empty());
    });
}

#[gpui::test]
async fn set_empty_string_on_an_original_empty_string_clears_a_typed_edit(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.queue_rows(status_rows(CellValue::Text(String::new())));
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.select_cell(0, 1, cx);
        editor.begin_inline_edit(window, cx);
        type_into_inline_edit(editor, "x", window, cx);
        editor.commit_inline_edit(window, cx);
        assert_eq!(editor.pending.change_count(), 1);
        editor.edit_active_cell(CellEdit::Value(String::new()), cx);
        assert!(editor.pending.is_empty());
    });
}

#[gpui::test]
async fn set_empty_string_on_an_original_null_records_an_empty_string(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    session.queue_rows(status_rows(CellValue::Null));
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, _window, cx| {
        editor.select_cell(0, 1, cx);
        editor.edit_active_cell(CellEdit::Value(String::new()), cx);
        assert_eq!(editor.pending.change_count(), 1);
    });
}

#[gpui::test]
async fn set_empty_string_on_an_added_cell_records_an_empty_string(cx: &mut TestAppContext) {
    let session = FakeSession::new(false);
    let (editor, cx) = loaded_editor(cx, session.clone(), &keyed_tree(), Environment::Local).await;
    editor.update_in(cx, |editor, _window, cx| {
        editor.add_row(cx);
        editor.select_cell(2, 1, cx);
        editor.edit_active_cell(CellEdit::Value(String::new()), cx);
        let id = editor
            .pending
            .inserts()
            .next()
            .map(|(id, _)| id)
            .expect("an insert row");
        assert_eq!(
            editor.pending.edit_for(&CellTarget::Inserted(id), "status"),
            Some(&CellEdit::Value(String::new()))
        );
    });
}
