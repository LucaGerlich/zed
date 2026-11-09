use super::ConnectionPanel;
use pgblade_core::schema::{SchemaTree, TableEntry, TableKind};

/// A complete string literal for `value`, valid under either setting of
/// standard_conforming_strings. Plain text is single-quoted. Text with a backslash becomes an
/// E-string, where the backslash must be doubled too.
pub(crate) fn sql_string_literal(value: &str) -> String {
    let quoted = value.replace('\'', "''");
    if value.contains('\\') {
        format!("E'{}'", quoted.replace('\\', "\\\\"))
    } else {
        format!("'{quoted}'")
    }
}

/// Escape a string for use in a LIKE/ILIKE pattern inside a SQL literal.
/// Escapes single quotes, backslashes, and LIKE wildcards (% and _).
pub(crate) fn escape_sql_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\'', "''")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// Escape a string for use inside a double-quoted SQL identifier.
pub(crate) fn escape_sql_identifier(s: &str) -> String {
    s.replace('"', "\"\"")
}

/// Double-quoted SQL identifier with embedded quotes escaped.
pub(crate) fn quoted_identifier(name: &str) -> String {
    format!("\"{}\"", escape_sql_identifier(name))
}

/// Access method names such as btree or gin are emitted bare. Any other value is quoted so it
/// cannot change the statement.
pub(crate) fn index_method_sql(method: &str) -> String {
    let is_plain_keyword = !method.is_empty()
        && method.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_'
        });
    if is_plain_keyword {
        method.to_string()
    } else {
        quoted_identifier(method)
    }
}

/// Splits a table or role name typed or selected by the user into its parts. Dots separate parts
/// unless they sit inside double quotes, and `""` inside quotes is one literal quote. Unquoted
/// parts fold to lowercase, as PostgreSQL does. Empty parts, unterminated quotes and text after
/// a closing quote are refused.
pub(crate) fn qualified_name_parts(input: &str) -> Option<Vec<String>> {
    // A line break would end the statement early in the generated SQL.
    if input.contains(['\r', '\n']) {
        return None;
    }
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut chars = trimmed.chars().peekable();
    let mut parts = Vec::new();
    loop {
        parts.push(parse_name_part(&mut chars)?);
        match chars.next() {
            None => return Some(parts),
            Some('.') => {}
            Some(_) => return None,
        }
    }
}

/// The SQL for a user-supplied qualified name, each part quoted and joined with dots.
pub(crate) fn qualified_name_sql(input: &str) -> Option<String> {
    let parts = qualified_name_parts(input)?;
    Some(join_quoted_parts(&parts))
}

pub(super) fn table_entry<'tree>(
    tree: &'tree SchemaTree,
    schema: &str,
    table: &str,
) -> Option<&'tree TableEntry> {
    tree.schemas
        .iter()
        .find(|s| s.info.name == schema)
        .and_then(|s| {
            s.tables
                .iter()
                .chain(s.views.iter())
                .chain(s.materialized_views.iter())
                .find(|t| t.info.name == table)
        })
}

pub(crate) fn table_ddl(tree: &SchemaTree, schema: &str, table: &str) -> Option<String> {
    table_entry(tree, schema, table).map(ConnectionPanel::generate_ddl)
}

pub(crate) fn table_kind(tree: &SchemaTree, schema: &str, table: &str) -> Option<TableKind> {
    table_entry(tree, schema, table).map(|entry| entry.info.kind)
}

/// Schema and table as SQL string literals for catalog filters. An unqualified name resolves in
/// `current_schema()`, the schema PostgreSQL itself would pick for it.
pub(crate) fn schema_and_table_literals(input: &str) -> Option<(String, String)> {
    let parts = qualified_name_parts(input)?;
    match parts.as_slice() {
        [table] => Some(("current_schema()".to_string(), sql_string_literal(table))),
        [schema, table] => Some((sql_string_literal(schema), sql_string_literal(table))),
        _ => None,
    }
}

/// Each part quoted and joined with dots.
pub(crate) fn join_quoted_parts(parts: &[String]) -> String {
    parts
        .iter()
        .map(|part| quoted_identifier(part))
        .collect::<Vec<_>>()
        .join(".")
}

pub(super) fn parse_name_part(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> Option<String> {
    skip_whitespace(chars);
    let part = if chars.peek() == Some(&'"') {
        chars.next();
        let mut content = String::new();
        loop {
            match chars.next()? {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    content.push('"');
                }
                '"' => break,
                other => content.push(other),
            }
        }
        if content.is_empty() {
            return None;
        }
        content
    } else {
        let mut content = String::new();
        while let Some(&next) = chars.peek() {
            if next == '.' {
                break;
            }
            if next == '"' {
                return None;
            }
            content.push(next);
            chars.next();
        }
        let folded = content.trim().to_ascii_lowercase();
        if folded.is_empty() {
            return None;
        }
        folded
    };
    skip_whitespace(chars);
    match chars.peek() {
        None | Some('.') => Some(part),
        Some(_) => None,
    }
}

pub(super) fn skip_whitespace(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while chars
        .peek()
        .is_some_and(|character| character.is_whitespace())
    {
        chars.next();
    }
}

/// Schema-qualified, quoted table name for generated SQL.
pub(crate) fn qualified_table_name(schema: &str, table: &str) -> String {
    format!("{}.{}", quoted_identifier(schema), quoted_identifier(table))
}

/// Replaces characters that are unsafe in a generated object name. The result is still quoted.
pub(crate) fn sanitized_name_part(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub(super) fn select_preview_sql(schema: &str, table: &str) -> String {
    format!(
        "SELECT *\nFROM {}\nLIMIT 100;\n",
        qualified_table_name(schema, table)
    )
}

pub(super) fn insert_template_sql(schema: &str, table: &str, columns: &[String]) -> String {
    let column_list = columns
        .iter()
        .map(|column| quoted_identifier(column))
        .collect::<Vec<_>>()
        .join(", ");
    let placeholders = (1..=columns.len())
        .map(|index| format!("${index}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "INSERT INTO {} ({column_list})\nVALUES ({placeholders});",
        qualified_table_name(schema, table)
    )
}

pub(super) fn update_template_sql(schema: &str, table: &str, columns: &[String]) -> String {
    let assignments = columns
        .iter()
        .enumerate()
        .map(|(index, column)| format!("    {} = ${}", quoted_identifier(column), index + 1))
        .collect::<Vec<_>>()
        .join(",\n");
    format!(
        "UPDATE {}\nSET\n{assignments}\nWHERE /* condition */;",
        qualified_table_name(schema, table)
    )
}

pub(super) fn create_index_template_sql(schema: &str, table: &str, columns: &[String]) -> String {
    let column = columns.first().map_or("column_name", String::as_str);
    let index_name = format!(
        "idx_{}_{}",
        sanitized_name_part(table),
        sanitized_name_part(column)
    );
    format!(
        "CREATE INDEX IF NOT EXISTS {}\n    ON {} ({});",
        quoted_identifier(&index_name),
        qualified_table_name(schema, table),
        quoted_identifier(column)
    )
}
