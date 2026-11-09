use super::*;

fn table() -> TableRef {
    TableRef {
        schema: "public".to_string(),
        name: "orders".to_string(),
    }
}

fn column(name: &str, type_name: &str) -> EditableColumn {
    EditableColumn {
        name: name.to_string(),
        type_name: type_name.to_string(),
        nullable: true,
        has_default: false,
        generated: false,
    }
}

fn orders_columns() -> Vec<EditableColumn> {
    vec![
        column("tenant_id", "integer"),
        column("order_no", "text"),
        column("amount", "numeric(12,2)"),
        column("payload", "jsonb"),
        column("tags", "text[]"),
        column("status", "sales.order_status"),
        column("placed_on", "date"),
    ]
}

fn primary_key_columns() -> Vec<String> {
    vec!["tenant_id".to_string(), "order_no".to_string()]
}

fn orders_changes() -> PendingChanges {
    PendingChanges::new(orders_columns(), primary_key_columns())
}

fn key(tenant: i64, order_no: &str) -> RowKey {
    RowKey(vec![
        CellValue::Integer(tenant),
        CellValue::Text(order_no.to_string()),
    ])
}

fn value(text: &str) -> CellEdit {
    CellEdit::Value(text.to_string())
}

fn sql_of(changes: &PendingChanges) -> Vec<String> {
    generate_statements(&table(), changes)
        .expect("statements should generate")
        .into_iter()
        .map(|statement| statement.sql)
        .collect()
}

fn one_update(key_value: RowKey, column_name: &str, edit: CellEdit) -> PendingChanges {
    let mut changes = orders_changes();
    changes
        .set_cell(CellTarget::Existing(key_value), column_name, edit)
        .expect("edit should apply");
    changes
}

#[test]
fn composite_primary_key_updates_match_every_key_column() {
    let changes = one_update(key(7, "A-1"), "amount", value("12.50"));
    assert_eq!(
        sql_of(&changes),
        vec![
            "UPDATE \"public\".\"orders\" SET \"amount\" = '12.50' \
             WHERE \"tenant_id\" = 7 AND \"order_no\" = 'A-1'"
        ]
    );
}

#[test]
fn update_reports_exactly_one_expected_row() {
    let changes = one_update(key(1, "x"), "amount", value("1"));
    let statements = generate_statements(&table(), &changes).expect("statements should generate");
    assert_eq!(statements[0].expected_rows, Some(1));
}

#[test]
fn two_cells_of_one_row_share_one_update() {
    let mut changes = one_update(key(1, "x"), "amount", value("1"));
    changes
        .set_cell(
            CellTarget::Existing(key(1, "x")),
            "placed_on",
            value("2026-01-01"),
        )
        .expect("edit should apply");
    assert_eq!(changes.change_count(), 1);
    assert_eq!(
        sql_of(&changes),
        vec![
            "UPDATE \"public\".\"orders\" SET \"amount\" = '1', \"placed_on\" = '2026-01-01' \
             WHERE \"tenant_id\" = 1 AND \"order_no\" = 'x'"
        ]
    );
}

#[test]
fn null_and_default_edits_are_emitted_as_keywords() {
    let mut changes = orders_changes();
    changes
        .set_cell(CellTarget::Existing(key(1, "x")), "amount", CellEdit::Null)
        .expect("edit should apply");
    changes
        .set_cell(
            CellTarget::Existing(key(1, "x")),
            "placed_on",
            CellEdit::Default,
        )
        .expect("edit should apply");
    assert_eq!(
        sql_of(&changes),
        vec![
            "UPDATE \"public\".\"orders\" SET \"amount\" = NULL, \"placed_on\" = DEFAULT \
             WHERE \"tenant_id\" = 1 AND \"order_no\" = 'x'"
        ]
    );
}

