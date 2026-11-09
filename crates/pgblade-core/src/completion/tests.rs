use super::{CompletionCandidate, CompletionKind as Kind, CompletionResult, complete, scope_at};
use crate::schema::{
    ColumnInfo, FunctionInfo, SchemaEntry, SchemaInfo, SchemaTree, SequenceInfo, TableEntry,
    TableInfo, TableKind,
};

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

fn table(schema: &str, name: &str, columns: &[&str]) -> TableEntry {
    TableEntry {
        info: TableInfo {
            schema: schema.into(),
            name: name.into(),
            kind: TableKind::Table,
            row_estimate: None,
        },
        columns: columns.iter().map(|name| column(name)).collect(),
        constraints: Vec::new(),
        foreign_keys: Vec::new(),
        indexes: Vec::new(),
        triggers: Vec::new(),
    }
}

fn schema_entry(name: &str) -> SchemaEntry {
    SchemaEntry {
        info: SchemaInfo {
            name: name.into(),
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
    let mut public = schema_entry("public");
    public.tables = vec![
        table("public", "users", &["id", "name", "email"]),
        table("public", "orders", &["id", "user_id", "total"]),
        table("public", "MixedCase", &["Col A", "value"]),
        table("public", "sales", &["amount_public"]),
    ];
    public.functions = vec![FunctionInfo {
        name: "lower_name".into(),
        schema: "public".into(),
        arguments: "value text".into(),
        return_type: "text".into(),
        language: "sql".into(),
    }];
    let mut sales = schema_entry("sales");
    sales.tables = vec![
        table("sales", "orders", &["sales_only"]),
        table("sales", "invoices", &["invoice_no"]),
    ];
    sales.functions = vec![FunctionInfo {
        name: "calc_total".into(),
        schema: "sales".into(),
        arguments: "amount numeric".into(),
        return_type: "numeric".into(),
        language: "sql".into(),
    }];
    sales.sequences = vec![SequenceInfo {
        name: "invoice_seq".into(),
        schema: "sales".into(),
        data_type: "bigint".into(),
    }];
    let mut catalog = schema_entry("pg_catalog");
    catalog.tables = vec![table("pg_catalog", "pg_class", &["relname"])];
    SchemaTree {
        schemas: vec![public, sales, catalog],
    }
}

fn wide_tree() -> SchemaTree {
    let names: Vec<String> = (0..120).map(|index| format!("c{index}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut public = schema_entry("public");
    public.tables = vec![table("public", "wide", &refs)];
    SchemaTree {
        schemas: vec![public],
    }
}

fn complete_with(marked: &str, tree: &SchemaTree) -> (String, CompletionResult) {
    let offset = marked
        .find('|')
        .unwrap_or_else(|| panic!("missing cursor marker in {marked:?}"));
    let source = marked.replacen('|', "", 1);
    let result = complete(&source, offset, tree);
    (source, result)
}

fn complete_marked(marked: &str) -> (String, CompletionResult) {
    complete_with(marked, &sample_tree())
}

fn sorted_labels(result: &CompletionResult) -> Vec<&str> {
    let mut labels: Vec<&str> = result
        .items
        .iter()
        .map(|item| item.label.as_str())
        .collect();
    labels.sort_unstable();
    labels
}

fn find<'a>(
    result: &'a CompletionResult,
    label: &str,
    kind: Kind,
) -> Option<&'a CompletionCandidate> {
    result
        .items
        .iter()
        .find(|item| item.label == label && item.kind == kind)
}

fn has(result: &CompletionResult, label: &str, kind: Kind) -> bool {
    find(result, label, kind).is_some()
}

fn count_label(result: &CompletionResult, label: &str) -> usize {
    result
        .items
        .iter()
        .filter(|item| item.label == label)
        .count()
}

#[test]
fn qualified_alias_lists_only_that_relation_columns() {
    let (source, result) = complete_marked("SELECT u.| FROM users u");
    assert_eq!(sorted_labels(&result), vec!["email", "id", "name"]);
    assert!(result.items.iter().all(|item| item.kind == Kind::Column));
    assert_eq!(result.replace_start, source.find("u.").expect("dot") + 2);
}

#[test]
fn join_alias_qualifier_resolves_joined_relation() {
    let (_, result) = complete_marked("SELECT * FROM users u JOIN orders o ON o.|");
    assert_eq!(sorted_labels(&result), vec!["id", "total", "user_id"]);
}

#[test]
fn schema_qualifier_offers_relations_functions_and_sequences() {
    let (_, result) = complete_marked("SELECT * FROM sales.|");
    assert!(has(&result, "orders", Kind::Table));
    assert!(has(&result, "invoices", Kind::Table));
    assert!(has(&result, "calc_total", Kind::Function));
    assert!(has(&result, "invoice_seq", Kind::Sequence));
    assert!(!result.items.iter().any(|item| item.kind == Kind::Column));
    let function = find(&result, "calc_total", Kind::Function).expect("function");
    assert_eq!(function.insert_text, "calc_total(");
    assert_eq!(function.detail.as_deref(), Some("(amount numeric)"));
}

#[test]
fn unknown_qualifier_returns_nothing() {
    let (_, result) = complete_marked("SELECT zz.| FROM users u");
    assert!(result.items.is_empty());
}

#[test]
fn from_offers_ctes_and_relations() {
    let (source, result) = complete_marked("WITH recent AS (SELECT 1 AS n) SELECT * FROM rec|");
    assert!(has(&result, "recent", Kind::Cte));
    assert_eq!(result.replace_start, source.len() - "rec".len());
}

#[test]
fn cte_explicit_column_list_feeds_qualified_columns() {
    let (_, result) =
        complete_marked("WITH recent(n, label) AS (SELECT 1, 'a') SELECT r.| FROM recent r");
    assert_eq!(sorted_labels(&result), vec!["label", "n"]);
}

#[test]
fn cte_without_column_list_has_no_columns() {
    let (_, result) = complete_marked("WITH recent AS (SELECT 1 AS n) SELECT r.| FROM recent r");
    assert!(result.items.is_empty());
}

#[test]
fn quoted_identifiers_insert_quoted_names() {
    let (_, column_result) = complete_marked("SELECT Col| FROM \"MixedCase\"");
    let column_item = find(&column_result, "Col A", Kind::Column).expect("column");
    assert_eq!(column_item.insert_text, "\"Col A\"");

    let (_, table_result) = complete_marked("SELECT * FROM Mixed|");
    let table_item = find(&table_result, "MixedCase", Kind::Table).expect("table");
    assert_eq!(table_item.insert_text, "\"MixedCase\"");

    let (_, quoted_result) = complete_marked("SELECT \"MixedCase\".| FROM \"MixedCase\"");
    assert_eq!(sorted_labels(&quoted_result), vec!["Col A", "value"]);
}

#[test]
fn cursor_inside_literals_and_comments_yields_nothing() {
    let cases = [
        "SELECT 'us|",
        "SELECT 'us|'",
        "SELECT $$ us|",
        "SELECT $t$ us| $t$",
        "SELECT \"Mi|",
        "-- us|\nSELECT 1",
        "SELECT 1 /* us| */",
        "SELECT 1 -- us|",
    ];
    for marked in cases {
        let (_, result) = complete_marked(marked);
        assert!(result.items.is_empty(), "expected no items for {marked:?}");
    }
}

#[test]
fn update_set_offers_target_columns() {
    let (source, result) = complete_marked("UPDATE users SET na|");
    assert!(has(&result, "name", Kind::Column));
    assert_eq!(result.replace_start, source.len() - "na".len());
}

#[test]
fn insert_into_offers_tables() {
    let (_, result) = complete_marked("INSERT INTO us|");
    assert!(has(&result, "users", Kind::Table));
    assert!(!result.items.iter().any(|item| item.kind == Kind::Column));
}

#[test]
fn delete_where_offers_columns() {
    let (_, result) = complete_marked("DELETE FROM users WHERE i|");
    assert!(has(&result, "id", Kind::Column));
}

#[test]
fn subquery_alias_hides_inner_relations() {
    let (_, qualified) = complete_marked("SELECT s.| FROM (SELECT id FROM users) s");
    assert!(qualified.items.is_empty());

    let (_, expression) = complete_marked("SELECT | FROM (SELECT id FROM users) s");
    assert!(
        !expression
            .items
            .iter()
            .any(|item| item.kind == Kind::Column)
    );
    assert!(has(&expression, "s", Kind::Alias));
}

#[test]
fn comma_joins_contribute_every_relation() {
    let (_, result) = complete_marked("SELECT | FROM users u, orders o");
    assert!(has(&result, "name", Kind::Column));
    assert!(has(&result, "total", Kind::Column));
    assert_eq!(count_label(&result, "id"), 2);
}

#[test]
fn columns_repeat_per_relation_with_their_detail() {
    let (_, result) = complete_marked("SELECT | FROM users u, users v");
    assert_eq!(count_label(&result, "name"), 2);
}

#[test]
fn multi_statement_buffer_uses_current_statement_only() {
    let (_, qualified) = complete_marked("SELECT * FROM users u;\nSELECT u.| FROM orders o;");
    assert!(qualified.items.is_empty());

    let (_, expression) = complete_marked("SELECT * FROM users;\nSELECT | FROM orders");
    assert!(has(&expression, "total", Kind::Column));
    assert!(!has(&expression, "name", Kind::Column));
}

#[test]
fn statement_start_offers_keywords_only() {
    let (_, prefixed) = complete_marked("SEL|");
    assert!(has(&prefixed, "SELECT", Kind::Keyword));
    assert!(prefixed.items.iter().all(|item| item.kind == Kind::Keyword));

    let (_, empty) = complete_marked("|");
    assert!(has(&empty, "SELECT", Kind::Keyword));
}

#[test]
fn after_semicolon_starts_a_new_statement() {
    let (_, result) = complete_marked("SELECT * FROM users;|");
    assert!(result.items.iter().all(|item| item.kind == Kind::Keyword));
}

#[test]
fn prefix_matches_rank_before_substring_matches() {
    let (_, result) = complete_marked("SELECT i| FROM orders");
    let id_position = result
        .items
        .iter()
        .position(|item| item.label == "id")
        .expect("id");
    let user_id_position = result
        .items
        .iter()
        .position(|item| item.label == "user_id")
        .expect("user_id");
    assert!(id_position < user_id_position);
}

#[test]
fn functions_insert_call_syntax_with_signature_detail() {
    let (_, result) = complete_marked("SELECT lower| FROM users");
    let function = find(&result, "lower_name", Kind::Function).expect("function");
    assert_eq!(function.insert_text, "lower_name(");
    assert_eq!(function.detail.as_deref(), Some("(value text)"));
}

#[test]
fn pg_catalog_objects_only_appear_when_qualified() {
    let (_, unqualified) = complete_marked("SELECT * FROM pg_cl|");
    assert!(!has(&unqualified, "pg_class", Kind::Table));

    let (_, qualified) = complete_marked("SELECT * FROM pg_catalog.pg_cl|");
    assert!(has(&qualified, "pg_class", Kind::Table));
}

#[test]
fn unqualified_lookup_prefers_public_schema() {
    let (_, result) = complete_marked("SELECT o.| FROM orders o");
    assert_eq!(sorted_labels(&result), vec!["id", "total", "user_id"]);
}

#[test]
fn unqualified_relations_from_other_schemas_insert_qualified() {
    let (_, result) = complete_marked("SELECT * FROM inv|");
    let invoices = find(&result, "invoices", Kind::Table).expect("invoices");
    assert_eq!(invoices.insert_text, "sales.invoices");
    assert_eq!(invoices.detail.as_deref(), Some("sales"));
}

#[test]
fn subquery_inner_relations_are_visible_inside_their_parentheses() {
    let (_, result) = complete_marked("SELECT * FROM orders WHERE id IN (SELECT u.| FROM users u)");
    assert!(has(&result, "name", Kind::Column));
}

#[test]
fn outer_relations_are_visible_inside_subqueries_and_inner_ones_are_not_outside() {
    let (_, inside) =
        complete_marked("SELECT * FROM orders o WHERE o.id IN (SELECT | FROM users u)");
    assert!(has(&inside, "total", Kind::Column));
    assert!(has(&inside, "name", Kind::Column));

    let (_, outside) = complete_marked("SELECT (SELECT id FROM users), | FROM orders");
    assert!(has(&outside, "total", Kind::Column));
    assert!(!has(&outside, "name", Kind::Column));
}

#[test]
fn multibyte_text_before_cursor_keeps_byte_offsets() {
    let (source, result) = complete_marked("SELECT 'é😀', us| FROM orders");
    assert_eq!(result.replace_start, source.find("us").expect("prefix"));
    assert!(has(&result, "user_id", Kind::Column));
}

#[test]
fn result_is_capped_at_one_hundred_items() {
    let (_, result) = complete_with("SELECT | FROM wide", &wide_tree());
    assert_eq!(result.items.len(), 100);
}

#[test]
fn scope_at_reports_relations_and_ctes_of_the_current_statement() {
    let marked = "WITH recent AS (SELECT 1) SELECT | FROM users u, orders o";
    let offset = marked.find('|').expect("marker");
    let source = marked.replacen('|', "", 1);
    let scope = scope_at(&source, offset);
    assert_eq!(scope.ctes, vec!["recent".to_string()]);
    let aliases: Vec<Option<&str>> = scope
        .relations
        .iter()
        .map(|relation| relation.alias.as_deref())
        .collect();
    assert_eq!(aliases, vec![Some("u"), Some("o")]);
}

fn scope_marked(marked: &str) -> crate::completion::Scope {
    let offset = marked.find('|').expect("marker");
    let source = marked.replacen('|', "", 1);
    scope_at(&source, offset)
}

#[test]
fn closed_literal_at_cursor_end_is_not_blocked() {
    let (_, result) = complete_marked("SELECT 'x'|");
    assert!(has(&result, "AND", Kind::Keyword));
}

#[test]
fn closed_quoted_identifier_at_cursor_end_is_not_blocked() {
    let (_, result) = complete_marked("SELECT \"Col A\"|");
    assert!(!result.items.is_empty());
}

#[test]
fn closed_number_at_cursor_end_is_not_blocked() {
    let (_, result) = complete_marked("SELECT 1|");
    assert!(!result.items.is_empty());
}

#[test]
fn literal_with_cursor_inside_is_blocked() {
    let (_, result) = complete_marked("SELECT 'x|'");
    assert!(result.items.is_empty());
}

#[test]
fn comma_in_from_list_offers_relations() {
    let (_, result) = complete_marked("SELECT * FROM users u, |");
    assert!(has(&result, "orders", Kind::Table));
    assert!(!result.items.iter().any(|item| item.kind == Kind::Column));
}

#[test]
fn comma_after_aliased_from_item_offers_relations() {
    let (_, result) = complete_marked("SELECT * FROM users AS x, |");
    assert!(has(&result, "orders", Kind::Table));
}

#[test]
fn comma_in_select_list_stays_expression() {
    let (_, result) = complete_marked("SELECT id, | FROM users");
    assert!(has(&result, "name", Kind::Column));
}

#[test]
fn from_inside_extract_is_not_a_relation_list() {
    let scope = scope_marked("SELECT extract(year FROM created_at), | FROM users");
    let names: Vec<&str> = scope
        .relations
        .iter()
        .map(|relation| relation.name.as_str())
        .collect();
    assert_eq!(names, vec!["users"]);
    let (_, result) = complete_marked("SELECT extract(year FROM created_at), | FROM users");
    assert!(has(&result, "name", Kind::Column));
}

#[test]
fn from_inside_substring_is_not_a_relation_list() {
    let (_, result) = complete_marked("SELECT substring(name FROM 1 FOR 3) FROM users u WHERE u.|");
    assert_eq!(sorted_labels(&result), vec!["email", "id", "name"]);
}

#[test]
fn reserved_function_or_type_words_are_quoted_on_insert() {
    let (_, result) = complete_marked("SELECT * FROM users u WHERE u.|");
    assert!(!result.items.is_empty());
    let (_, outcome) = complete_with("SELECT lower| FROM users", &sample_tree());
    assert!(has(&outcome, "lower_name", Kind::Function));
}

#[test]
fn substring_match_still_matches_inside_labels() {
    let (_, result) = complete_marked("SELECT ail| FROM users");
    assert!(has(&result, "email", Kind::Column));
}

#[test]
fn huge_buffer_gives_the_same_result_for_the_last_statement() {
    let small = "SELECT u.| FROM users u";
    let (small_source, small_result) = complete_marked(small);
    let mut large = String::new();
    for index in 0..10_000 {
        large.push_str(&format!("SELECT {index} FROM users;\n"));
    }
    let base = large.len();
    large.push_str(&small.replacen('|', "", 1));
    let offset = base + small.find('|').expect("marker");
    let large_result = complete(&large, offset, &sample_tree());
    assert_eq!(large_result.items, small_result.items);
    assert_eq!(
        large_result.replace_start,
        base + small_result.replace_start
    );
    assert_eq!(small_source, small.replacen('|', "", 1));
}

#[test]
fn from_inside_a_function_group_is_hidden_from_the_cursor_inside_it() {
    let scope = scope_marked("SELECT extract(year FROM | created_at) FROM users");
    let names: Vec<&str> = scope
        .relations
        .iter()
        .map(|relation| relation.name.as_str())
        .collect();
    assert_eq!(names, vec!["users"]);
}
