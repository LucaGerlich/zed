#[cfg(test)]
mod tests;

use super::scope::{RelationRef, Scope, clamp_offset, scope_at};
use super::{ObjectMatch, find_object, find_relation};
use crate::schema::{SchemaTree, TableEntry, TableKind};
use crate::sql_split::{LexKind, LexToken, lex};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    Table {
        schema: String,
        name: String,
    },
    View {
        schema: String,
        name: String,
    },
    MaterializedView {
        schema: String,
        name: String,
    },
    Function {
        schema: String,
        name: String,
        identity_arguments: String,
    },
    Sequence {
        schema: String,
        name: String,
    },
    Cte(String),
    AmbiguousColumn(String),
    OverloadedFunction(String),
    NotFound(String),
    UnknownColumn {
        relation: String,
        column: String,
    },
    NoIdentifier,
}

impl Resolution {
    pub fn message(&self) -> Option<String> {
        match self {
            Self::Table { .. }
            | Self::View { .. }
            | Self::MaterializedView { .. }
            | Self::Function { .. }
            | Self::Sequence { .. } => None,
            Self::Cte(name) => Some(format!("{name} is a CTE defined in this statement")),
            Self::AmbiguousColumn(name) => Some(format!(
                "{name} is a column of more than one relation in this statement"
            )),
            Self::OverloadedFunction(name) => Some(format!(
                "Several overloads of {name} — use Search Database Objects"
            )),
            Self::NotFound(name) => Some(format!("No database object named {name}")),
            Self::UnknownColumn { relation, column } => {
                Some(format!("No column {column} in {relation}"))
            }
            Self::NoIdentifier => Some("No database object under the cursor".to_string()),
        }
    }
}

pub fn resolve_object_at(source: &str, offset: usize, schema: &SchemaTree) -> Resolution {
    let offset = clamp_offset(source, offset);
    let tokens: Vec<LexToken> = lex(source)
        .into_iter()
        .filter(|token| token.kind != LexKind::Comment)
        .collect();
    let Some(chain) = identifier_chain(source, &tokens, offset) else {
        return Resolution::NoIdentifier;
    };
    let scope = scope_at(source, offset);
    match chain.as_slice() {
        [name] => resolve_single(name, &scope, schema),
        [qualifier, name] => resolve_qualified(qualifier, name, &scope, schema),
        _ => Resolution::NotFound(chain.join(".")),
    }
}

fn identifier_chain(source: &str, tokens: &[LexToken], offset: usize) -> Option<Vec<String>> {
    let index = tokens.iter().position(|token| {
        is_identifier(token) && token.range.start <= offset && offset <= token.range.end
    })?;
    let mut start = index;
    while start >= 2
        && is_dot(source, tokens.get(start - 1))
        && tokens.get(start - 2).is_some_and(is_identifier)
    {
        start -= 2;
    }
    let mut end = index;
    while is_dot(source, tokens.get(end + 1)) && tokens.get(end + 2).is_some_and(is_identifier) {
        end += 2;
    }
    let names = tokens
        .get(start..=end)?
        .iter()
        .step_by(2)
        .map(|token| identifier_name(source, token))
        .collect();
    Some(names)
}

fn is_identifier(token: &LexToken) -> bool {
    matches!(token.kind, LexKind::Word | LexKind::QuotedIdentifier)
}

fn is_dot(source: &str, token: Option<&LexToken>) -> bool {
    token.is_some_and(|token| {
        token.kind == LexKind::Punctuation && source.get(token.range.clone()) == Some(".")
    })
}

// PostgreSQL folds only ASCII letters in unquoted names, so other letters must not match.
fn identifier_name(source: &str, token: &LexToken) -> String {
    let text = source.get(token.range.clone()).unwrap_or("");
    match token.kind {
        LexKind::QuotedIdentifier => text
            .strip_prefix('"')
            .and_then(|inner| inner.strip_suffix('"'))
            .unwrap_or(text)
            .replace("\"\"", "\""),
        _ => text.to_ascii_lowercase(),
    }
}

