use pgblade_core::schema::{ConstraintKind, TableKind};
use pgblade_postgres::introspection::{
    ColumnRow, ConstraintRow, Identity, IndexRow, PartitionRole, PartitionRow, TableStructureRows,
    TriggerRow,
};

const COLUMN_HEADERS: &[&str] = &[
    "Column",
    "Type",
    "Nullable",
    "Default",
    "Key",
    "Identity / generated",
    "Comment",
];
const CONSTRAINT_HEADERS: &[&str] = &["Kind", "Name", "Definition"];
const INDEX_HEADERS: &[&str] = &["Name", "Definition", "Unique", "Primary", "Valid", "Size"];
const TRIGGER_HEADERS: &[&str] = &["Name", "Definition", "Enabled"];
const PARTITION_HEADERS: &[&str] = &["Relation", "Bound"];
const NOT_LOADED: &str = "The schema is still loading, so the DDL is not available.";

pub(crate) struct Section {
    pub(crate) title: &'static str,
    pub(crate) body: SectionBody,
}

pub(crate) enum SectionBody {
    Table(TableSection),
    Text(String),
}

pub(crate) struct TableSection {
    pub(crate) headers: &'static [&'static str],
    pub(crate) rows: Vec<Vec<String>>,
    pub(crate) empty_text: &'static str,
}

pub(crate) fn build_sections(
    structure: &TableStructureRows,
    ddl: Option<&str>,
    kind: Option<TableKind>,
) -> Vec<Section> {
    let sections = vec![
        table_section(
            "Columns",
            COLUMN_HEADERS,
            column_rows(&structure.columns),
            "No columns",
        ),
        table_section(
            "Constraints",
            CONSTRAINT_HEADERS,
            constraint_rows(&structure.constraints),
            "No constraints",
        ),
        table_section(
            "Indexes",
            INDEX_HEADERS,
            index_rows(&structure.indexes),
            "No indexes",
        ),
        table_section(
            "Triggers",
            TRIGGER_HEADERS,
            trigger_rows(&structure.triggers),
            "No triggers",
        ),
        table_section(
            "Partitions",
            PARTITION_HEADERS,
            partition_rows(&structure.partitions),
            "Not partitioned",
        ),
        Section {
            title: "DDL",
            body: SectionBody::Text(ddl.unwrap_or(NOT_LOADED).to_string()),
        },
    ];
    sections
        .into_iter()
        .filter(|section| section_applies(section.title, kind))
        .collect()
}

fn section_applies(title: &str, kind: Option<TableKind>) -> bool {
    let Some(kind) = kind else {
        return true;
    };
    match title {
        "Constraints" | "Partitions" => kind == TableKind::Table,
        "Indexes" => matches!(kind, TableKind::Table | TableKind::MaterializedView),
        "Triggers" => matches!(kind, TableKind::Table | TableKind::View),
        _ => true,
    }
}

fn table_section(
    title: &'static str,
    headers: &'static [&'static str],
    rows: Vec<Vec<String>>,
    empty_text: &'static str,
) -> Section {
    Section {
        title,
        body: SectionBody::Table(TableSection {
            headers,
            rows,
            empty_text,
        }),
    }
}

fn column_rows(columns: &[ColumnRow]) -> Vec<Vec<String>> {
    let mut ordered: Vec<&ColumnRow> = columns.iter().collect();
    ordered.sort_by_key(|column| column.ordinal);
    ordered
        .into_iter()
        .map(|column| {
            vec![
                column.name.clone(),
                column.data_type.clone(),
                yes_no(column.nullable, "NULL", "NOT NULL"),
                column.default_value.clone().unwrap_or_default(),
                yes_no(column.is_primary_key, "PK", ""),
                identity_label(column),
                column.comment.clone().unwrap_or_default(),
            ]
        })
        .collect()
}

fn identity_label(column: &ColumnRow) -> String {
    let label = match (column.identity, column.generated) {
        (Some(Identity::Always), _) => "identity, always",
        (Some(Identity::ByDefault), _) => "identity, by default",
        (None, true) => "generated, stored",
        (None, false) => "",
    };
    label.to_string()
}