#[test]
fn json_array_enum_and_date_text_are_untyped_literals() {
    let mut changes = orders_changes();
    let target = CellTarget::Existing(key(1, "x"));
    changes
        .set_cell(target.clone(), "payload", value("{\"a\": \"b\\\\c\"}"))
        .expect("edit should apply");
    changes
        .set_cell(target.clone(), "tags", value("{a,b}"))
        .expect("edit should apply");
    changes
        .set_cell(target.clone(), "status", value("shipped"))
        .expect("edit should apply");
    changes
        .set_cell(target, "placed_on", value("2026-01-31"))
        .expect("edit should apply");
    let sql = sql_of(&changes).remove(0);
    assert!(
        sql.contains("\"payload\" = E'{\"a\": \"b\\\\\\\\c\"}'"),
        "{sql}"
    );
    assert!(sql.contains("\"tags\" = '{a,b}'"), "{sql}");
    assert!(sql.contains("\"status\" = 'shipped'"), "{sql}");
    assert!(sql.contains("\"placed_on\" = '2026-01-31'"), "{sql}");
}

#[test]
fn hostile_identifiers_are_quoted_and_cannot_break_out() {
    let table = TableRef {
        schema: "pub\"lic".to_string(),
        name: "we\"ird; DROP".to_string(),
    };
    let columns = vec![column("id", "integer"), column("we\"ird", "text")];
    let mut changes = PendingChanges::new(columns, vec!["id".to_string()]);
    changes
        .set_cell(
            CellTarget::Existing(RowKey(vec![CellValue::Integer(3)])),
            "we\"ird",
            value("x"),
        )
        .expect("edit should apply");
    let statements = generate_statements(&table, &changes).expect("statements should generate");
    assert_eq!(
        statements[0].sql,
        "UPDATE \"pub\"\"lic\".\"we\"\"ird; DROP\" SET \"we\"\"ird\" = 'x' \
         WHERE \"id\" = 3"
    );
}

#[test]
fn hostile_values_stay_inside_their_literal() {
    let hostile = "it's a \\ test */ -- \n;DROP";
    let changes = one_update(key(1, "x"), "status", value(hostile));
    let sql = sql_of(&changes).remove(0);
    assert_eq!(
        sql,
        "UPDATE \"public\".\"orders\" SET \"status\" = E'it''s a \\\\ test */ -- \n;DROP' \
         WHERE \"tenant_id\" = 1 AND \"order_no\" = 'x'"
    );
}

#[test]
fn hostile_primary_key_values_are_escaped_in_where() {
    let changes = one_update(key(1, "o'brien\\"), "amount", value("1"));
    let sql = sql_of(&changes).remove(0);
    assert!(sql.ends_with("AND \"order_no\" = E'o''brien\\\\'"), "{sql}");
}

#[test]
fn generated_statements_never_contain_a_cast() {
    let mut columns = orders_columns();
    columns.push(column("ids", "integer[]"));
    columns.push(column("blob", "bytea"));
    let primary_key = vec!["ids".to_string(), "blob".to_string()];
    let mut changes = PendingChanges::new(columns, primary_key);
    changes
        .set_cell(
            CellTarget::Existing(RowKey(vec![
                CellValue::Array(vec![CellValue::Integer(1), CellValue::Null]),
                CellValue::Bytes(vec![0x0a]),
            ])),
            "status",
            value("shipped"),
        )
        .expect("edit should apply");
    changes
        .mark_delete(RowKey(vec![
            CellValue::Array(vec![CellValue::Integer(2)]),
            CellValue::Bytes(vec![0x01]),
        ]))
        .expect("delete should apply");
    let id = changes.add_insert_row().expect("insert should apply");
    changes
        .set_cell(CellTarget::Inserted(id), "amount", value("3.00"))
        .expect("edit should apply");
    changes
        .set_cell(CellTarget::Inserted(id), "tags", CellEdit::Null)
        .expect("edit should apply");
    let statements = generate_statements(&table(), &changes).expect("statements should generate");
    assert_eq!(statements.len(), 3);
    for statement in &statements {
        assert!(!statement.sql.contains("::"), "{}", statement.sql);
        assert!(!statement.sql.contains("CAST("), "{}", statement.sql);
    }
}

#[test]
fn updated_then_deleted_row_produces_only_delete() {
    let mut changes = one_update(key(1, "x"), "amount", value("1"));
    changes
        .mark_delete(key(1, "x"))
        .expect("delete should apply");
    assert_eq!(
        sql_of(&changes),
        vec!["DELETE FROM \"public\".\"orders\" WHERE \"tenant_id\" = 1 AND \"order_no\" = 'x'"]
    );
}

