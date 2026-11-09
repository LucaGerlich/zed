mod resolve;
mod scope;
#[cfg(test)]
mod tests;

use std::collections::HashSet;

pub use resolve::{Resolution, resolve_object_at};
pub use scope::{RelationRef, Scope, scope_at};

use crate::schema::{FunctionInfo, SchemaEntry, SchemaTree, SequenceInfo, TableEntry};
use crate::sql_quote::identifier_for_insertion;
use crate::sql_split::{LexKind, LexToken};
use scope::{CLAUSE_WORDS, Statement, build_scope, clamp_offset, window_at};

const MAX_ITEMS: usize = 100;
const PUBLIC_SCHEMA: &str = "public";
const CATALOG_SCHEMA: &str = "pg_catalog";

const RELATION_WORDS: &[&str] = &["FROM", "JOIN", "INTO", "TABLE", "USING", "UPDATE"];

const KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "JOIN",
    "LEFT JOIN",
    "INNER JOIN",
    "ON",
    "GROUP BY",
    "ORDER BY",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "INSERT INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE FROM",
    "RETURNING",
    "WITH",
    "AS",
    "AND",
    "OR",
    "NOT",
    "IN",
    "IS NULL",
    "IS NOT NULL",
    "LIKE",
    "ILIKE",
    "BETWEEN",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "DISTINCT",
    "UNION",
    "EXISTS",
    "CREATE TABLE",
    "ALTER TABLE",
    "DROP TABLE",
    "CREATE INDEX",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "EXPLAIN",
    "ANALYZE",
];

