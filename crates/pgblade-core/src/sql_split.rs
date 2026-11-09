use std::ops::Range;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementSpan {
    /// Byte range of the statement in the source, trimmed of surrounding
    /// whitespace, excluding the terminating `;`.
    pub range: Range<usize>,
}

impl StatementSpan {
    pub fn text<'a>(&self, source: &'a str) -> &'a str {
        &source[self.range.clone()]
    }
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' || byte >= 0x80
}

fn is_word_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

/// A delimited run. `closed` is false when the input ends before the closing
/// delimiter, in which case `end` is the end of input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Delimited {
    end: usize,
    closed: bool,
}

/// Scans a `/* ... */` comment starting at `start`, honouring nesting.
fn scan_block_comment(bytes: &[u8], start: usize) -> Delimited {
    let mut index = start + 2;
    let mut depth = 1usize;
    while index < bytes.len() {
        if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'*') {
            depth += 1;
            index += 2;
        } else if bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/') {
            depth -= 1;
            index += 2;
            if depth == 0 {
                return Delimited {
                    end: index,
                    closed: true,
                };
            }
        } else {
            index += 1;
        }
    }
    Delimited {
        end: bytes.len(),
        closed: false,
    }
}

/// Returns the offset just past a `/* ... */` comment starting at `start`,
/// or the end of input if it is unterminated.
fn skip_block_comment(bytes: &[u8], start: usize) -> usize {
    scan_block_comment(bytes, start).end
}

fn skip_line_comment(bytes: &[u8], start: usize) -> usize {
    bytes[start..]
        .iter()
        .position(|&byte| byte == b'\n')
        .map_or(bytes.len(), |position| start + position)
}

/// Skips a quoted run starting at the opening quote at `start`. `quote` is
/// doubled to escape itself; with `backslash_escapes` a backslash escapes the
/// following byte.
fn scan_quoted(bytes: &[u8], start: usize, quote: u8, backslash_escapes: bool) -> Delimited {
    let mut index = start + 1;
    while index < bytes.len() {
        let byte = bytes[index];
        if backslash_escapes && byte == b'\\' {
            index += 2;
        } else if byte == quote {
            if bytes.get(index + 1) == Some(&quote) {
                index += 2;
            } else {
                return Delimited {
                    end: index + 1,
                    closed: true,
                };
            }
        } else {
            index += 1;
        }
    }
    Delimited {
        end: bytes.len(),
        closed: false,
    }
}

fn skip_quoted(bytes: &[u8], start: usize, quote: u8, backslash_escapes: bool) -> usize {
    scan_quoted(bytes, start, quote, backslash_escapes).end
}

/// If a dollar-quote opening tag (`$tag$` or `$$`) starts at `start`, returns
/// the offset just past the matching closing tag (or end of input).
fn skip_dollar_quote(source: &str, start: usize) -> Option<usize> {
    scan_dollar_quote(source, start).map(|delimited| delimited.end)
}

fn scan_dollar_quote(source: &str, start: usize) -> Option<Delimited> {
    let bytes = source.as_bytes();
    let mut index = start + 1;
    if bytes
        .get(index)
        .is_some_and(|&byte| is_word_start(byte) && byte < 0x80)
    {
        while bytes
            .get(index)
            .is_some_and(|&byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            index += 1;
        }
    }
    if bytes.get(index) != Some(&b'$') {
        return None;
    }
    let tag = &source[start..=index];
    let body_start = index + 1;
    Some(match source[body_start..].find(tag) {
        Some(position) => Delimited {
            end: body_start + position + tag.len(),
            closed: true,
        },
        None => Delimited {
            end: source.len(),
            closed: false,
        },
    })
}

fn trim_range(source: &str, start: usize, end: usize) -> Range<usize> {
    let slice = &source[start..end];
    let trimmed = slice.trim();
    let leading = slice.len() - slice.trim_start().len();
    start + leading..start + leading + trimmed.len()
}