#[test]
fn update_for_a_deleted_key_is_skipped_at_generation() {
    let mut changes = orders_changes();
    changes
        .mark_delete(key(1, "x"))
        .expect("delete should apply");
    changes.updates.push(UpdatedRow {
        key: key(1, "x"),
        edits: vec![("amount".to_string(), value("1"))],
    });
    assert_eq!(
        sql_of(&changes),
        vec!["DELETE FROM \"public\".\"orders\" WHERE \"tenant_id\" = 1 AND \"order_no\" = 'x'"]
    );
}

#[test]
fn editing_a_deleted_row_is_rejected() {
    let mut changes = orders_changes();
    changes
        .mark_delete(key(1, "x"))
        .expect("delete should apply");
    let result = changes.set_cell(CellTarget::Existing(key(1, "x")), "amount", value("1"));
    assert_eq!(result, Err(DataEditError::RowDeleted));
}

#[test]
fn unmarking_a_delete_keeps_the_row_out_of_the_statements() {
    let mut changes = orders_changes();
    changes
        .mark_delete(key(1, "x"))
        .expect("delete should apply");
    changes
        .unmark_delete(&key(1, "x"))
        .expect("unmark should apply");
    assert!(changes.is_empty());
}

#[test]
fn statements_run_in_delete_update_insert_order() {
    let mut changes = one_update(key(2, "b"), "amount", value("2"));
    changes
        .mark_delete(key(1, "a"))
        .expect("delete should apply");
    let id = changes.add_insert_row().expect("insert should apply");
    changes
        .set_cell(CellTarget::Inserted(id), "order_no", value("new"))
        .expect("edit should apply");
    let sql = sql_of(&changes);
    assert!(sql[0].starts_with("DELETE"), "{sql:?}");
    assert!(sql[1].starts_with("UPDATE"), "{sql:?}");
    assert!(sql[2].starts_with("INSERT"), "{sql:?}");
}

#[test]
fn insert_lists_only_edited_columns() {
    let mut changes = orders_changes();
    let id = changes.add_insert_row().expect("insert should apply");
    changes
        .set_cell(CellTarget::Inserted(id), "tenant_id", value("5"))
        .expect("edit should apply");
    changes
        .set_cell(CellTarget::Inserted(id), "amount", CellEdit::Null)
        .expect("edit should apply");
    changes
        .set_cell(CellTarget::Inserted(id), "placed_on", CellEdit::Default)
        .expect("edit should apply");
    assert_eq!(
        sql_of(&changes),
        vec!["INSERT INTO \"public\".\"orders\" (\"tenant_id\", \"amount\") VALUES ('5', NULL)"]
    );
}

#[test]
fn insert_without_edits_uses_default_values() {
    let mut changes = orders_changes();
    changes.add_insert_row().expect("insert should apply");
    let statements = generate_statements(&table(), &changes).expect("statements should generate");
    assert_eq!(
        statements,
        vec![PlannedStatement {
            sql: "INSERT INTO \"public\".\"orders\" DEFAULT VALUES".to_string(),
            expected_rows: None,
        }]
    );
}

#[test]
fn insert_then_edit_yields_a_single_insert() {
    let mut changes = orders_changes();
    let id = changes.add_insert_row().expect("insert should apply");
    changes
        .set_cell(CellTarget::Inserted(id), "order_no", value("first"))
        .expect("edit should apply");
    changes
        .set_cell(CellTarget::Inserted(id), "order_no", value("second"))
        .expect("edit should apply");
    assert_eq!(changes.change_count(), 1);
    assert_eq!(
        sql_of(&changes),
        vec!["INSERT INTO \"public\".\"orders\" (\"order_no\") VALUES ('second')"]
    );
}

#[test]
fn insert_ids_stay_stable_after_an_earlier_row_is_removed() {
    let mut changes = orders_changes();
    let first = changes.add_insert_row().expect("insert should apply");
    let second = changes.add_insert_row().expect("insert should apply");
    changes.remove_insert_row(first).expect("row should exist");
    changes
        .set_cell(CellTarget::Inserted(second), "order_no", value("kept"))
        .expect("edit should apply");
    assert_eq!(
        sql_of(&changes),
        vec!["INSERT INTO \"public\".\"orders\" (\"order_no\") VALUES ('kept')"]
    );
}

