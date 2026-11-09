use pgblade_core::sql_split::{protected_tokens, split_statements};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatRefusal {
    ChangesProtectedText,
    ChangesStatementCount,
}

impl std::fmt::Display for FormatRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ChangesProtectedText => {
                formatter.write_str("Formatting would change this statement")
            }
            Self::ChangesStatementCount => {
                formatter.write_str("Formatting would change the number of statements")
            }
        }
    }
}

/// Formats one statement, refusing when the result would alter protected text.
pub fn format_statement(text: &str) -> Result<String, FormatRefusal> {
    let options = sqlformat::FormatOptions {
        indent: sqlformat::Indent::Spaces(4),
        uppercase: true,
        lines_between_queries: 2,
    };
    let formatted = sqlformat::format(text, &sqlformat::QueryParams::None, options);

    if protected_tokens(text) != protected_tokens(&formatted) {
        return Err(FormatRefusal::ChangesProtectedText);
    }
    if split_statements(text).len() != split_statements(&formatted).len() {
        return Err(FormatRefusal::ChangesStatementCount);
    }
    Ok(formatted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn formatted(text: &str) -> String {
        format_statement(text).expect("statement should format")
    }

    #[test]
    fn plain_select_is_formatted() {
        let output = formatted("select a, b from t where x = 1");
        assert_ne!(output, "select a, b from t where x = 1");
        assert!(output.contains("SELECT"));
        assert!(output.contains("FROM"));
    }

    // sqlformat reflows dollar-quoted bodies, so the statement is refused and the
    // buffer keeps the body byte-for-byte.
    #[test]
    fn dollar_quoted_body_with_odd_spacing_is_refused() {
        let input =
            "CREATE FUNCTION f() RETURNS int AS $$   begin   return  1;  end   $$ LANGUAGE plpgsql";
        assert_eq!(
            format_statement(input),
            Err(FormatRefusal::ChangesProtectedText)
        );
    }

    #[test]
    fn tagged_dollar_quoted_body_is_refused() {
        let input = "CREATE FUNCTION g() RETURNS int AS $body$  select   1  $body$ LANGUAGE sql";
        assert_eq!(
            format_statement(input),
            Err(FormatRefusal::ChangesProtectedText)
        );
    }

    #[test]
    fn escape_string_with_newline_is_unchanged() {
        assert!(formatted("select E'\\n', 1 from t").contains("E'\\n'"));
    }

    #[test]
    fn doubled_quote_in_string_is_unchanged() {
        assert!(formatted("select 'it''s', 2 from t").contains("'it''s'"));
    }

    #[test]
    fn mixed_case_quoted_identifier_is_unchanged() {
        assert!(formatted("select \"MixedCase\" from t").contains("\"MixedCase\""));
    }

    #[test]
    fn line_comment_is_unchanged() {
        assert!(formatted("select 1 -- keep me\nfrom t").contains("-- keep me"));
    }

    // sqlformat rewrites the nested comment to `still * /`, a regression case for the check.
    #[test]
    fn nested_block_comment_is_refused_by_formatter() {
        assert_eq!(
            format_statement("select /* outer /* inner */ still */ 1 from t"),
            Err(FormatRefusal::ChangesProtectedText)
        );
    }

    #[test]
    fn multiline_block_comment_reflow_is_refused() {
        assert_eq!(
            format_statement("select\n  1 /* a\n   b */ , 2"),
            Err(FormatRefusal::ChangesProtectedText)
        );
    }

    #[test]
    fn refusal_message_matches_brief() {
        assert_eq!(
            FormatRefusal::ChangesProtectedText.to_string(),
            "Formatting would change this statement"
        );
    }
}
