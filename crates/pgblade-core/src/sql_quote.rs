/// Quote an identifier for SQL by wrapping it in double quotes and doubling any embedded quote.
pub fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Build a SQL string literal. Backslashes need an `E'...'` literal under the default
/// `standard_conforming_strings = on`, so the escape-string form is only used when one is present.
pub fn string_literal(value: &str) -> String {
    let quoted = value.replace('\'', "''");
    if value.contains('\\') {
        format!("E'{}'", quoted.replace('\\', "\\\\"))
    } else {
        format!("'{quoted}'")
    }
}

/// Reserved in PostgreSQL but usable as function or type names; quoting them keeps the
/// bare name from being read as a call or a type.
const FUNCTION_OR_TYPE_KEYWORDS: &[&str] = &[
    "authorization",
    "binary",
    "collation",
    "concurrently",
    "cross",
    "current_schema",
    "freeze",
    "full",
    "ilike",
    "inner",
    "is",
    "isnull",
    "join",
    "left",
    "like",
    "natural",
    "notnull",
    "outer",
    "overlaps",
    "right",
    "similar",
    "tablesample",
    "verbose",
];

/// PostgreSQL keywords marked "reserved" in the SQL Key Words appendix. A bare
/// name equal to one of these would not parse back as an identifier.
const RESERVED_KEYWORDS: &[&str] = &[
    "all",
    "analyse",
    "analyze",
    "and",
    "any",
    "array",
    "as",
    "asc",
    "asymmetric",
    "both",
    "case",
    "cast",
    "check",
    "collate",
    "column",
    "constraint",
    "create",
    "current_catalog",
    "current_date",
    "current_role",
    "current_time",
    "current_timestamp",
    "current_user",
    "default",
    "deferrable",
    "desc",
    "distinct",
    "do",
    "else",
    "end",
    "except",
    "false",
    "fetch",
    "for",
    "foreign",
    "from",
    "grant",
    "group",
    "having",
    "in",
    "initially",
    "intersect",
    "into",
    "lateral",
    "leading",
    "limit",
    "localtime",
    "localtimestamp",
    "not",
    "null",
    "offset",
    "on",
    "only",
    "or",
    "order",
    "placing",
    "primary",
    "references",
    "returning",
    "select",
    "session_user",
    "some",
    "symmetric",
    "system_user",
    "table",
    "then",
    "to",
    "trailing",
    "true",
    "union",
    "unique",
    "user",
    "using",
    "variadic",
    "when",
    "where",
    "window",
    "with",
];

pub fn identifier_for_insertion(name: &str) -> String {
    if is_plain_identifier(name)
        && !RESERVED_KEYWORDS.contains(&name)
        && !FUNCTION_OR_TYPE_KEYWORDS.contains(&name)
    {
        name.to_string()
    } else {
        quote_identifier(name)
    }
}

fn is_plain_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_lowercase() || byte == b'_')
        && bytes.all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'$'
        })
}

#[cfg(test)]
mod tests {
    use super::{identifier_for_insertion, quote_identifier, string_literal};

    #[test]
    fn identifier_for_insertion_keeps_plain_names_bare() {
        assert_eq!(identifier_for_insertion("users"), "users");
        assert_eq!(identifier_for_insertion("_tmp"), "_tmp");
        assert_eq!(identifier_for_insertion("col_2$x"), "col_2$x");
    }

    #[test]
    fn identifier_for_insertion_quotes_uppercase_and_spaces() {
        assert_eq!(identifier_for_insertion("Users"), "\"Users\"");
        assert_eq!(identifier_for_insertion("my table"), "\"my table\"");
        assert_eq!(identifier_for_insertion("1abc"), "\"1abc\"");
        assert_eq!(identifier_for_insertion("café"), "\"café\"");
        assert_eq!(identifier_for_insertion(""), "\"\"");
    }

    #[test]
    fn identifier_for_insertion_quotes_reserved_words() {
        assert_eq!(identifier_for_insertion("select"), "\"select\"");
        assert_eq!(identifier_for_insertion("user"), "\"user\"");
        assert_eq!(identifier_for_insertion("analyse"), "\"analyse\"");
    }

    #[test]
    fn identifier_for_insertion_doubles_embedded_quotes() {
        assert_eq!(identifier_for_insertion("x\"y"), "\"x\"\"y\"");
    }

    #[test]
    fn quote_identifier_wraps_plain_names() {
        assert_eq!(quote_identifier("users"), "\"users\"");
    }

    #[test]
    fn quote_identifier_doubles_embedded_double_quotes() {
        assert_eq!(quote_identifier("we\"ird"), "\"we\"\"ird\"");
    }

    #[test]
    fn quote_identifier_keeps_semicolons_and_spaces_inside_the_name() {
        assert_eq!(quote_identifier("a; DROP x"), "\"a; DROP x\"");
    }

    #[test]
    fn string_literal_quotes_plain_text() {
        assert_eq!(string_literal("abc"), "'abc'");
    }

    #[test]
    fn string_literal_doubles_single_quotes() {
        assert_eq!(string_literal("o'brien"), "'o''brien'");
    }

    #[test]
    fn string_literal_uses_escape_form_for_backslashes() {
        assert_eq!(string_literal("a\\b"), "E'a\\\\b'");
    }

    #[test]
    fn string_literal_doubles_quotes_and_backslashes_together() {
        assert_eq!(string_literal("a'\\b"), "E'a''\\\\b'");
    }

    #[test]
    fn string_literal_keeps_newlines_and_comment_markers_inert() {
        assert_eq!(string_literal("x\n*/ --"), "'x\n*/ --'");
    }

    #[test]
    fn string_literal_escapes_a_closing_quote_attempt() {
        assert_eq!(string_literal("x' OR '1'='1"), "'x'' OR ''1''=''1'");
    }
}

#[cfg(test)]
mod function_type_word_tests {
    use super::identifier_for_insertion;

    #[test]
    fn function_or_type_reserved_words_are_quoted() {
        for word in [
            "authorization",
            "binary",
            "collation",
            "concurrently",
            "cross",
            "current_schema",
            "freeze",
            "full",
            "ilike",
            "inner",
            "is",
            "isnull",
            "join",
            "left",
            "like",
            "natural",
            "notnull",
            "outer",
            "overlaps",
            "right",
            "similar",
            "tablesample",
            "verbose",
        ] {
            assert_eq!(
                identifier_for_insertion(word),
                format!("\"{word}\""),
                "word {word}"
            );
        }
    }
}