#[test]
fn removed_insert_id_is_rejected() {
    let mut changes = orders_changes();
    let id = changes.add_insert_row().expect("insert should apply");
    changes.remove_insert_row(id).expect("row should exist");
    assert_eq!(
        changes.remove_insert_row(id),
        Err(DataEditError::InsertRowNotFound { id })
    );
    assert_eq!(
        changes.set_cell(CellTarget::Inserted(id), "order_no", value("x")),
        Err(DataEditError::InsertRowNotFound { id })
    );
}

#[test]
fn clearing_the_last_cell_removes_the_row_update() {
    let mut changes = one_update(key(1, "x"), "amount", value("1"));
    changes
        .clear_cell(CellTarget::Existing(key(1, "x")), "amount")
        .expect("clear should apply");
    assert!(changes.is_empty());
}

#[test]
fn clearing_a_target_without_pending_changes_is_an_error() {
    let mut changes = orders_changes();
    assert_eq!(
        changes.clear_cell(CellTarget::Existing(key(1, "x")), "amount"),
        Err(DataEditError::RowNotPending)
    );
    let id = InsertRowId(9);
    assert_eq!(
        changes.clear_cell(CellTarget::Inserted(id), "amount"),
        Err(DataEditError::InsertRowNotFound { id })
    );
}

#[test]
fn set_cell_on_same_column_replaces_the_previous_edit() {
    let mut changes = one_update(key(1, "x"), "amount", value("1"));
    changes
        .set_cell(CellTarget::Existing(key(1, "x")), "amount", CellEdit::Null)
        .expect("edit should apply");
    assert_eq!(changes.change_count(), 1);
    assert_eq!(
        sql_of(&changes),
        vec![
            "UPDATE \"public\".\"orders\" SET \"amount\" = NULL WHERE \"tenant_id\" = 1 AND \"order_no\" = 'x'"
        ]
    );
}

#[test]
fn edit_for_returns_the_pending_edit() {
    let changes = one_update(key(1, "x"), "amount", value("1"));
    assert_eq!(
        changes.edit_for(&CellTarget::Existing(key(1, "x")), "amount"),
        Some(&value("1"))
    );
    assert_eq!(
        changes.edit_for(&CellTarget::Existing(key(1, "x")), "placed_on"),
        None
    );
}

#[test]
fn change_count_counts_rows() {
    let mut changes = one_update(key(1, "x"), "amount", value("1"));
    changes
        .set_cell(
            CellTarget::Existing(key(1, "x")),
            "placed_on",
            value("2026-01-01"),
        )
        .expect("edit should apply");
    changes
        .mark_delete(key(2, "y"))
        .expect("delete should apply");
    changes.add_insert_row().expect("insert should apply");
    assert_eq!(changes.change_count(), 3);
}

#[test]
fn no_changes_is_an_error() {
    let result = generate_statements(&table(), &orders_changes());
    assert_eq!(result, Err(DataEditError::NoChanges));
}

#[test]
fn table_without_primary_key_cannot_take_any_edit() {
    let mut changes = PendingChanges::new(orders_columns(), Vec::new());
    assert_eq!(
        changes.set_cell(CellTarget::Existing(key(1, "x")), "amount", value("1")),
        Err(DataEditError::NoPrimaryKey)
    );
    assert_eq!(changes.add_insert_row(), Err(DataEditError::NoPrimaryKey));
    assert_eq!(
        changes.mark_delete(RowKey(vec![CellValue::Integer(1)])),
        Err(DataEditError::NoPrimaryKey)
    );
}

#[test]
fn unknown_column_is_an_error() {
    let mut changes = orders_changes();
    assert_eq!(
        changes.set_cell(CellTarget::Existing(key(1, "x")), "missing", value("1")),
        Err(DataEditError::UnknownColumn {
            column: "missing".to_string()
        })
    );
}