fn push_span(spans: &mut Vec<StatementSpan>, source: &str, start: usize, end: usize) {
    let range = trim_range(source, start, end);
    if !range.is_empty() {
        spans.push(StatementSpan { range });
    }
}

/// Skips the comments that sit on the same line right after a `;`. They belong
/// to the finished statement's trailing gap rather than to the next statement.
fn skip_trailing_comments(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    loop {
        while bytes
            .get(index)
            .is_some_and(|&byte| byte == b' ' || byte == b'\t')
        {
            index += 1;
        }
        match (bytes.get(index), bytes.get(index + 1)) {
            (Some(b'-'), Some(b'-')) => return skip_line_comment(bytes, index),
            (Some(b'/'), Some(b'*')) => index = skip_block_comment(bytes, index),
            _ => return index,
        }
    }
}

pub fn split_statements(source: &str) -> Vec<StatementSpan> {
    let bytes = source.as_bytes();
    let mut spans = Vec::new();
    let mut statement_start = 0;
    let mut has_content = false;
    let mut atomic_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut leading_word: Option<String> = None;
    let mut previous_word: Option<String> = None;
    let mut index = 0;

    while index < bytes.len() {
        let byte = bytes[index];
        match byte {
            b if b.is_ascii_whitespace() => index += 1,
            b'-' if bytes.get(index + 1) == Some(&b'-') => {
                index = skip_line_comment(bytes, index);
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index = skip_block_comment(bytes, index);
            }
            // Only CREATE statements may hold semicolons inside parentheses (CREATE RULE ... DO ALSO
            // (a; b)). Anywhere else an unbalanced `(` must not swallow the following statements.
            b';' if atomic_depth == 0
                && (paren_depth == 0 || leading_word.as_deref() != Some("CREATE")) =>
            {
                if has_content {
                    push_span(&mut spans, source, statement_start, index);
                }
                index = skip_trailing_comments(bytes, index + 1);
                statement_start = index;
                has_content = false;
                paren_depth = 0;
                leading_word = None;
                previous_word = None;
            }
            _ => {
                has_content = true;
                let mut word = None;
                match byte {
                    b'\'' => index = skip_quoted(bytes, index, b'\'', false),
                    b'"' => index = skip_quoted(bytes, index, b'"', false),
                    b'$' => {
                        index = skip_dollar_quote(source, index).unwrap_or(index + 1);
                    }
                    b'e' | b'E' if bytes.get(index + 1) == Some(&b'\'') => {
                        index = skip_quoted(bytes, index + 1, b'\'', true);
                    }
                    b'(' => {
                        paren_depth += 1;
                        index += 1;
                    }
                    b')' => {
                        paren_depth = paren_depth.saturating_sub(1);
                        index += 1;
                    }
                    b if is_word_start(b) => {
                        let word_end = bytes[index..]
                            .iter()
                            .position(|&candidate| !is_word_byte(candidate))
                            .map_or(bytes.len(), |position| index + position);
                        word = Some(source[index..word_end].to_ascii_uppercase());
                        index = word_end;
                    }
                    _ => index += 1,
                }
                if let Some(word) = &word {
                    if leading_word.is_none() {
                        leading_word = Some(word.clone());
                    }
                    if atomic_depth > 0 {
                        match word.as_str() {
                            "CASE" => atomic_depth += 1,
                            "END" => atomic_depth -= 1,
                            _ => {}
                        }
                    } else if word == "ATOMIC" && previous_word.as_deref() == Some("BEGIN") {
                        atomic_depth = 1;
                    }
                }
                previous_word = word;
            }
        }
    }

    if has_content {
        push_span(&mut spans, source, statement_start, source.len());
    }
    spans
}

/// Offset of the `;` terminating `span`, if the statement has one.
pub(crate) fn terminator_offset(source: &str, span: &StatementSpan) -> Option<usize> {
    let rest = &source[span.range.end..];
    let skipped = rest.len() - rest.trim_start().len();
    (rest.as_bytes().get(skipped) == Some(&b';')).then_some(span.range.end + skipped)
}

