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
    let window = window_at(source, offset);
    let statement = Statement::new(source, window.statement_tokens());
    build_scope(&statement, statement.count_ending_by(offset))
}

pub(super) fn clamp_offset(source: &str, offset: usize) -> usize {
    let mut offset = offset.min(source.len());
    while !source.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// Lexed per window so that a buffer's length does not change the per-keystroke cost.
pub(super) struct Window {
    pub(super) tokens: Vec<LexToken>,
    statement: Option<Range<usize>>,
}

impl Window {
    pub(super) fn statement_tokens(&self) -> Vec<LexToken> {
        let Some(bounds) = &self.statement else {
            return Vec::new();
        };
        self.tokens
            .iter()
            .filter(|token| {
                token.kind != LexKind::Comment
                    && token.range.start >= bounds.start
                    && token.range.end <= bounds.end
            })
            .cloned()
            .collect()
    }
}

pub(super) fn window_at(source: &str, offset: usize) -> Window {
    let spans = split_statements(source);
    let Some((index, span)) = spans
        .iter()
        .enumerate()
        .rev()
        .find(|(_, span)| span.range.start <= offset)
    else {
        return Window {
            tokens: Vec::new(),
            statement: None,
        };
    };
    let statement_end = terminator_offset(source, span).unwrap_or(source.len());
    let statement = (offset <= statement_end).then_some(span.range.start..statement_end);
    let window_start = match index
        .checked_sub(1)
        .and_then(|previous| spans.get(previous))
    {
        Some(previous) => {
            terminator_offset(source, previous).map_or(previous.range.end, |end| end + 1)
        }
        None => 0,
    };
    let window_end = spans
        .get(index + 1)
        .map_or(source.len(), |next| next.range.start);
    Window {
        tokens: lex_slice(source, window_start, window_end),
        statement,
    }
}

/// Lexes `source[start..end]` and rebases the ranges onto the whole buffer. Both
/// bounds sit on `;` or statement starts, so no token straddles them.
fn lex_slice(source: &str, start: usize, end: usize) -> Vec<LexToken> {
    let Some(slice) = source.get(start..end) else {
        return Vec::new();
    };
    lex(slice)
        .into_iter()
        .map(|token| LexToken {
            range: token.range.start + start..token.range.end + start,
            ..token
        })
        .collect()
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

pub(super) const CLAUSE_WORDS: &[&str] = &[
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

/// Keywords that may precede a parenthesis without making it a function call.
const NON_CALL_WORDS: &[&str] = &[
    "IN",
    "EXISTS",
    "ANY",
    "ALL",
    "SOME",
    "FROM",
    "AS",
    "ON",
    "USING",
    "VALUES",
    "AND",
    "OR",
    "NOT",
    "WHERE",
    "SELECT",
    "WHEN",
    "THEN",
    "ELSE",
    "CASE",
    "SET",
    "RETURNING",
    "BY",
    "HAVING",
    "JOIN",
    "INTO",
    "TABLE",
    "LATERAL",
    "WITH",
    "UNION",
    "EXCEPT",
    "INTERSECT",
    "IS",
    "LIKE",
    "ILIKE",
    "BETWEEN",
    "OVER",
    "FILTER",
    "ARRAY",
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

fn from_items(statement: &Statement) -> Vec<ScopedItem> {
    let mut items = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let mut function_groups: HashSet<usize> = HashSet::new();
    let mut lists: HashSet<Option<usize>> = HashSet::new();
    let mut deleting = false;
    for index in 0..statement.token_count() {
        let group = open.last().copied();
        if statement.punct(index, "(") {
            if is_function_call(statement, index) {
                function_groups.insert(index);
            }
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
        let inside_function = group.is_some_and(|group| function_groups.contains(&group));
        match keyword.as_str() {
            "DELETE" => deleting = true,
            "FROM" if previous.as_deref() != Some("DISTINCT") && !inside_function => {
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

/// `EXTRACT(... FROM ...)`-style groups: a name directly before `(` that is not
/// a keyword, and whose body is not a subquery.
fn is_function_call(statement: &Statement, open: usize) -> bool {
    let named = match open.checked_sub(1) {
        Some(previous) => match statement.kind(previous) {
            Some(LexKind::QuotedIdentifier) => true,
            Some(LexKind::Word) => statement
                .keyword(previous)
                .is_some_and(|word| !NON_CALL_WORDS.contains(&word.as_str())),
            _ => false,
        },
        None => false,
    };
    let subquery_body = statement
        .keyword(open + 1)
        .is_some_and(|word| matches!(word.as_str(), "SELECT" | "WITH" | "VALUES"));
    named && !subquery_body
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
