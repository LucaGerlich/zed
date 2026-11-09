use std::ops::Range;

use pgblade_core::error::QueryError;
use pgblade_postgres::error_map::position_within_user_text;

/// Prefix that `explain_analyze_sql` adds to a statement.
pub const EXPLAIN_ANALYZE_PREFIX: &str = "EXPLAIN (ANALYZE, COSTS, BUFFERS, FORMAT JSON) ";

/// Prefix for an estimate-only plan. PostgreSQL does not execute the statement without ANALYZE.
pub const EXPLAIN_PREFIX: &str = "EXPLAIN (COSTS, VERBOSE, FORMAT JSON) ";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExplainMode {
    Analyze,
    Estimate,
}

impl ExplainMode {
    fn prefix(self) -> &'static str {
        match self {
            Self::Analyze => EXPLAIN_ANALYZE_PREFIX,
            Self::Estimate => EXPLAIN_PREFIX,
        }
    }

    pub fn sql(self, statement: &str) -> String {
        format!("{}{statement}", self.prefix())
    }

    /// Rebases an error from `sql` onto the statement the user wrote.
    pub fn rebase_error(self, error: QueryError) -> QueryError {
        let prefix_chars = u32::try_from(self.prefix().chars().count()).unwrap_or(u32::MAX);
        position_within_user_text(error, prefix_chars)
    }
}

pub fn explain_analyze_sql(statement: &str) -> String {
    ExplainMode::Analyze.sql(statement)
}

/// Rebases an error from `explain_analyze_sql` onto the statement the user wrote.
pub fn explain_error_in_user_text(error: QueryError) -> QueryError {
    ExplainMode::Analyze.rebase_error(error)
}

/// Server positions count characters, not bytes, so the lookup walks characters.
pub fn error_range(statement_text: &str, position: u32) -> Option<Range<usize>> {
    let index = usize::try_from(position.checked_sub(1)?).ok()?;
    let mut characters = statement_text.char_indices().skip(index);
    let (start, first) = characters.next()?;
    if !is_word_character(first) {
        return Some(start..start + first.len_utf8());
    }
    let end = characters
        .find(|(_, character)| !is_word_character(*character))
        .map_or(statement_text.len(), |(offset, _)| offset);
    Some(start..end)
}

fn is_word_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_' || character == '$'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn explain_error(position: Option<u32>) -> QueryError {
        QueryError::Postgres(Box::new(PostgresErrorDetails {
            code: "42703".to_string(),
            severity: "ERROR".to_string(),
            message: "column does not exist".to_string(),
            detail: None,
            hint: None,
            position,
        }))
    }

    fn position_of(error: &QueryError) -> Option<u32> {
        match error {
            QueryError::Postgres(details) => details.position,
            _ => None,
        }
    }

    use pgblade_core::error::PostgresErrorDetails;

    #[test]
    fn explain_error_position_is_relative_to_the_user_statement() {
        let prefix_chars =
            u32::try_from(EXPLAIN_ANALYZE_PREFIX.chars().count()).expect("prefix fits in u32");
        let statement = "SELECT nope FROM users";
        assert_eq!(
            explain_analyze_sql(statement),
            format!("{EXPLAIN_ANALYZE_PREFIX}{statement}")
        );
        let rebased = explain_error_in_user_text(explain_error(Some(prefix_chars + 8)));
        assert_eq!(position_of(&rebased), Some(8));
        let inside = explain_error_in_user_text(explain_error(Some(prefix_chars)));
        assert_eq!(position_of(&inside), None);
    }

    #[test]
    fn estimate_explain_error_position_is_relative_to_the_user_statement() {
        let prefix_chars =
            u32::try_from(EXPLAIN_PREFIX.chars().count()).expect("prefix fits in u32");
        let statement = "SELECT nope FROM users";
        assert_eq!(
            ExplainMode::Estimate.sql(statement),
            format!("{EXPLAIN_PREFIX}{statement}")
        );
        let rebased = ExplainMode::Estimate.rebase_error(explain_error(Some(prefix_chars + 8)));
        assert_eq!(position_of(&rebased), Some(8));
    }

    #[test]
    fn selects_the_word_at_the_position() {
        let text = "SELECT nope FROM users";
        assert_eq!(error_range(text, 8), Some(7..11));
        assert_eq!(
            &text[error_range(text, 8).expect("position is in range")],
            "nope"
        );
    }

    #[test]
    fn position_one_selects_the_first_token() {
        assert_eq!(error_range("SELECT 1", 1), Some(0..6));
    }

    #[test]
    fn position_on_the_last_character_selects_it() {
        assert_eq!(error_range("SELECT 1", 8), Some(7..8));
    }

    #[test]
    fn position_past_the_end_is_none() {
        assert_eq!(error_range("SELECT", 7), None);
        assert_eq!(error_range("", 1), None);
    }

    #[test]
    fn position_zero_is_none() {
        assert_eq!(error_range("SELECT 1", 0), None);
    }

    #[test]
    fn punctuation_and_whitespace_are_single_character_tokens() {
        let text = "SELECT a,b";
        assert_eq!(error_range(text, 9), Some(8..9));
        assert_eq!(error_range(text, 7), Some(6..7));
    }

    #[test]
    fn positions_count_characters_not_bytes() {
        // The two-byte character makes byte offsets differ from character positions here.
        let text = "SELECT 'ü' nope";
        let range = error_range(text, 12).expect("position is in range");
        assert_eq!(&text[range], "nope");
    }

    #[test]
    fn multi_byte_word_is_one_token() {
        let text = "SELECT 'ü' nope";
        let range = error_range(text, 9).expect("position is in range");
        assert_eq!(&text[range], "ü");
    }
}