fn constraint_rows(constraints: &[ConstraintRow]) -> Vec<Vec<String>> {
    let mut ordered: Vec<&ConstraintRow> = constraints.iter().collect();
    ordered.sort_by_key(|constraint| constraint_rank(constraint.kind));
    ordered
        .into_iter()
        .map(|constraint| {
            vec![
                constraint.kind.label().to_string(),
                constraint.name.clone(),
                constraint.definition.clone(),
            ]
        })
        .collect()
}

fn constraint_rank(kind: ConstraintKind) -> u8 {
    match kind {
        ConstraintKind::PrimaryKey => 0,
        ConstraintKind::Unique => 1,
        ConstraintKind::ForeignKey => 2,
        ConstraintKind::Check => 3,
        ConstraintKind::Exclusion => 4,
    }
}

fn index_rows(indexes: &[IndexRow]) -> Vec<Vec<String>> {
    indexes
        .iter()
        .map(|index| {
            vec![
                index.name.clone(),
                index.definition.clone(),
                yes_no(index.is_unique, "yes", "no"),
                yes_no(index.is_primary, "yes", "no"),
                yes_no(index.is_valid, "yes", "INVALID"),
                format_size(index.size_bytes),
            ]
        })
        .collect()
}

fn trigger_rows(triggers: &[TriggerRow]) -> Vec<Vec<String>> {
    triggers
        .iter()
        .map(|trigger| {
            vec![
                trigger.name.clone(),
                trigger.definition.clone(),
                yes_no(trigger.enabled, "yes", "no"),
            ]
        })
        .collect()
}

fn partition_rows(partitions: &[PartitionRow]) -> Vec<Vec<String>> {
    let mut ordered: Vec<&PartitionRow> = partitions.iter().collect();
    ordered.sort_by(|left, right| {
        partition_rank(left.role)
            .cmp(&partition_rank(right.role))
            .then_with(|| left.name.cmp(&right.name))
    });
    ordered
        .into_iter()
        .map(|partition| {
            let relation = format!("{}.{}", partition.schema, partition.name);
            let relation = match partition.role {
                PartitionRole::Parent => format!("partition of {relation}"),
                PartitionRole::Child => relation,
            };
            vec![relation, partition.bound.clone().unwrap_or_default()]
        })
        .collect()
}

fn partition_rank(role: PartitionRole) -> u8 {
    match role {
        PartitionRole::Parent => 0,
        PartitionRole::Child => 1,
    }
}

fn yes_no(flag: bool, when_true: &str, when_false: &str) -> String {
    (if flag { when_true } else { when_false }).to_string()
}

