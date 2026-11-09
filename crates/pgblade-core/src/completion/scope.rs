use std::collections::HashSet;
use std::ops::Range;

use crate::sql_split::{LexKind, LexToken, lex, split_statements, terminator_offset};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Scope {
    pub relations: Vec<RelationRef>,
    pub ctes: Vec<String>,
    pub subquery_aliases: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationRef {
    pub schema: Option<String>,
    pub name: String,
    pub alias: Option<String>,
    /// An unqualified reference to a CTE of the same statement.
    pub is_cte: bool,
    /// Explicit column list of a referenced CTE; empty when unknown.
    pub columns: Vec<String>,
}

pub fn scope_at(source: &str, offset: usize) -> Scope {
    let offset = clamp_offset(source, offset);
    let tokens = lex(source);
    let statement = Statement::new(source, region_tokens(source, offset, &tokens));
    build_scope(&statement, statement.count_ending_by(offset))
}

pub(super) fn clamp_offset(source: &str, offset: usize) -> usize {
    let mut offset = offset.min(source.len());
    while !source.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// Non-comment tokens of the statement under `offset`. Empty when the cursor
/// sits in the gap after a `;`, where a new statement is being typed.
pub(super) fn region_tokens(source: &str, offset: usize, tokens: &[LexToken]) -> Vec<LexToken> {
    let Some(bounds) = statement_bounds(source, offset) else {
        return Vec::new();
    };
    tokens
        .iter()
        .filter(|token| {
            token.kind != LexKind::Comment
                && token.range.start >= bounds.start
                && token.range.end <= bounds.end
        })
        .cloned()
        .collect()
}

fn statement_bounds(source: &str, offset: usize) -> Option<Range<usize>> {
    let spans = split_statements(source);
    let span = spans.iter().rev().find(|span| span.range.start <= offset)?;
    let end = terminator_offset(source, span).unwrap_or(source.len());
    (offset <= end).then_some(span.range.start..end)
}

pub(super) struct Statement<'a> {
    source: &'a str,
    tokens: Vec<LexToken>,
}

impl<'a> Statement<'a> {
    pub(super) fn new(source: &'a str, tokens: Vec<LexToken>) -> Self {
        Self { source, tokens }
    }

    pub(super) fn token_count(&self) -> usize {
        self.tokens.len()
    }

    pub(super) fn count_ending_by(&self, offset: usize) -> usize {
        self.tokens
            .iter()
            .take_while(|token| token.range.end <= offset)
            .count()
    }

    pub(super) fn head(&self, end: usize) -> Statement<'a> {
        Statement {
            source: self.source,
            tokens: self
                .tokens
                .iter()
                .take_while(|token| token.range.end <= end)
                .cloned()
                .collect(),
        }
    }

    pub(super) fn kind(&self, index: usize) -> Option<LexKind> {
        self.tokens.get(index).map(|token| token.kind)
    }

    fn text(&self, index: usize) -> &'a str {
        self.tokens
            .get(index)
            .and_then(|token| self.source.get(token.range.clone()))
            .unwrap_or("")
    }

    pub(super) fn keyword(&self, index: usize) -> Option<String> {
        (self.kind(index) == Some(LexKind::Word)).then(|| self.text(index).to_ascii_uppercase())
    }

    pub(super) fn punct(&self, index: usize, value: &str) -> bool {
        self.kind(index) == Some(LexKind::Punctuation) && self.text(index) == value
    }

    /// The identifier as PostgreSQL resolves it: unquoted names fold to lowercase.
    pub(super) fn name(&self, index: usize) -> Option<String> {
        let text = self.text(index);
        match self.kind(index)? {
            LexKind::Word => Some(text.to_lowercase()),
            LexKind::QuotedIdentifier => Some(
                text.strip_prefix('"')?
                    .strip_suffix('"')?
                    .replace("\"\"", "\""),
            ),
            _ => None,
        }
    }

    /// Index after the `)` closing the `(` at `open`.
    pub(super) fn group_end(&self, open: usize) -> Option<usize> {
        if !self.punct(open, "(") {
            return None;
        }
        let mut depth = 0usize;
        for index in open..self.tokens.len() {
            if self.punct(index, "(") {
                depth += 1;
            } else if self.punct(index, ")") {
                depth -= 1;
                if depth == 0 {
                    return Some(index + 1);
                }
            }
        }
        None
    }

    pub(super) fn word_touching(&self, offset: usize) -> Option<&LexToken> {
        self.tokens.iter().find(|token| {
            token.kind == LexKind::Word && token.range.start < offset && offset <= token.range.end
        })
    }

    /// Byte offset where the word being typed starts, and its text up to `offset`.
    pub(super) fn typed_prefix(&self, offset: usize) -> (usize, &'a str) {
        match self.word_touching(offset) {
            Some(token) => (
                token.range.start,
                self.source.get(token.range.start..offset).unwrap_or(""),
            ),
            None => (offset, ""),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FromItem {
    Relation {
        schema: Option<String>,
        name: String,
        alias: Option<String>,
    },
    Subquery {
        alias: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ScopedItem {
    /// Innermost parenthesis group the item appears in; `None` at top level.
    group: Option<usize>,
    item: FromItem,
}

struct CteDefinition {
    name: String,
    columns: Vec<String>,
}

const CLAUSE_WORDS: &[&str] = &[
    "WHERE",
    "GROUP",
    "HAVING",
    "ORDER",
    "LIMIT",
    "OFFSET",
    "FETCH",
    "UNION",
    "INTERSECT",
    "EXCEPT",
    "WINDOW",
    "RETURNING",
    "SET",
    "VALUES",
    "SELECT",
    "FOR",
];

/// Words that end a table reference, so they cannot be an implicit alias.
const ALIAS_STOP_WORDS: &[&str] = &[
    "WHERE",
    "GROUP",
    "HAVING",
    "ORDER",
    "LIMIT",
    "OFFSET",
    "FETCH",
    "UNION",
    "INTERSECT",
    "EXCEPT",
    "WINDOW",
    "RETURNING",
    "SET",
    "VALUES",
    "SELECT",
    "FOR",
    "JOIN",
    "INNER",
    "LEFT",
    "RIGHT",
    "FULL",
    "OUTER",
    "CROSS",
    "NATURAL",
    "ON",
    "USING",
    "WITH",
    "TABLESAMPLE",
    "LATERAL",
    "ONLY",
    "FROM",
    "INTO",
    "AND",
    "OR",
    "NOT",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "DO",
    "DEFAULT",
];

pub(super) fn build_scope(statement: &Statement, cursor_index: usize) -> Scope {
    let definitions = cte_definitions(statement);
    let open = open_groups_before(statement, cursor_index);
    let mut scope = Scope {
        ctes: definitions
            .iter()
            .map(|definition| definition.name.clone())
            .collect(),
        ..Scope::default()
    };
    for scoped in from_items(statement) {
        let visible = scoped.group.is_none_or(|group| open.contains(&group));
        if !visible {
            continue;
        }
        match scoped.item {
            FromItem::Relation {
                schema,
                name,
                alias,
            } => {
                let definition = definitions
                    .iter()
                    .find(|definition| schema.is_none() && definition.name == name);
                let is_cte = definition.is_some();
                let columns = definition
                    .map(|definition| definition.columns.clone())
                    .unwrap_or_default();
                scope.relations.push(RelationRef {
                    schema,
                    name,
                    alias,
                    is_cte,
                    columns,
                });
            }
            FromItem::Subquery { alias: Some(alias) } => scope.subquery_aliases.push(alias),
            FromItem::Subquery { alias: None } => {}
        }
    }
    scope
}

fn open_groups_before(statement: &Statement, cursor_index: usize) -> Vec<usize> {
    let mut open = Vec::new();
    for index in 0..cursor_index.min(statement.token_count()) {
        if statement.punct(index, "(") {
            open.push(index);
        } else if statement.punct(index, ")") {
            open.pop();
        }
    }
    open
}

/// Table references of the statement, including those inside parentheses. Each
/// item carries its group so callers can keep only the ones a cursor can see.
fn from_items(statement: &Statement) -> Vec<ScopedItem> {
    let mut items = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let mut lists: HashSet<Option<usize>> = HashSet::new();
    let mut deleting = false;
    for index in 0..statement.token_count() {
        let group = open.last().copied();
        if statement.punct(index, "(") {
            open.push(index);
            continue;
        }
        if statement.punct(index, ")") {
            open.pop();
            continue;
        }
        if statement.punct(index, ",") {
            if lists.contains(&group) {
                push_item(&mut items, group, statement, index + 1, true);
            }
            continue;
        }
        let Some(keyword) = statement.keyword(index) else {
            continue;
        };
        let previous = index
            .checked_sub(1)
            .and_then(|before| statement.keyword(before));
        match keyword.as_str() {
            "DELETE" => deleting = true,
            "FROM" if previous.as_deref() != Some("DISTINCT") => {
                lists.insert(group);
                push_item(&mut items, group, statement, index + 1, true);
            }
            "JOIN" => {
                lists.insert(group);
                push_item(&mut items, group, statement, index + 1, true);
            }
            "USING" if deleting => {
                lists.insert(group);
                push_item(&mut items, group, statement, index + 1, true);
            }
            "UPDATE" if !matches!(previous.as_deref(), Some("DO" | "FOR" | "KEY")) => {
                push_item(&mut items, group, statement, index + 1, false);
            }
            "INTO" => push_item(&mut items, group, statement, index + 1, false),
            word if CLAUSE_WORDS.contains(&word) => {
                lists.remove(&group);
            }
            _ => {}
        }
    }
    items
}

fn push_item(
    items: &mut Vec<ScopedItem>,
    group: Option<usize>,
    statement: &Statement,
    start: usize,
    allow_call: bool,
) {
    if let Some(item) = item_at(statement, start, allow_call) {
        items.push(ScopedItem { group, item });
    }
}

fn item_at(statement: &Statement, start: usize, allow_call: bool) -> Option<FromItem> {
    let index = skip_keywords(statement, start, &["LATERAL", "ONLY"]);
    if statement.punct(index, "(") {
        let after = statement.group_end(index)?;
        return Some(FromItem::Subquery {
            alias: alias_at(statement, after),
        });
    }
    let first = statement.name(index)?;
    let (schema, name, after_name) = if statement.punct(index + 1, ".") {
        (Some(first), statement.name(index + 2)?, index + 3)
    } else {
        (None, first, index + 1)
    };
    if allow_call && statement.punct(after_name, "(") {
        let after_call = statement.group_end(after_name)?;
        return Some(FromItem::Subquery {
            alias: alias_at(statement, after_call),
        });
    }
    Some(FromItem::Relation {
        schema,
        name,
        alias: alias_at(statement, after_name),
    })
}

fn alias_at(statement: &Statement, index: usize) -> Option<String> {
    let explicit = statement.keyword(index).as_deref() == Some("AS");
    let candidate = if explicit { index + 1 } else { index };
    let alias = statement.name(candidate)?;
    let reserved = statement
        .keyword(candidate)
        .is_some_and(|word| ALIAS_STOP_WORDS.contains(&word.as_str()));
    (explicit || !reserved).then_some(alias)
}

fn skip_keywords(statement: &Statement, mut index: usize, words: &[&str]) -> usize {
    while statement
        .keyword(index)
        .is_some_and(|word| words.contains(&word.as_str()))
    {
        index += 1;
    }
    index
}

fn cte_definitions(statement: &Statement) -> Vec<CteDefinition> {
    (0..statement.token_count())
        .filter(|&index| statement.keyword(index).as_deref() == Some("WITH"))
        .flat_map(|index| cte_list_at(statement, index + 1))
        .collect()
}

fn cte_list_at(statement: &Statement, start: usize) -> Vec<CteDefinition> {
    let mut definitions = Vec::new();
    let mut index = skip_keywords(statement, start, &["RECURSIVE"]);
    while let Some(name) = statement.name(index) {
        index += 1;
        let mut columns = Vec::new();
        if statement.punct(index, "(") {
            let Some((names, after)) = column_list_at(statement, index) else {
                break;
            };
            columns = names;
            index = after;
        }
        if statement.keyword(index).as_deref() != Some("AS") {
            break;
        }
        index = skip_keywords(statement, index + 1, &["NOT", "MATERIALIZED"]);
        if !statement.punct(index, "(") {
            break;
        }
        let Some(after) = statement.group_end(index) else {
            break;
        };
        definitions.push(CteDefinition { name, columns });
        index = after;
        if !statement.punct(index, ",") {
            break;
        }
        index += 1;
    }
    definitions
}

fn column_list_at(statement: &Statement, open: usize) -> Option<(Vec<String>, usize)> {
    let mut names = Vec::new();
    let mut index = open + 1;
    loop {
        names.push(statement.name(index)?);
        index += 1;
        if statement.punct(index, ")") {
            return Some((names, index + 1));
        }
        if !statement.punct(index, ",") {
            return None;
        }
        index += 1;
    }
}