const KEYWORD_ORDER: &[CompletionKind] = &[CompletionKind::Keyword];
const COLUMN_ORDER: &[CompletionKind] = &[CompletionKind::Column];
const EXPRESSION_ORDER: &[CompletionKind] = &[
    CompletionKind::Column,
    CompletionKind::Alias,
    CompletionKind::Function,
    CompletionKind::Keyword,
];
const RELATION_ORDER: &[CompletionKind] = &[
    CompletionKind::Cte,
    CompletionKind::Table,
    CompletionKind::View,
    CompletionKind::MaterializedView,
    CompletionKind::ForeignTable,
    CompletionKind::Schema,
];
const QUALIFIED_SCHEMA_ORDER: &[CompletionKind] = &[
    CompletionKind::Table,
    CompletionKind::View,
    CompletionKind::MaterializedView,
    CompletionKind::ForeignTable,
    CompletionKind::Function,
    CompletionKind::Sequence,
    CompletionKind::Type,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompletionKind {
    Keyword,
    Schema,
    Table,
    View,
    MaterializedView,
    ForeignTable,
    Column,
    Function,
    Sequence,
    Type,
    Alias,
    Cte,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionCandidate {
    pub label: String,
    pub insert_text: String,
    pub kind: CompletionKind,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionResult {
    pub replace_start: usize,
    pub items: Vec<CompletionCandidate>,
}

pub fn complete(source: &str, offset: usize, schema: &SchemaTree) -> CompletionResult {
    let offset = clamp_offset(source, offset);
    let window = window_at(source, offset);
    if window
        .tokens
        .iter()
        .any(|token| blocks_completion(token, offset))
    {
        return CompletionResult {
            replace_start: offset,
            items: Vec::new(),
        };
    }
    let statement = Statement::new(source, window.statement_tokens());
    let (prefix_start, prefix) = statement.typed_prefix(offset);
    let context = classify(&statement.head(prefix_start));
    let scope = build_scope(&statement, statement.count_ending_by(offset));
    let catalog = Catalog {
        schemas: &schema.schemas,
    };
    let mut collector = Collector::new(prefix);
    let order = gather(&context, &scope, &catalog, &mut collector);
    CompletionResult {
        replace_start: prefix_start,
        items: collector.finish(order),
    }
}

/// A token the cursor touches but has not passed is still being typed, so it
/// blocks completion only while the cursor is inside it.
fn blocks_completion(token: &LexToken, offset: usize) -> bool {
    if !(token.range.start < offset && offset <= token.range.end) {
        return false;
    }
    match token.kind {
        LexKind::Word | LexKind::Punctuation => false,
        LexKind::Comment
        | LexKind::QuotedIdentifier
        | LexKind::StringLiteral
        | LexKind::DollarQuoted
        | LexKind::Number => !token.closed || offset < token.range.end,
    }
}

enum Context {
    Statement,
    Relation,
    Expression,
    Qualified(Vec<String>),
    Nothing,
}

fn classify(before: &Statement) -> Context {
    let count = before.token_count();
    let Some(last) = count.checked_sub(1) else {
        return Context::Statement;
    };
    if (0..count).all(|index| before.kind(index) != Some(LexKind::Word)) {
        return Context::Statement;
    }
    if before.punct(last, ".") {
        return qualifier_path(before).map_or(Context::Nothing, Context::Qualified);
    }
    if before.punct(last, ",") && in_relation_list(before, last) {
        return Context::Relation;
    }
    let previous = last.checked_sub(1).and_then(|index| before.keyword(index));
    let relation_word = before
        .keyword(last)
        .is_some_and(|word| RELATION_WORDS.contains(&word.as_str()));
    let excluded = matches!(previous.as_deref(), Some("DISTINCT" | "DO" | "FOR" | "KEY"));
    if relation_word && !excluded {
        Context::Relation
    } else {
        Context::Expression
    }
}

fn in_relation_list(statement: &Statement, comma: usize) -> bool {
    let mut depth = 0usize;
    for index in (0..comma).rev() {
        if statement.punct(index, ")") {
            depth += 1;
        } else if statement.punct(index, "(") {
            if depth == 0 {
                return false;
            }
            depth -= 1;
        } else if depth == 0
            && let Some(word) = statement.keyword(index)
        {
            if matches!(word.as_str(), "FROM" | "JOIN") {
                return true;
            }
            if CLAUSE_WORDS.contains(&word.as_str()) {
                return false;
            }
        }
    }
    false
}

fn qualifier_path(statement: &Statement) -> Option<Vec<String>> {
    let mut names = Vec::new();
    let mut dot = statement.token_count().checked_sub(1)?;
    while statement.punct(dot, ".") {
        names.push(statement.name(dot.checked_sub(1)?)?);
        match dot.checked_sub(2) {
            Some(next) => dot = next,
            None => break,
        }
    }
    if names.is_empty() || names.len() > 2 {
        return None;
    }
    names.reverse();
    Some(names)
}

/// Unqualified lookups skip `pg_catalog` (its objects only resolve when qualified).
struct Catalog<'a> {
    schemas: &'a [SchemaEntry],
}

impl<'a> Catalog<'a> {
    fn unqualified(&self) -> Vec<&'a SchemaEntry> {
        let mut schemas: Vec<&SchemaEntry> = self
            .schemas
            .iter()
            .filter(|entry| entry.info.name != CATALOG_SCHEMA)
            .collect();
        schemas.sort_by(|left, right| {
            (right.info.name == PUBLIC_SCHEMA)
                .cmp(&(left.info.name == PUBLIC_SCHEMA))
                .then_with(|| left.info.name.cmp(&right.info.name))
        });
        schemas
    }

    fn schema_named(&self, name: &str) -> Option<&'a SchemaEntry> {
        self.schemas.iter().find(|entry| entry.info.name == name)
    }

    fn find_relation(&self, schema: Option<&str>, name: &str) -> Option<&'a TableEntry> {
        match schema {
            Some(schema_name) => self
                .schema_named(schema_name)
                .and_then(|entry| relation_in(entry, name)),
            None => self
                .unqualified()
                .into_iter()
                .find_map(|entry| relation_in(entry, name)),
        }
    }
}

/// Finds a relation by name, using the same lookup order as completion.
pub fn find_relation<'a>(
    tree: &'a SchemaTree,
    schema: Option<&str>,
    name: &str,
) -> Option<&'a TableEntry> {
    Catalog {
        schemas: &tree.schemas,
    }
    .find_relation(schema, name)
}

/// A named object of any kind that a lookup found in one schema.
pub enum ObjectMatch<'a> {
    Relation {
        table: &'a TableEntry,
    },
    Functions {
        schema: &'a str,
        functions: Vec<&'a FunctionInfo>,
    },
    Sequence {
        sequence: &'a SequenceInfo,
    },
}

/// Finds the first schema, in completion's lookup order, that holds an object with this name.
/// Within a schema a relation wins over a function, and a function over a sequence.
pub fn find_object<'a>(
    tree: &'a SchemaTree,
    schema: Option<&str>,
    name: &str,
) -> Option<ObjectMatch<'a>> {
    let catalog = Catalog {
        schemas: &tree.schemas,
    };
    let entries = match schema {
        Some(schema_name) => catalog.schema_named(schema_name).into_iter().collect(),
        None => catalog.unqualified(),
    };
    entries.into_iter().find_map(|entry| object_in(entry, name))
}

