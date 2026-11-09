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

#[cfg(test)]
mod tests {
    use super::{quote_identifier, string_literal};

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