pub(crate) fn format_size(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["kB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut size = bytes as f64 / 1024.0;
    let mut unit = UNITS.first().copied().unwrap_or("kB");
    for next in UNITS.iter().skip(1).copied() {
        if size < 1024.0 {
            break;
        }
        size /= 1024.0;
        unit = next;
    }
    format!("{size:.1} {unit}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(name: &str, ordinal: i32) -> ColumnRow {
        ColumnRow {
            ordinal,
            name: name.to_string(),
            data_type: "text".to_string(),
            nullable: false,
            default_value: None,
            identity: None,
            generated: false,
            comment: None,
            is_primary_key: false,
        }
    }

    fn table_at<'a>(sections: &'a [Section], title: &str) -> &'a TableSection {
        let section = sections
            .iter()
            .find(|section| section.title == title)
            .expect("section should exist");
        match &section.body {
            SectionBody::Table(table) => table,
            SectionBody::Text(_) => panic!("{title} should be a table"),
        }
    }

    fn empty_structure() -> TableStructureRows {
        TableStructureRows::default()
    }

    #[test]
    fn sections_keep_their_titles_in_order() {
        let titles: Vec<&str> = build_sections(&empty_structure(), None, None)
            .iter()
            .map(|section| section.title)
            .collect();
        assert_eq!(
            titles,
            [
                "Columns",
                "Constraints",
                "Indexes",
                "Triggers",
                "Partitions",
                "DDL"
            ]
        );
    }

    #[test]
    fn columns_follow_their_ordinal_and_show_key_and_comment() {
        let mut id = column("id", 1);
        id.is_primary_key = true;
        id.nullable = false;
        let mut note = column("note", 3);
        note.nullable = true;
        note.default_value = Some("'none'::text".to_string());
        note.comment = Some("free text".to_string());
        let mut email = column("email", 2);
        email.data_type = "citext".to_string();
        let structure = TableStructureRows {
            columns: vec![note, id, email],
            ..empty_structure()
        };

        let sections = build_sections(&structure, None, None);
        let rows = &table_at(&sections, "Columns").rows;

        let names: Vec<&str> = rows.iter().map(|row| row[0].as_str()).collect();
        assert_eq!(names, ["id", "email", "note"]);
        assert_eq!(rows[0][2], "NOT NULL");
        assert_eq!(rows[0][4], "PK");
        assert_eq!(rows[1][1], "citext");
        assert_eq!(rows[2][2], "NULL");
        assert_eq!(rows[2][3], "'none'::text");
        assert_eq!(rows[2][6], "free text");
    }

    #[test]
    fn identity_and_generated_columns_are_labelled() {
        let mut always = column("id", 1);
        always.identity = Some(Identity::Always);
        let mut by_default = column("seq", 2);
        by_default.identity = Some(Identity::ByDefault);
        let mut total = column("total", 3);
        total.generated = true;
        let structure = TableStructureRows {
            columns: vec![always, by_default, total, column("plain", 4)],
            ..empty_structure()
        };

        let sections = build_sections(&structure, None, None);
        let rows = &table_at(&sections, "Columns").rows;

        assert_eq!(rows[0][5], "identity, always");
        assert_eq!(rows[1][5], "identity, by default");
        assert_eq!(rows[2][5], "generated, stored");
        assert_eq!(rows[3][5], "");
    }

    #[test]
    fn constraints_are_grouped_by_kind_with_their_definitions() {
        let structure = TableStructureRows {
            constraints: vec![
                ConstraintRow {
                    name: "orders_total_check".to_string(),
                    kind: ConstraintKind::Check,
                    definition: "CHECK ((total >= (0)::numeric))".to_string(),
                },
                ConstraintRow {
                    name: "orders_user_fk".to_string(),
                    kind: ConstraintKind::ForeignKey,
                    definition: "FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE"
                        .to_string(),
                },
                ConstraintRow {
                    name: "orders_pkey".to_string(),
                    kind: ConstraintKind::PrimaryKey,
                    definition: "PRIMARY KEY (id)".to_string(),
                },
            ],
            ..empty_structure()
        };

        let sections = build_sections(&structure, None, None);
        let rows = &table_at(&sections, "Constraints").rows;

        assert_eq!(rows[0], ["PRIMARY KEY", "orders_pkey", "PRIMARY KEY (id)"]);
        assert_eq!(rows[1][0], "FOREIGN KEY");
        assert!(rows[1][2].contains("ON DELETE CASCADE"));
        assert_eq!(rows[2][0], "CHECK");
    }

    #[test]
    fn indexes_show_flags_validity_and_size() {
        let structure = TableStructureRows {
            indexes: vec![
                IndexRow {
                    name: "orders_pkey".to_string(),
                    definition: "CREATE UNIQUE INDEX orders_pkey ON orders USING btree (id)"
                        .to_string(),
                    is_unique: true,
                    is_primary: true,
                    is_valid: true,
                    size_bytes: 8192,
                },
                IndexRow {
                    name: "orders_lower_email".to_string(),
                    definition:
                        "CREATE INDEX orders_lower_email ON orders USING btree (lower(email))"
                            .to_string(),
                    is_unique: false,
                    is_primary: false,
                    is_valid: false,
                    size_bytes: 0,
                },
            ],
            ..empty_structure()
        };

        let sections = build_sections(&structure, None, None);
        let rows = &table_at(&sections, "Indexes").rows;

        assert_eq!(rows[0][2], "yes");
        assert_eq!(rows[0][3], "yes");
        assert_eq!(rows[0][5], "8.0 kB");
        assert_eq!(rows[1][2], "no");
        assert_eq!(rows[1][4], "INVALID");
        assert_eq!(rows[1][5], "0 bytes");
        assert!(rows[1][1].contains("lower(email)"));
    }

    #[test]
    fn size_uses_the_largest_fitting_unit() {
        assert_eq!(format_size(0), "0 bytes");
        assert_eq!(format_size(1023), "1023 bytes");
        assert_eq!(format_size(1536), "1.5 kB");
        assert_eq!(format_size(10 * 1024 * 1024), "10.0 MB");
        assert_eq!(format_size(3 * 1024 * 1024 * 1024), "3.0 GB");
    }

    #[test]
    fn disabled_triggers_are_marked() {
        let structure = TableStructureRows {
            triggers: vec![
                TriggerRow {
                    name: "audit_row".to_string(),
                    definition: "CREATE TRIGGER audit_row AFTER INSERT ON orders FOR EACH ROW EXECUTE FUNCTION audit()".to_string(),
                    enabled: true,
                },
                TriggerRow {
                    name: "audit_off".to_string(),
                    definition: "CREATE TRIGGER audit_off BEFORE UPDATE ON orders FOR EACH ROW EXECUTE FUNCTION audit()".to_string(),
                    enabled: false,
                },
            ],
            ..empty_structure()
        };

        let sections = build_sections(&structure, None, None);
        let rows = &table_at(&sections, "Triggers").rows;

        assert_eq!(rows[0][2], "yes");
        assert_eq!(rows[1][2], "no");
    }

    #[test]
    fn partitions_name_the_parent_and_list_children_with_bounds() {
        let structure = TableStructureRows {
            partitions: vec![
                PartitionRow {
                    role: PartitionRole::Child,
                    schema: "sales".to_string(),
                    name: "events_2026_02".to_string(),
                    bound: Some(
                        "FOR VALUES FROM ('2026-02-01 00:00:00+00') TO ('2026-03-01 00:00:00+00')"
                            .to_string(),
                    ),
                },
                PartitionRow {
                    role: PartitionRole::Child,
                    schema: "sales".to_string(),
                    name: "events_default".to_string(),
                    bound: Some("DEFAULT".to_string()),
                },
                PartitionRow {
                    role: PartitionRole::Parent,
                    schema: "sales".to_string(),
                    name: "events".to_string(),
                    bound: Some(
                        "FOR VALUES FROM ('2026-01-01 00:00:00+00') TO ('2026-02-01 00:00:00+00')"
                            .to_string(),
                    ),
                },
            ],
            ..empty_structure()
        };

        let sections = build_sections(&structure, None, None);
        let rows = &table_at(&sections, "Partitions").rows;

        assert_eq!(rows[0][0], "partition of sales.events");
        assert!(rows[0][1].starts_with("FOR VALUES FROM"));
        assert_eq!(rows[1][0], "sales.events_2026_02");
        assert_eq!(
            rows[1][1],
            "FOR VALUES FROM ('2026-02-01 00:00:00+00') TO ('2026-03-01 00:00:00+00')"
        );
        assert_eq!(rows[2], ["sales.events_default", "DEFAULT"]);
    }

    #[test]
    fn views_show_only_the_sections_they_can_have() {
        let titles: Vec<&str> = build_sections(&empty_structure(), None, Some(TableKind::View))
            .iter()
            .map(|section| section.title)
            .collect();
        assert_eq!(titles, ["Columns", "Triggers", "DDL"]);
    }

    #[test]
    fn materialized_views_have_indexes_but_no_triggers_or_partitions() {
        let titles: Vec<&str> =
            build_sections(&empty_structure(), None, Some(TableKind::MaterializedView))
                .iter()
                .map(|section| section.title)
                .collect();
        assert_eq!(titles, ["Columns", "Indexes", "DDL"]);
    }

    #[test]
    fn size_reaches_petabytes() {
        assert_eq!(format_size(1024_i64.pow(5)), "1.0 PB");
    }

    #[test]
    fn unpartitioned_table_has_no_partition_rows() {
        let sections = build_sections(&empty_structure(), None, None);
        let partitions = table_at(&sections, "Partitions");
        assert!(partitions.rows.is_empty());
        assert_eq!(partitions.empty_text, "Not partitioned");
    }

    #[test]
    fn ddl_section_shows_the_text_or_says_it_is_loading() {
        let sections = build_sections(&empty_structure(), Some("CREATE TABLE orders ();"), None);
        let ddl = sections
            .iter()
            .find(|section| section.title == "DDL")
            .expect("DDL section should exist");
        assert!(matches!(&ddl.body, SectionBody::Text(text) if text == "CREATE TABLE orders ();"));

        let sections = build_sections(&empty_structure(), None, None);
        let ddl = sections
            .iter()
            .find(|section| section.title == "DDL")
            .expect("DDL section should exist");
        assert!(matches!(&ddl.body, SectionBody::Text(text) if text == NOT_LOADED));
    }
}