fn object_in<'a>(entry: &'a SchemaEntry, name: &str) -> Option<ObjectMatch<'a>> {
    if let Some(table) = relation_in(entry, name) {
        return Some(ObjectMatch::Relation { table });
    }
    let functions: Vec<&FunctionInfo> = entry
        .functions
        .iter()
        .filter(|function| function.name == name)
        .collect();
    if !functions.is_empty() {
        return Some(ObjectMatch::Functions {
            schema: &entry.info.name,
            functions,
        });
    }
    entry
        .sequences
        .iter()
        .find(|sequence| sequence.name == name)
        .map(|sequence| ObjectMatch::Sequence { sequence })
}

fn relation_in<'a>(entry: &'a SchemaEntry, name: &str) -> Option<&'a TableEntry> {
    relation_kinds(entry)
        .into_iter()
        .map(|(_, table)| table)
        .find(|table| table.info.name == name)
}

fn relation_kinds(entry: &SchemaEntry) -> Vec<(CompletionKind, &TableEntry)> {
    entry
        .tables
        .iter()
        .map(|table| (CompletionKind::Table, table))
        .chain(entry.views.iter().map(|view| (CompletionKind::View, view)))
        .chain(
            entry
                .materialized_views
                .iter()
                .map(|view| (CompletionKind::MaterializedView, view)),
        )
        .collect()
}

/// Collects candidates that match the typed prefix. Labels are checked first, so
/// insert text and details are only formatted for items that will be shown.
struct Collector {
    needle: Vec<char>,
    matches: Vec<(u8, CompletionCandidate)>,
}

impl Collector {
    fn new(prefix: &str) -> Self {
        Self {
            needle: fold(prefix),
            matches: Vec::new(),
        }
    }

    fn push(
        &mut self,
        kind: CompletionKind,
        label: &str,
        insert_text: impl FnOnce() -> String,
        detail: impl FnOnce() -> Option<String>,
    ) {
        if let Some(match_rank) = match_rank(label, &self.needle) {
            self.matches.push((
                match_rank,
                CompletionCandidate {
                    label: label.to_string(),
                    insert_text: insert_text(),
                    kind,
                    detail: detail(),
                },
            ));
        }
    }

    fn finish(self, order: &[CompletionKind]) -> Vec<CompletionCandidate> {
        let mut seen = HashSet::new();
        let mut ranked: Vec<(u8, usize, String, CompletionCandidate)> = self
            .matches
            .into_iter()
            .filter(|(_, candidate)| {
                seen.insert((
                    candidate.kind,
                    candidate.label.clone(),
                    candidate.detail.clone(),
                ))
            })
            .map(|(match_rank, candidate)| {
                let priority = order
                    .iter()
                    .position(|kind| *kind == candidate.kind)
                    .unwrap_or(order.len());
                (
                    match_rank,
                    priority,
                    candidate.label.to_lowercase(),
                    candidate,
                )
            })
            .collect();
        ranked.sort_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then(left.1.cmp(&right.1))
                .then_with(|| left.2.cmp(&right.2))
        });
        ranked
            .into_iter()
            .take(MAX_ITEMS)
            .map(|(_, _, _, candidate)| candidate)
            .collect()
    }
}

fn fold(text: &str) -> Vec<char> {
    text.chars().flat_map(char::to_lowercase).collect()
}

fn match_rank(label: &str, needle: &[char]) -> Option<u8> {
    if starts_with_folded(label, needle) {
        Some(0)
    } else if label
        .char_indices()
        .any(|(index, _)| starts_with_folded(&label[index..], needle))
    {
        Some(1)
    } else {
        None
    }
}

fn starts_with_folded(label: &str, needle: &[char]) -> bool {
    let mut folded = label.chars().flat_map(char::to_lowercase);
    needle
        .iter()
        .all(|expected| folded.next() == Some(*expected))
}

fn qualified_insert(schema: &str, name: &str) -> String {
    if schema == PUBLIC_SCHEMA {
        identifier_for_insertion(name)
    } else {
        format!(
            "{}.{}",
            identifier_for_insertion(schema),
            identifier_for_insertion(name)
        )
    }
}

fn keyword_items(collector: &mut Collector) {
    for keyword in KEYWORDS {
        collector.push(
            CompletionKind::Keyword,
            keyword,
            || keyword.to_string(),
            || None,
        );
    }
}

fn gather(
    context: &Context,
    scope: &Scope,
    catalog: &Catalog,
    collector: &mut Collector,
) -> &'static [CompletionKind] {
    match context {
        Context::Nothing => COLUMN_ORDER,
        Context::Statement => {
            keyword_items(collector);
            KEYWORD_ORDER
        }
        Context::Relation => {
            relation_items(scope, catalog, collector);
            RELATION_ORDER
        }
        Context::Expression => {
            expression_items(scope, catalog, collector);
            EXPRESSION_ORDER
        }
        Context::Qualified(path) => qualified_items(path, scope, catalog, collector),
    }
}