#[test]
fn primary_key_column_cannot_be_edited_on_an_existing_row() {
    let mut changes = orders_changes();
    assert_eq!(
        changes.set_cell(CellTarget::Existing(key(1, "x")), "tenant_id", value("2")),
        Err(DataEditError::PrimaryKeyColumn)
    );
}

#[test]
fn primary_key_column_can_be_set_on_an_insert_row() {
    let mut changes = orders_changes();
    let id = changes.add_insert_row().expect("insert should apply");
    changes
        .set_cell(CellTarget::Inserted(id), "tenant_id", value("5"))
        .expect("edit should apply");
    assert_eq!(
        sql_of(&changes),
        vec!["INSERT INTO \"public\".\"orders\" (\"tenant_id\") VALUES ('5')"]
    );
}

#[test]
fn generated_column_cannot_be_edited_or_inserted() {
    let mut columns = orders_columns();
    columns.push(EditableColumn {
        generated: true,
        ..column("total", "numeric")
    });
    let mut changes = PendingChanges::new(columns, primary_key_columns());
    assert_eq!(
        changes.set_cell(CellTarget::Existing(key(1, "x")), "total", value("1")),
        Err(DataEditError::GeneratedColumn {
            column: "total".to_string()
        })
    );
    let id = changes.add_insert_row().expect("insert should apply");
    assert_eq!(
        changes
            .set_cell(CellTarget::Inserted(id), "total", value("1"))
            .unwrap_err()
            .to_string(),
        "column 'total' is generated and cannot be edited"
    );
}

#[test]
fn null_primary_key_value_is_rejected_when_the_edit_is_made() {
    let mut changes = orders_changes();
    assert_eq!(
        changes.set_cell(
            CellTarget::Existing(RowKey(vec![
                CellValue::Null,
                CellValue::Text("x".to_string())
            ])),
            "amount",
            value("1"),
        ),
        Err(DataEditError::NullPrimaryKey {
            column: "tenant_id".to_string()
        })
    );
}

#[test]
fn key_with_wrong_arity_is_rejected_when_the_edit_is_made() {
    let mut changes = orders_changes();
    assert_eq!(
        changes.set_cell(
            CellTarget::Existing(RowKey(vec![CellValue::Integer(1)])),
            "amount",
            value("1")
        ),
        Err(DataEditError::KeyLengthMismatch {
            expected: 2,
            actual: 1
        })
    );
}

#[test]
fn array_and_bytes_key_values_render_as_text_literals() {
    let mut columns = orders_columns();
    columns.push(column("ids", "integer[]"));
    columns.push(column("blob", "bytea"));
    let primary_key = vec!["ids".to_string(), "blob".to_string()];
    let changes = {
        let mut changes = PendingChanges::new(columns, primary_key);
        changes
            .set_cell(
                CellTarget::Existing(RowKey(vec![
                    CellValue::Array(vec![CellValue::Integer(1), CellValue::Null]),
                    CellValue::Bytes(vec![0x0a, 0xff]),
                ])),
                "status",
                value("1"),
            )
            .expect("edit should apply");
        changes
    };
    let statements = generate_statements(&table(), &changes).expect("statements should generate");
    assert!(
        statements[0]
            .sql
            .ends_with("WHERE \"ids\" = '{\"1\",NULL}' AND \"blob\" = E'\\\\x0aff'"),
        "{}",
        statements[0].sql
    );
}

#[test]
fn float_key_values_render_numbers_and_infinities() {
    let columns = vec![column("amount", "numeric"), column("note", "text")];
    let cases = [
        (1.5, "1.5"),
        (f64::INFINITY, "'Infinity'"),
        (f64::NEG_INFINITY, "'-Infinity'"),
    ];
    for (number, expected) in cases {
        let mut changes = PendingChanges::new(columns.clone(), vec!["amount".to_string()]);
        changes
            .set_cell(
                CellTarget::Existing(RowKey(vec![CellValue::Float(number)])),
                "note",
                value("1"),
            )
            .expect("edit should apply");
        let statements =
            generate_statements(&table(), &changes).expect("statements should generate");
        assert!(
            statements[0]
                .sql
                .ends_with(&format!("WHERE \"amount\" = {expected}")),
            "{}",
            statements[0].sql
        );
    }
}

