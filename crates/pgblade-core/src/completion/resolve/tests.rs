use super::{Resolution, resolve_object_at};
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

fn relation(schema: &str, name: &str, kind: TableKind, columns: &[&str]) -> TableEntry {
    TableEntry {
        info: TableInfo {
            schema: schema.into(),
            name: name.into(),
            kind,
            row_estimate: None,
        },
        columns: columns.iter().map(|name| column(name)).collect(),
        constraints: Vec::new(),
        foreign_keys: Vec::new(),
        indexes: Vec::new(),
        triggers: Vec::new(),
    }
}

fn function(schema: &str, name: &str, arguments: &str) -> FunctionInfo {
    FunctionInfo {
        name: name.into(),
        schema: schema.into(),
        arguments: arguments.into(),
        return_type: "integer".into(),
        language: "sql".into(),
    }
}

fn empty_schema(name: &str) -> SchemaEntry {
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

fn tree() -> SchemaTree {
    let mut public = empty_schema("public");
    public.tables = vec![
        relation(
            "public",
            "users",
            TableKind::Table,
            &["id", "name", "email"],
        ),
        relation(
            "public",
            "orders",
            TableKind::Table,
            &["id", "user_id", "total"],
        ),
        relation("public", "MixedCase", TableKind::Table, &["Col A", "value"]),
    ];
    public.views = vec![relation("public", "active_users", TableKind::View, &["id"])];
    public.materialized_views = vec![relation(
        "public",
        "daily",
        TableKind::MaterializedView,
        &["day"],
    )];
    public.functions = vec![
        function("public", "single", "integer"),
        function("public", "overloaded", "integer"),
        function("public", "overloaded", "text"),
    ];
    public
        .tables
        .push(relation("public", "édit", TableKind::Table, &["id"]));
    public.sequences = vec![SequenceInfo {
        name: "orders_id_seq".into(),
        schema: "public".into(),
        data_type: "bigint".into(),
    }];
    let mut sales = empty_schema("sales");
    sales.tables = vec![relation(
        "sales",
        "orders",
        TableKind::Table,
        &["id", "amount"],
    )];
    SchemaTree {
        schemas: vec![public, sales],
    }
}

/// Resolves the source with the cursor at the single `|` marker.
fn at(marked: &str) -> Resolution {
    let offset = marked.find('|').expect("test source needs a cursor marker");
    let source = marked.replacen('|', "", 1);
    resolve_object_at(&source, offset, &tree())
}

fn table(schema: &str, name: &str) -> Resolution {
    Resolution::Table {
        schema: schema.into(),
        name: name.into(),
    }
}

#[test]
fn alias_resolves_to_the_relation_it_names() {
    assert_eq!(
        at("SELECT o.to|tal FROM orders o"),
        table("public", "orders")
    );
}

#[test]
fn schema_qualified_name_resolves_inside_that_schema() {
    assert_eq!(at("SELECT * FROM sales.or|ders"), table("sales", "orders"));
}

#[test]
fn quoted_identifier_resolves_to_its_exact_name() {
    assert_eq!(
        at("SELECT * FROM \"Mixed|Case\""),
        table("public", "MixedCase")
    );
}

#[test]
fn unquoted_name_folds_to_lowercase() {
    assert_eq!(at("SELECT * FROM USERS|"), table("public", "users"));
}

#[test]
fn column_resolves_to_the_only_in_scope_relation_that_has_it() {
    assert_eq!(
        at("SELECT val|ue FROM \"MixedCase\""),
        table("public", "MixedCase")
    );
}

#[test]
fn qualified_column_resolves_through_its_alias() {
    assert_eq!(at("SELECT u.em|ail FROM users u"), table("public", "users"));
}

#[test]
fn column_found_in_several_relations_is_ambiguous() {
    assert_eq!(
        at("SELECT i|d FROM users, orders"),
        Resolution::AmbiguousColumn("id".into())
    );
}

#[test]
fn cte_reference_is_reported_as_a_cte() {
    let resolution = at("WITH recent AS (SELECT 1 AS x) SELECT * FROM rec|ent");
    assert_eq!(resolution, Resolution::Cte("recent".into()));
    assert_eq!(
        resolution.message().as_deref(),
        Some("recent is a CTE defined in this statement")
    );
}

#[test]
fn unknown_name_is_not_found_with_a_message() {
    let resolution = at("SELECT * FROM no|pe");
    assert_eq!(resolution, Resolution::NotFound("nope".into()));
    assert_eq!(
        resolution.message().as_deref(),
        Some("No database object named nope")
    );
}

#[test]
fn view_resolves_to_a_view() {
    assert_eq!(
        at("SELECT * FROM active_u|sers"),
        Resolution::View {
            schema: "public".into(),
            name: "active_users".into(),
        }
    );
}

#[test]
fn materialized_view_resolves_to_a_materialized_view() {
    assert_eq!(
        at("SELECT * FROM dai|ly"),
        Resolution::MaterializedView {
            schema: "public".into(),
            name: "daily".into(),
        }
    );
}

#[test]
fn single_overload_resolves_to_its_identity_arguments() {
    assert_eq!(
        at("SELECT sing|le(1)"),
        Resolution::Function {
            schema: "public".into(),
            name: "single".into(),
            identity_arguments: "integer".into(),
        }
    );
}

#[test]
fn overloaded_function_asks_for_the_object_search() {
    let resolution = at("SELECT overl|oaded(1)");
    assert_eq!(
        resolution,
        Resolution::OverloadedFunction("overloaded".into())
    );
    assert_eq!(
        resolution.message().as_deref(),
        Some("Several overloads of overloaded — use Search Database Objects")
    );
}

#[test]
fn sequence_resolves_to_a_sequence() {
    assert_eq!(
        at("SELECT orders_id_s|eq"),
        Resolution::Sequence {
            schema: "public".into(),
            name: "orders_id_seq".into(),
        }
    );
}

#[test]
fn unqualified_name_prefers_the_public_schema() {
    assert_eq!(at("SELECT * FROM ord|ers"), table("public", "orders"));
}

#[test]
fn cursor_between_tokens_has_no_identifier() {
    assert_eq!(at("SELECT 1 |"), Resolution::NoIdentifier);
    assert_eq!(
        Resolution::NoIdentifier.message().as_deref(),
        Some("No database object under the cursor")
    );
}

#[test]
fn comments_and_string_literals_are_not_identifiers() {
    assert_eq!(at("-- users|\nSELECT 1"), Resolution::NoIdentifier);
    assert_eq!(at("SELECT 'ord|ers'"), Resolution::NoIdentifier);
}

#[test]
fn name_after_a_call_is_not_joined_to_the_call() {
    assert_eq!(at("SELECT single(1).|x"), Resolution::NotFound("x".into()));
}

#[test]
fn unquoted_name_folds_only_ascii_letters() {
    assert_eq!(
        at("SELECT * FROM Édit|"),
        Resolution::NotFound("Édit".into())
    );
}

#[test]
fn qualified_column_missing_from_a_known_relation_is_reported() {
    let resolution = at("SELECT u.nam|e_x FROM users u");
    assert_eq!(
        resolution,
        Resolution::UnknownColumn {
            relation: "users".into(),
            column: "name_x".into(),
        }
    );
    assert_eq!(
        resolution.message().as_deref(),
        Some("No column name_x in users")
    );
}

#[test]
fn qualified_column_of_a_cte_without_known_columns_opens_the_cte() {
    assert_eq!(
        at("WITH c AS (SELECT 1) SELECT c.x| FROM c"),
        Resolution::Cte("c".into())
    );
}