fn relation_items(scope: &Scope, catalog: &Catalog, collector: &mut Collector) {
    for name in &scope.ctes {
        collector.push(
            CompletionKind::Cte,
            name,
            || identifier_for_insertion(name),
            || None,
        );
    }
    for entry in catalog.unqualified() {
        collector.push(
            CompletionKind::Schema,
            &entry.info.name,
            || identifier_for_insertion(&entry.info.name),
            || None,
        );
    }
    for entry in catalog.unqualified() {
        for (kind, table) in relation_kinds(entry) {
            collector.push(
                kind,
                &table.info.name,
                || qualified_insert(&entry.info.name, &table.info.name),
                || Some(entry.info.name.clone()),
            );
        }
    }
}

fn expression_items(scope: &Scope, catalog: &Catalog, collector: &mut Collector) {
    for relation in &scope.relations {
        column_items(relation, catalog, collector);
    }
    for relation in &scope.relations {
        if let Some(alias) = relation.alias.as_deref() {
            collector.push(
                CompletionKind::Alias,
                alias,
                || identifier_for_insertion(alias),
                || Some(base_name(relation)),
            );
        }
    }
    for alias in &scope.subquery_aliases {
        collector.push(
            CompletionKind::Alias,
            alias,
            || identifier_for_insertion(alias),
            || None,
        );
    }
    for entry in catalog.unqualified() {
        for function in &entry.functions {
            function_item(collector, function, || {
                qualified_insert(&entry.info.name, &function.name)
            });
        }
    }
    keyword_items(collector);
}

fn function_item(
    collector: &mut Collector,
    function: &FunctionInfo,
    insert_target: impl FnOnce() -> String,
) {
    collector.push(
        CompletionKind::Function,
        &function.name,
        || format!("{}(", insert_target()),
        || Some(format!("({})", function.arguments)),
    );
}

fn schema_member_items(entry: &SchemaEntry, collector: &mut Collector) {
    for (kind, table) in relation_kinds(entry) {
        collector.push(
            kind,
            &table.info.name,
            || identifier_for_insertion(&table.info.name),
            || None,
        );
    }
    for function in &entry.functions {
        function_item(collector, function, || {
            identifier_for_insertion(&function.name)
        });
    }
    for sequence in &entry.sequences {
        collector.push(
            CompletionKind::Sequence,
            &sequence.name,
            || identifier_for_insertion(&sequence.name),
            || Some(sequence.data_type.clone()),
        );
    }
}

fn qualified_items(
    path: &[String],
    scope: &Scope,
    catalog: &Catalog,
    collector: &mut Collector,
) -> &'static [CompletionKind] {
    match path {
        [qualifier] => {
            if let Some(relation) = scope
                .relations
                .iter()
                .find(|relation| exposed_name(relation) == qualifier.as_str())
            {
                column_items(relation, catalog, collector);
                return COLUMN_ORDER;
            }
            if scope.subquery_aliases.contains(qualifier) {
                return COLUMN_ORDER;
            }
            match catalog.schema_named(qualifier) {
                Some(entry) => {
                    schema_member_items(entry, collector);
                    QUALIFIED_SCHEMA_ORDER
                }
                None => COLUMN_ORDER,
            }
        }
        [schema, name] => {
            let relation = RelationRef {
                schema: Some(schema.clone()),
                name: name.clone(),
                alias: None,
                is_cte: false,
                columns: Vec::new(),
            };
            column_items(&relation, catalog, collector);
            COLUMN_ORDER
        }
        _ => COLUMN_ORDER,
    }
}

fn exposed_name(relation: &RelationRef) -> &str {
    relation.alias.as_deref().unwrap_or(relation.name.as_str())
}

fn base_name(relation: &RelationRef) -> String {
    match &relation.schema {
        Some(schema) => format!("{schema}.{}", relation.name),
        None => relation.name.clone(),
    }
}

fn column_items(relation: &RelationRef, catalog: &Catalog, collector: &mut Collector) {
    let detail = || match &relation.alias {
        Some(alias) => format!("{} AS {alias}", base_name(relation)),
        None => base_name(relation),
    };
    if relation.is_cte {
        for column in &relation.columns {
            collector.push(
                CompletionKind::Column,
                column,
                || identifier_for_insertion(column),
                || Some(detail()),
            );
        }
        return;
    }
    let Some(table) = catalog.find_relation(relation.schema.as_deref(), &relation.name) else {
        return;
    };
    for column in &table.columns {
        collector.push(
            CompletionKind::Column,
            &column.name,
            || identifier_for_insertion(&column.name),
            || Some(detail()),
        );
    }
}