fn resolve_single(name: &str, scope: &Scope, tree: &SchemaTree) -> Resolution {
    if let Some(relation) = scope
        .relations
        .iter()
        .find(|relation| exposed_name(relation) == name)
    {
        return resolve_relation(relation, tree);
    }
    if scope.ctes.iter().any(|cte| cte == name) {
        return Resolution::Cte(name.to_string());
    }
    let owners: Vec<&RelationRef> = scope
        .relations
        .iter()
        .filter(|relation| has_column(relation, name, tree))
        .collect();
    match owners.as_slice() {
        [only] => resolve_relation(only, tree),
        [] => resolve_object(tree, None, name, name),
        _ => Resolution::AmbiguousColumn(name.to_string()),
    }
}

fn resolve_qualified(qualifier: &str, name: &str, scope: &Scope, tree: &SchemaTree) -> Resolution {
    let dotted = format!("{qualifier}.{name}");
    if let Some(relation) = scope
        .relations
        .iter()
        .find(|relation| exposed_name(relation) == qualifier)
    {
        if let Some(columns) = known_columns(relation, tree)
            && !columns.contains(&name)
        {
            return Resolution::UnknownColumn {
                relation: base_name(relation),
                column: name.to_string(),
            };
        }
        return resolve_relation(relation, tree);
    }
    if tree
        .schemas
        .iter()
        .any(|entry| entry.info.name == qualifier)
    {
        return resolve_object(tree, Some(qualifier), name, &dotted);
    }
    match find_relation(tree, None, qualifier) {
        Some(table) if table.columns.iter().any(|column| column.name == name) => {
            table_resolution(table)
        }
        _ => Resolution::NotFound(dotted),
    }
}

fn exposed_name(relation: &RelationRef) -> &str {
    relation.alias.as_deref().unwrap_or(relation.name.as_str())
}

fn known_columns<'a>(relation: &'a RelationRef, tree: &'a SchemaTree) -> Option<Vec<&'a str>> {
    if relation.is_cte {
        return (!relation.columns.is_empty())
            .then(|| relation.columns.iter().map(String::as_str).collect());
    }
    find_relation(tree, relation.schema.as_deref(), &relation.name).map(|table| {
        table
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect()
    })
}

fn base_name(relation: &RelationRef) -> String {
    match &relation.schema {
        Some(schema) => format!("{schema}.{}", relation.name),
        None => relation.name.clone(),
    }
}

fn has_column(relation: &RelationRef, name: &str, tree: &SchemaTree) -> bool {
    if relation.is_cte {
        return relation.columns.iter().any(|column| column == name);
    }
    find_relation(tree, relation.schema.as_deref(), &relation.name)
        .is_some_and(|table| table.columns.iter().any(|column| column.name == name))
}

fn resolve_relation(relation: &RelationRef, tree: &SchemaTree) -> Resolution {
    if relation.is_cte {
        return Resolution::Cte(relation.name.clone());
    }
    match find_relation(tree, relation.schema.as_deref(), &relation.name) {
        Some(table) => table_resolution(table),
        None => Resolution::NotFound(relation.name.clone()),
    }
}

fn resolve_object(
    tree: &SchemaTree,
    schema: Option<&str>,
    name: &str,
    display: &str,
) -> Resolution {
    match find_object(tree, schema, name) {
        Some(ObjectMatch::Relation { table }) => table_resolution(table),
        Some(ObjectMatch::Functions { schema, functions }) => match functions.as_slice() {
            [function] => Resolution::Function {
                schema: schema.to_string(),
                name: function.name.clone(),
                identity_arguments: function.arguments.clone(),
            },
            _ => Resolution::OverloadedFunction(name.to_string()),
        },
        Some(ObjectMatch::Sequence { sequence }) => Resolution::Sequence {
            schema: sequence.schema.clone(),
            name: sequence.name.clone(),
        },
        None => Resolution::NotFound(display.to_string()),
    }
}

fn table_resolution(table: &TableEntry) -> Resolution {
    let schema = table.info.schema.clone();
    let name = table.info.name.clone();
    match table.info.kind {
        TableKind::Table => Resolution::Table { schema, name },
        TableKind::View => Resolution::View { schema, name },
        TableKind::MaterializedView => Resolution::MaterializedView { schema, name },
    }
}