#[test]
fn nan_primary_keys_are_rejected_at_every_entry_point() {
    let columns = vec![column("amount", "numeric"), column("note", "text")];
    let nan_key = RowKey(vec![CellValue::Float(f64::NAN)]);
    let nested_nan_key = RowKey(vec![CellValue::Array(vec![CellValue::Float(f64::NAN)])]);
    for key_value in [nan_key, nested_nan_key] {
        let mut changes = PendingChanges::new(columns.clone(), vec!["amount".to_string()]);
        assert_eq!(
            changes.set_cell(CellTarget::Existing(key_value.clone()), "note", value("1")),
            Err(DataEditError::NanPrimaryKey)
        );
        assert_eq!(
            changes.clear_cell(CellTarget::Existing(key_value.clone()), "note"),
            Err(DataEditError::NanPrimaryKey)
        );
        assert_eq!(
            changes.mark_delete(key_value.clone()),
            Err(DataEditError::NanPrimaryKey)
        );
        assert_eq!(
            changes.unmark_delete(&key_value),
            Err(DataEditError::NanPrimaryKey)
        );
        assert!(changes.is_empty());
    }
}

#[test]
fn nan_primary_key_message_is_user_facing() {
    assert_eq!(
        DataEditError::NanPrimaryKey.to_string(),
        "rows whose primary key contains NaN cannot be edited"
    );
}

#[test]
fn primary_key_column_message_starts_lowercase_like_the_other_messages() {
    assert_eq!(
        DataEditError::PrimaryKeyColumn.to_string(),
        "primary key columns cannot be edited"
    );
}

#[test]
fn infinite_primary_keys_match_themselves_across_edits() {
    let columns = vec![column("amount", "numeric"), column("note", "text")];
    let infinite_key = RowKey(vec![CellValue::Float(f64::INFINITY)]);
    let mut changes = PendingChanges::new(columns, vec!["amount".to_string()]);
    changes
        .set_cell(
            CellTarget::Existing(infinite_key.clone()),
            "note",
            value("a"),
        )
        .expect("edit should apply");
    changes
        .set_cell(
            CellTarget::Existing(infinite_key.clone()),
            "note",
            value("b"),
        )
        .expect("edit should apply");
    assert_eq!(changes.change_count(), 1);
    changes
        .mark_delete(infinite_key.clone())
        .expect("delete should apply");
    assert_eq!(
        changes.set_cell(
            CellTarget::Existing(infinite_key.clone()),
            "note",
            value("c")
        ),
        Err(DataEditError::RowDeleted)
    );
    changes
        .unmark_delete(&infinite_key)
        .expect("unmark should apply");
    assert!(changes.is_empty());
}

#[test]
fn boolean_and_numeric_key_values_use_their_literal_forms() {
    let columns = vec![
        column("active", "boolean"),
        column("code", "numeric"),
        column("note", "text"),
    ];
    let mut changes = PendingChanges::new(columns, vec!["active".to_string(), "code".to_string()]);
    changes
        .set_cell(
            CellTarget::Existing(RowKey(vec![
                CellValue::Boolean(true),
                CellValue::Numeric("12.50".to_string()),
            ])),
            "note",
            value("x"),
        )
        .expect("edit should apply");
    let statements = generate_statements(&table(), &changes).expect("statements should generate");
    assert!(
        statements[0]
            .sql
            .ends_with("WHERE \"active\" = true AND \"code\" = '12.50'"),
        "{}",
        statements[0].sql
    );
}

#[test]
fn unsupported_key_value_is_rejected() {
    let mut changes = orders_changes();
    assert_eq!(
        changes.set_cell(
            CellTarget::Existing(RowKey(vec![
                CellValue::Unsupported {
                    type_name: "money".to_string(),
                },
                CellValue::Text("x".to_string()),
            ])),
            "amount",
            value("1"),
        ),
        Err(DataEditError::UnsupportedKeyValue {
            type_name: "money".to_string()
        })
    );
}

#[test]
fn row_key_equality_compares_values() {
    assert_eq!(key(1, "x"), key(1, "x"));
    assert_ne!(key(1, "x"), key(2, "x"));
}