fn contains_blank_line(text: &str) -> bool {
    let mut seen_newline = false;
    for character in text.chars() {
        match character {
            '\n' => {
                if seen_newline {
                    return true;
                }
                seen_newline = true;
            }
            ' ' | '\t' | '\r' => {}
            _ => seen_newline = false,
        }
    }
    false
}

pub fn statement_at(source: &str, offset: usize) -> Option<StatementSpan> {
    let mut offset = offset.min(source.len());
    while !source.is_char_boundary(offset) {
        offset -= 1;
    }
    let spans = split_statements(source);

    let covering = spans.iter().find(|span| {
        let cover_end = terminator_offset(source, span).unwrap_or(span.range.end);
        span.range.start <= offset && offset <= cover_end
    });
    if let Some(span) = covering {
        return Some(span.clone());
    }

    let preceding = spans.iter().rev().find(|span| {
        let after_end = terminator_offset(source, span).map_or(span.range.end, |end| end + 1);
        after_end <= offset
    });
    if let Some(span) = preceding {
        let after_end = terminator_offset(source, span).map_or(span.range.end, |end| end + 1);
        if !contains_blank_line(&source[after_end..offset]) {
            return Some(span.clone());
        }
    }

    spans
        .iter()
        .find(|span| span.range.start > offset)
        .filter(|span| !contains_blank_line(&source[offset..span.range.start]))
        .cloned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LexKind {
    Word,
    QuotedIdentifier,
    StringLiteral,
    DollarQuoted,
    Comment,
    Punctuation,
    Number,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LexToken {
    pub(crate) kind: LexKind,
    pub(crate) range: Range<usize>,
    /// False for runs that reach end of input without their closing delimiter,
    /// and for line comments, which end at the line break rather than a delimiter.
    pub(crate) closed: bool,
}

/// The exact text of every literal, dollar-quoted body, quoted identifier and comment,
/// in source order. Formatting must leave this list unchanged.
pub fn protected_tokens(source: &str) -> Vec<String> {
    lex(source)
        .into_iter()
        .filter(|token| {
            matches!(
                token.kind,
                LexKind::StringLiteral
                    | LexKind::DollarQuoted
                    | LexKind::QuotedIdentifier
                    | LexKind::Comment
            )
        })
        .map(|token| source[token.range].to_string())
        .collect()
}

/// Tokenizes with the same delimiter rules as `split_statements`.
pub(crate) fn lex(source: &str) -> Vec<LexToken> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        let (kind, delimited) = lex_token(source, index, byte);
        tokens.push(LexToken {
            kind,
            range: index..delimited.end,
            closed: delimited.closed,
        });
        index = delimited.end;
    }
    tokens
}

fn lex_token(source: &str, start: usize, byte: u8) -> (LexKind, Delimited) {
    let bytes = source.as_bytes();
    let next = bytes.get(start + 1).copied();
    let plain = |end| Delimited { end, closed: true };
    match byte {
        b'-' if next == Some(b'-') => (
            LexKind::Comment,
            Delimited {
                end: skip_line_comment(bytes, start),
                closed: false,
            },
        ),
        b'/' if next == Some(b'*') => (LexKind::Comment, scan_block_comment(bytes, start)),
        b'\'' => (
            LexKind::StringLiteral,
            scan_quoted(bytes, start, b'\'', false),
        ),
        b'"' => (
            LexKind::QuotedIdentifier,
            scan_quoted(bytes, start, b'"', false),
        ),
        b'$' => match scan_dollar_quote(source, start) {
            Some(delimited) => (LexKind::DollarQuoted, delimited),
            None => (LexKind::Punctuation, plain(start + 1)),
        },
        b'e' | b'E' if next == Some(b'\'') => (
            LexKind::StringLiteral,
            scan_quoted(bytes, start + 1, b'\'', true),
        ),
        byte if is_word_start(byte) => (LexKind::Word, plain(word_end(bytes, start))),
        byte if byte.is_ascii_digit() => (LexKind::Number, plain(number_end(bytes, start))),
        _ => (LexKind::Punctuation, plain(start + 1)),
    }
}

fn word_end(bytes: &[u8], start: usize) -> usize {
    bytes
        .get(start..)
        .unwrap_or_default()
        .iter()
        .position(|&byte| !is_word_byte(byte))
        .map_or(bytes.len(), |position| start + position)
}

fn number_end(bytes: &[u8], start: usize) -> usize {
    bytes
        .get(start..)
        .unwrap_or_default()
        .iter()
        .position(|&byte| !(byte.is_ascii_alphanumeric() || byte == b'_'))
        .map_or(bytes.len(), |position| start + position)
}

/// Uppercased first keyword, skipping whitespace, comments and opening parentheses.
pub fn leading_keyword(statement: &str) -> Option<String> {
    let bytes = statement.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b if b.is_ascii_whitespace() || b == b'(' => index += 1,
            b'-' if bytes.get(index + 1) == Some(&b'-') => {
                index = skip_line_comment(bytes, index);
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index = skip_block_comment(bytes, index);
            }
            _ => break,
        }
    }
    let keyword: String = statement[index..]
        .chars()
        .take_while(|character| character.is_ascii_alphabetic() || *character == '_')
        .collect();
    (!keyword.is_empty()).then(|| keyword.to_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(source: &str) -> Vec<&str> {
        split_statements(source)
            .iter()
            .map(|span| span.text(source))
            .collect()
    }

    #[test]
    fn protected_tokens_lists_literals_bodies_identifiers_and_comments_in_order() {
        let source = "select E'\\n', 'it''s', \"MixedCase\" -- c\n/* a /* b */ c */ $$ x $$ from t";
        assert_eq!(
            protected_tokens(source),
            vec![
                "E'\\n'",
                "'it''s'",
                "\"MixedCase\"",
                "-- c",
                "/* a /* b */ c */",
                "$$ x $$",
            ]
        );
    }

    #[test]
    fn splits_simple_statements() {
        assert_eq!(texts("select 1; select 2;"), vec!["select 1", "select 2"]);
    }

    #[test]
    fn last_statement_without_semicolon() {
        assert_eq!(texts("select 1;\nselect 2\n"), vec!["select 1", "select 2"]);
    }

    #[test]
    fn empty_and_whitespace_input() {
        assert!(split_statements("").is_empty());
        assert!(split_statements("  \n\t ").is_empty());
    }

    #[test]
    fn semicolon_in_single_quoted_string() {
        assert_eq!(
            texts("select 'a;b'; select 2"),
            vec!["select 'a;b'", "select 2"]
        );
    }

    #[test]
    fn doubled_quote_escape_in_string() {
        assert_eq!(
            texts("select 'it''s;'; select 2"),
            vec!["select 'it''s;'", "select 2"]
        );
    }

    #[test]
    fn escape_string_backslash_quote() {
        assert_eq!(
            texts(r"select E'it\'s; ok'; select 2"),
            vec![r"select E'it\'s; ok'", "select 2"]
        );
        assert_eq!(
            texts(r"select e'a\\'; select 2"),
            vec![r"select e'a\\'", "select 2"]
        );
    }

    #[test]
    fn plain_string_backslash_is_literal() {
        assert_eq!(
            texts(r"select 'a\'; select 2"),
            vec![r"select 'a\'", "select 2"]
        );
    }

    #[test]
    fn semicolon_in_quoted_identifier() {
        assert_eq!(
            texts(r#"select "a;b", "c""d;" from t; select 2"#),
            vec![r#"select "a;b", "c""d;" from t"#, "select 2"]
        );
    }

    #[test]
    fn semicolon_in_dollar_quote() {
        let source = "select $$a;b$$; select 2";
        assert_eq!(texts(source), vec!["select $$a;b$$", "select 2"]);
    }

    #[test]
    fn tagged_dollar_quote_with_inner_double_dollar() {
        let source = "do $body$ begin select $$x;$$; end $body$; select 2";
        assert_eq!(
            texts(source),
            vec!["do $body$ begin select $$x;$$; end $body$", "select 2"]
        );
    }

    #[test]
    fn positional_parameter_is_not_dollar_quote() {
        assert_eq!(
            texts("select $1; select $2"),
            vec!["select $1", "select $2"]
        );
    }

    #[test]
    fn dollar_inside_identifier_is_not_dollar_quote() {
        assert_eq!(
            texts("select a$$b; select 2"),
            vec!["select a$$b", "select 2"]
        );
    }

    #[test]
    fn semicolon_in_line_comment() {
        assert_eq!(
            texts("select 1 -- a;b\n; select 2"),
            vec!["select 1 -- a;b", "select 2"]
        );
    }

    #[test]
    fn semicolon_in_nested_block_comment() {
        let source = "select 1 /* a; /* b; */ c; */; select 2";
        assert_eq!(
            texts(source),
            vec!["select 1 /* a; /* b; */ c; */", "select 2"]
        );
    }

    #[test]
    fn begin_atomic_block_with_case() {
        let source = "create function f() returns int language sql begin atomic \
                      select case when true then 1 else 2 end; select 3; end; select 4;";
        let parts = texts(source);
        assert_eq!(parts.len(), 2);
        assert!(parts[0].ends_with("select 3; end"));
        assert_eq!(parts[1], "select 4");
    }

    #[test]
    fn begin_atomic_is_case_insensitive_across_whitespace_and_comments() {
        let source = "create procedure p() BEGIN /* c */\n ATOMIC select 1; END; select 2";
        let parts = texts(source);
        assert_eq!(parts.len(), 2);
        assert!(parts[0].ends_with("select 1; END"));
    }

    #[test]
    fn plain_begin_is_a_transaction_statement() {
        assert_eq!(
            texts("begin; select 1; end;"),
            vec!["begin", "select 1", "end"]
        );
    }

    #[test]
    fn double_semicolon_produces_no_empty_statement() {
        assert_eq!(texts("select 1;; select 2;;"), vec!["select 1", "select 2"]);
    }

    #[test]
    fn comment_only_statements_are_dropped() {
        assert_eq!(
            texts("-- nothing\n; /* x */ ; select 1; -- trailing"),
            vec!["select 1"]
        );
    }

    #[test]
    fn leading_comment_stays_part_of_statement() {
        assert_eq!(texts("-- hi\nselect 1;"), vec!["-- hi\nselect 1"]);
    }

    #[test]
    fn unterminated_string_swallows_rest() {
        assert_eq!(
            texts("select 1; select 'abc; select 3"),
            vec!["select 1", "select 'abc; select 3"]
        );
    }

    #[test]
    fn unterminated_comment_and_dollar_quote_do_not_panic() {
        assert_eq!(texts("select 1 /* a; b"), vec!["select 1 /* a; b"]);
        assert_eq!(texts("select $x$ a; b"), vec!["select $x$ a; b"]);
        assert_eq!(texts("select E'a\\"), vec!["select E'a\\"]);
        assert_eq!(texts("select \"a; b"), vec!["select \"a; b"]);
    }

    #[test]
    fn byte_offsets_are_correct_after_multibyte_text() {
        let source = "select '😀'; select 'é';";
        let spans = split_statements(source);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].range, 0..13);
        assert_eq!(spans[1].text(source), "select 'é'");
        assert_eq!(spans[1].range, 15..26);
    }

    #[test]
    fn emoji_before_statement() {
        let source = "-- 😀\nselect 1;";
        let spans = split_statements(source);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range.end, source.len() - 1);
        assert_eq!(statement_at(source, source.len()), Some(spans[0].clone()));
    }

    fn at(source: &str, offset: usize) -> Option<&str> {
        statement_at(source, offset).map(|span| &source[span.range])
    }

    #[test]
    fn statement_at_inside_statement() {
        let source = "select 1;\nselect 22;";
        assert_eq!(at(source, 3), Some("select 1"));
        assert_eq!(at(source, 15), Some("select 22"));
    }

    #[test]
    fn statement_at_boundaries_of_a_statement() {
        let source = "select 1;\nselect 22;";
        assert_eq!(at(source, 0), Some("select 1"));
        assert_eq!(at(source, 8), Some("select 1"));
        assert_eq!(at(source, 10), Some("select 22"));
    }

    #[test]
    fn statement_at_right_after_semicolon() {
        let source = "select 1;\nselect 2;";
        assert_eq!(at(source, 9), Some("select 1"));
        assert_eq!(at(source, source.len()), Some("select 2"));
    }

    #[test]
    fn statement_at_adjacent_statements_prefers_following_one() {
        assert_eq!(at("a;b", 2), Some("b"));
    }

    #[test]
    fn statement_at_end_of_line_without_semicolon() {
        let source = "select 1;\nselect 2\n";
        assert_eq!(at(source, source.len()), Some("select 2"));
        assert_eq!(at(source, source.len() - 1), Some("select 2"));
    }

    #[test]
    fn statement_at_on_line_directly_above_statement() {
        let source = "select 1;\n\n\n-- note\nselect 2;";
        // Offset 11 is on the blank line right below the first statement's
        // gap; the comment line sits directly above the second statement.
        assert_eq!(at(source, 14), Some("-- note\nselect 2"));
        assert_eq!(at("select 1;\n\nselect 2;", 11), Some("select 2"));
    }

    #[test]
    fn statement_at_on_blank_line_between_statements_is_none() {
        let source = "select 1;\n\n\n\nselect 2;";
        assert_eq!(at(source, 11), None);
        assert_eq!(at(source, 12), Some("select 2"));
        assert_eq!(at(source, 10), Some("select 1"));
        assert_eq!(at(source, 13), Some("select 2"));
    }

    #[test]
    fn statement_at_clamps_offset_and_handles_empty() {
        assert_eq!(at("select 1;", 999), Some("select 1"));
        assert_eq!(at("", 0), None);
        assert_eq!(at("-- c\n", 2), None);
    }

    #[test]
    fn leading_keyword_skips_comments_and_parentheses() {
        assert_eq!(leading_keyword("-- c\n  (SELECT 1)"), Some("SELECT".into()));
        assert_eq!(
            leading_keyword("with x as (select 1) select * from x"),
            Some("WITH".into())
        );
        assert_eq!(
            leading_keyword("/* c */ insert into t values (1)"),
            Some("INSERT".into())
        );
        assert_eq!(
            leading_keyword("/* a /* b */ c */ ((delete from t"),
            Some("DELETE".into())
        );
    }

    #[test]
    fn leading_keyword_none_without_keyword() {
        assert_eq!(leading_keyword(""), None);
        assert_eq!(leading_keyword("  -- only comment"), None);
        assert_eq!(leading_keyword("/* unterminated"), None);
        assert_eq!(leading_keyword("1 + 1"), None);
    }

    #[test]
    fn same_line_comment_after_semicolon_belongs_to_previous_statement() {
        let source = "select 1; -- first\nselect 2;";
        let spans = split_statements(source);
        assert_eq!(texts(source), vec!["select 1", "select 2"]);
        let second_start = source.find("select 2").expect("second statement");
        assert_eq!(spans[1].range.start, second_start);
        assert_eq!(
            at(source, source.find("first").expect("comment")),
            Some("select 1")
        );
    }

    #[test]
    fn same_line_block_comment_after_semicolon_belongs_to_previous_statement() {
        let source = "select 1; /* first */ select 2;";
        assert_eq!(texts(source), vec!["select 1", "select 2"]);
    }

    #[test]
    fn semicolon_inside_parentheses_does_not_split() {
        let source = "CREATE RULE r AS ON INSERT TO t DO ALSO (INSERT INTO a VALUES (1); INSERT INTO b VALUES (2));";
        assert_eq!(texts(source), vec![&source[..source.len() - 1]]);
    }

    #[test]
    fn unbalanced_open_parenthesis_does_not_swallow_following_statements() {
        let source = "select count(*;\nselect 2;";
        assert_eq!(texts(source), vec!["select count(*", "select 2"]);
        assert_eq!(at(source, source.len()), Some("select 2"));
        assert_eq!(
            at(source, source.find("select 2").expect("second statement")),
            Some("select 2")
        );
    }

    #[test]
    fn unbalanced_open_parenthesis_in_create_does_not_panic() {
        assert_eq!(
            texts("create table t (a int; select 2"),
            vec!["create table t (a int; select 2"]
        );
    }

    #[test]
    fn unbalanced_closing_parenthesis_does_not_underflow() {
        assert_eq!(texts("select 1); select 2;"), vec!["select 1)", "select 2"]);
    }

    #[test]
    fn parentheses_inside_strings_and_comments_are_ignored() {
        assert_eq!(
            texts("select ')'; select '('; select 3"),
            vec!["select ')'", "select '('", "select 3"]
        );
        assert_eq!(
            texts("select 1 /* ( */; select 2"),
            vec!["select 1 /* ( */", "select 2"]
        );
    }

    #[test]
    fn spans_that_trim_to_nothing_are_dropped() {
        assert_eq!(
            texts("select 1;\u{a0};select 2;"),
            vec!["select 1", "select 2"]
        );
        assert!(split_statements("\u{a0}\u{a0};").is_empty());
    }

    #[test]
    fn backend_and_cases_inside_begin_atomic_do_not_change_depth() {
        let source = "create function f() returns int language sql begin atomic \
                      select backend, cases from t; end; select 2;";
        let parts = texts(source);
        assert_eq!(parts.len(), 2);
        assert!(parts[0].ends_with("select backend, cases from t; end"));
        assert_eq!(parts[1], "select 2");
    }

    #[test]
    fn non_ascii_inside_escape_string_with_escaped_quote() {
        let source = r"select E'é\'ü; x'; select 2";
        assert_eq!(texts(source), vec![r"select E'é\'ü; x'", "select 2"]);
    }

    #[test]
    fn statement_at_offset_inside_multibyte_character() {
        let source = "select 'é'; select 2";
        let inside_e_acute = source.find('é').expect("character") + 1;
        assert_eq!(
            at(source, inside_e_acute),
            at(source, source.find('é').expect("character"))
        );
        assert_eq!(at(source, inside_e_acute), Some("select 'é'"));
    }

    fn lexed(source: &str) -> Vec<(LexKind, &str)> {
        lex(source)
            .iter()
            .map(|token| (token.kind, &source[token.range.clone()]))
            .collect()
    }

    #[test]
    fn lex_classifies_tokens() {
        assert_eq!(
            lexed("select \"Q\", 'x'.5 $$b$$ -- c"),
            vec![
                (LexKind::Word, "select"),
                (LexKind::QuotedIdentifier, "\"Q\""),
                (LexKind::Punctuation, ","),
                (LexKind::StringLiteral, "'x'"),
                (LexKind::Punctuation, "."),
                (LexKind::Number, "5"),
                (LexKind::DollarQuoted, "$$b$$"),
                (LexKind::Comment, "-- c"),
            ]
        );
    }

    #[test]
    fn lex_keeps_escape_strings_and_multibyte_words_whole() {
        let source = r"E'a\'b' é 'x'";
        assert_eq!(
            lexed(source),
            vec![
                (LexKind::StringLiteral, r"E'a\'b'"),
                (LexKind::Word, "é"),
                (LexKind::StringLiteral, "'x'"),
            ]
        );
    }

    fn last_token(source: &str) -> LexToken {
        lex(source).pop().expect("token")
    }

    #[test]
    fn lex_marks_closed_and_unterminated_runs() {
        assert!(last_token("select 'a'").closed);
        assert!(!last_token("select 'abc").closed);
        assert!(!last_token("select \"a").closed);
        assert!(!last_token("select $t$ x").closed);
        assert!(!last_token("select /* x").closed);
        assert!(last_token("select /* x */").closed);
        assert!(!last_token("select 1 -- x").closed);
    }

    #[test]
    fn lex_unterminated_run_extends_to_end_of_input() {
        let source = "select 'abc; select 3";
        assert_eq!(last_token(source).range.end, source.len());
    }
}
