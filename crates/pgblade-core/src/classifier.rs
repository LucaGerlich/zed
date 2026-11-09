use sqlparser::ast::{Query, SetExpr, Statement, UtilityOption};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::keywords::Keyword;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, Tokenizer};

use crate::query::QueryClassification;
use crate::sql_split::leading_keyword;

/// Classifies a SQL statement into a `QueryClassification` category.
///
/// Uses sqlparser to parse the SQL and inspects the first statement.
/// Returns `Unknown` if parsing fails or the statement is unrecognized.
pub fn classify_sql(sql: &str) -> QueryClassification {
    let dialect = PostgreSqlDialect {};
    let statements = match Parser::parse_sql(&dialect, sql) {
        Ok(stmts) => stmts,
        Err(_) => return QueryClassification::Unknown,
    };

    let Some(statement) = statements.first() else {
        return QueryClassification::Unknown;
    };

    classify_statement(statement)
}

fn classify_statement(statement: &Statement) -> QueryClassification {
    match statement {
        // EXPLAIN ANALYZE executes its statement, so it is as risky as that statement.
        Statement::Explain {
            analyze,
            options,
            statement,
            ..
        } if explain_executes_statement(*analyze, options) => classify_statement(statement),

        Statement::Query(query) => query_classification(query),

        // Read operations
        Statement::Explain { .. }
        | Statement::ShowTables { .. }
        | Statement::ShowColumns { .. }
        | Statement::ShowVariable { .. }
        | Statement::ShowCreate { .. } => QueryClassification::Read,

        // Write operations
        Statement::Insert(_)
        | Statement::Update { .. }
        | Statement::Copy { .. }
        | Statement::Merge { .. } => QueryClassification::Write,

        // DDL that creates — classified as Write
        Statement::CreateTable { .. }
        | Statement::CreateView { .. }
        | Statement::CreateIndex(_)
        | Statement::CreateSchema { .. } => QueryClassification::Write,

        // Destructive operations
        Statement::Drop { .. }
        | Statement::Truncate { .. }
        | Statement::Delete(_)
        | Statement::AlterTable { .. }
        | Statement::AlterIndex { .. } => QueryClassification::Destructive,

        // Transaction control
        Statement::StartTransaction { .. }
        | Statement::Commit { .. }
        | Statement::Rollback { .. }
        | Statement::Savepoint { .. }
        | Statement::SetVariable { .. } => QueryClassification::TransactionControl,

        // Everything else
        _ => QueryClassification::Unknown,
    }
}

/// A query is only as read-only as its most risky part. Data-modifying CTEs and
/// `WITH ... UPDATE` / `WITH ... INSERT` forms parse as queries, so they are walked here.
fn query_classification(query: &Query) -> QueryClassification {
    // A row lock takes write locks, so it needs the same confirmation as a write.
    if !query.locks.is_empty() {
        return QueryClassification::Write;
    }
    let cte_classifications = query
        .with
        .iter()
        .flat_map(|with| with.cte_tables.iter())
        .map(|cte| query_classification(&cte.query));
    cte_classifications
        .chain(std::iter::once(set_expr_classification(&query.body)))
        .find(|classification| *classification != QueryClassification::Read)
        .unwrap_or(QueryClassification::Read)
}

fn set_expr_classification(body: &SetExpr) -> QueryClassification {
    match body {
        SetExpr::Update(statement) | SetExpr::Insert(statement) => classify_statement(statement),
        SetExpr::Query(query) => query_classification(query),
        SetExpr::SetOperation { left, right, .. } => {
            let left_classification = set_expr_classification(left);
            if left_classification == QueryClassification::Read {
                set_expr_classification(right)
            } else {
                left_classification
            }
        }
        // SELECT ... INTO creates a table, as CREATE TABLE AS does.
        SetExpr::Select(select) if select.into.is_some() => QueryClassification::Write,
        SetExpr::Select(_) | SetExpr::Values(_) | SetExpr::Table(_) => QueryClassification::Read,
    }
}

/// `EXPLAIN ANALYZE` (also written `EXPLAIN (ANALYZE ...)`) runs the explained statement.
fn explain_executes_statement(analyze: bool, options: &Option<Vec<UtilityOption>>) -> bool {
    analyze
        || options
            .iter()
            .flatten()
            .any(|option| option.name.value.eq_ignore_ascii_case("analyze"))
}

/// Whether any statement in `sql` is an UPDATE or DELETE without a WHERE clause,
/// including one nested in a CTE.
///
/// sqlparser 0.55 cannot parse data-modifying CTEs such as `WITH d AS (DELETE ...)`.
/// Text that does not parse falls back to keyword tokens and errs on the side of
/// flagging: any UPDATE or DELETE keyword counts as unbounded, except in `ON DELETE`,
/// `ON UPDATE`, `FOR UPDATE` and `FOR NO KEY UPDATE`.
pub fn is_unbounded_write(sql: &str) -> bool {
    let dialect = PostgreSqlDialect {};
    match Parser::parse_sql(&dialect, sql) {
        Ok(statements) => statements.iter().any(statement_is_unbounded_write),
        Err(_) => unparseable_is_unbounded_write(sql),
    }
}

/// Whether any statement in `sql` is a TRUNCATE, including one run by `EXPLAIN ANALYZE`.
/// Text that does not parse counts when its first word is TRUNCATE.
pub fn is_truncate(sql: &str) -> bool {
    let dialect = PostgreSqlDialect {};
    match Parser::parse_sql(&dialect, sql) {
        Ok(statements) => statements.iter().any(statement_is_truncate),
        Err(_) => leading_words(sql, 1)
            .first()
            .is_some_and(|word| word == "TRUNCATE"),
    }
}

fn statement_is_truncate(statement: &Statement) -> bool {
    match statement {
        Statement::Truncate { .. } => true,
        Statement::Explain {
            analyze,
            options,
            statement,
            ..
        } if explain_executes_statement(*analyze, options) => statement_is_truncate(statement),
        _ => false,
    }
}

fn statement_is_unbounded_write(statement: &Statement) -> bool {
    match statement {
        Statement::Update { selection, .. } => selection.is_none(),
        Statement::Delete(delete) => delete.selection.is_none(),
        Statement::Query(query) => query_contains_unbounded_write(query),
        Statement::Explain {
            analyze,
            options,
            statement,
            ..
        } if explain_executes_statement(*analyze, options) => {
            statement_is_unbounded_write(statement)
        }
        _ => false,
    }
}

fn query_contains_unbounded_write(query: &Query) -> bool {
    let in_ctes = query.with.as_ref().is_some_and(|with| {
        with.cte_tables
            .iter()
            .any(|cte| query_contains_unbounded_write(&cte.query))
    });
    in_ctes || set_expr_contains_unbounded_write(&query.body)
}

fn set_expr_contains_unbounded_write(body: &SetExpr) -> bool {
    match body {
        SetExpr::Update(statement) => statement_is_unbounded_write(statement),
        SetExpr::Query(query) => query_contains_unbounded_write(query),
        SetExpr::SetOperation { left, right, .. } => {
            set_expr_contains_unbounded_write(left) || set_expr_contains_unbounded_write(right)
        }
        _ => false,
    }
}

/// A WHERE clause cannot be trusted to bound text that does not parse, so any data-changing
/// UPDATE or DELETE keyword counts, whatever else the text contains.
fn unparseable_is_unbounded_write(sql: &str) -> bool {
    let Some(words) = uppercase_words(sql) else {
        return false;
    };
    words.iter().enumerate().any(|(index, word)| {
        (word == "UPDATE" || word == "DELETE") && !is_referential_or_locking_keyword(&words, index)
    })
}

/// `ON DELETE`, `ON UPDATE`, `FOR UPDATE` and `FOR NO KEY UPDATE` name a referential action or
/// a row lock, not a data change.
fn is_referential_or_locking_keyword(words: &[String], index: usize) -> bool {
    let preceding = |offset: usize| {
        index
            .checked_sub(offset)
            .and_then(|position| words.get(position))
            .map(String::as_str)
    };
    match preceding(1) {
        Some("ON" | "FOR") => true,
        Some("KEY") => preceding(2) == Some("NO") && preceding(3) == Some("FOR"),
        _ => false,
    }
}

/// Effect of a statement on the session's explicit transaction state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionEffect {
    None,
    /// Opens a transaction block once the statement succeeds.
    Begin,
    /// Leaves the transaction block even when the statement fails
    /// (a failed `COMMIT` rolls back).
    End,
    /// Leaves the transaction block only when the statement succeeds.
    EndOnSuccess,
    /// Rolls back to a savepoint: the transaction stays open, and is usable again after it.
    RollbackToSavepoint,
    /// `COMMIT AND CHAIN` / `ROLLBACK AND CHAIN`: the transaction ends and a new one starts
    /// at once, so the session stays in a transaction.
    Chain,
}

pub fn transaction_effect(sql: &str) -> TransactionEffect {
    let words = leading_words(sql, 5);
    let word = |index: usize| words.get(index).map(String::as_str);
    match word(0) {
        Some("BEGIN" | "START") => TransactionEffect::Begin,
        Some("ROLLBACK") if rollback_targets_savepoint(word(1), word(2)) => {
            TransactionEffect::RollbackToSavepoint
        }
        Some("COMMIT" | "END" | "ABORT" | "ROLLBACK") => end_effect(&words),
        Some("PREPARE") if word(1) == Some("TRANSACTION") => TransactionEffect::EndOnSuccess,
        _ => TransactionEffect::None,
    }
}

/// The effect of `COMMIT|END|ABORT|ROLLBACK [WORK|TRANSACTION] [AND [NO] CHAIN]`. Words are
/// the statement's leading words, upper-cased.
fn end_effect(words: &[String]) -> TransactionEffect {
    let mut index = 1;
    if matches!(
        words.get(index).map(String::as_str),
        Some("WORK" | "TRANSACTION")
    ) {
        index += 1;
    }
    match words.get(index).map(String::as_str) {
        Some("TO" | "PREPARED") => TransactionEffect::None,
        Some("AND") => match (
            words.get(index + 1).map(String::as_str),
            words.get(index + 2).map(String::as_str),
        ) {
            (Some("CHAIN"), _) => TransactionEffect::Chain,
            (Some("NO"), Some("CHAIN")) => TransactionEffect::End,
            _ => TransactionEffect::None,
        },
        _ => TransactionEffect::End,
    }
}

/// `ROLLBACK [WORK | TRANSACTION] TO [SAVEPOINT] name`.
fn rollback_targets_savepoint(second: Option<&str>, third: Option<&str>) -> bool {
    match second {
        Some("TO") => true,
        Some("WORK" | "TRANSACTION") => third == Some("TO"),
        _ => false,
    }
}

/// The command name when Postgres refuses the statement inside a transaction block.
pub fn non_transactional_command(sql: &str) -> Option<String> {
    let words = leading_words(sql, 5);
    let word = |index: usize| words.get(index).map(String::as_str);
    match word(0)? {
        "VACUUM" => Some("VACUUM".to_string()),
        "DISCARD" if word(1) == Some("ALL") => Some("DISCARD ALL".to_string()),
        verb @ ("COMMIT" | "ROLLBACK") if word(1) == Some("PREPARED") => {
            Some(format!("{verb} PREPARED"))
        }
        "ALTER" => alter_command(word(1), &significant_tokens(sql)),
        verb @ ("CREATE" | "DROP") => match word(1) {
            Some(object @ ("DATABASE" | "TABLESPACE" | "SUBSCRIPTION")) => {
                Some(format!("{verb} {object}"))
            }
            _ if index_is_concurrent(&words) => Some(format!("{verb} INDEX CONCURRENTLY")),
            _ => None,
        },
        "CLUSTER" => cluster_without_table(&significant_tokens(sql)),
        "REINDEX" => reindex_command(&significant_tokens(sql)),
        _ => None,
    }
}

fn alter_command(object: Option<&str>, tokens: &[Token]) -> Option<String> {
    match object {
        Some("SYSTEM") => Some("ALTER SYSTEM".to_string()),
        Some("SUBSCRIPTION") if refreshes_publication_with_copy(tokens) => {
            Some("ALTER SUBSCRIPTION REFRESH PUBLICATION".to_string())
        }
        _ if detaches_partition_concurrently(tokens) => {
            Some("DETACH PARTITION CONCURRENTLY".to_string())
        }
        _ => None,
    }
}

/// Position of the first `first second` word pair in the statement.
fn word_pair_position(tokens: &[Token], first: &str, second: &str) -> Option<usize> {
    tokens.windows(2).position(|pair| {
        token_word(&pair[0]).as_deref() == Some(first)
            && token_word(&pair[1]).as_deref() == Some(second)
    })
}

/// `REFRESH PUBLICATION` copies data by default, so only an explicit `copy_data = false`
/// makes it safe inside a transaction block.
fn refreshes_publication_with_copy(tokens: &[Token]) -> bool {
    if word_pair_position(tokens, "REFRESH", "PUBLICATION").is_none() {
        return false;
    }
    let copy_data_value = tokens
        .iter()
        .position(|token| token_word(token).as_deref() == Some("COPY_DATA"))
        .and_then(|position| match tokens.get(position + 1) {
            Some(Token::Eq) => tokens.get(position + 2),
            _ => None,
        });
    !option_is_disabled(copy_data_value)
}

/// `ALTER TABLE ... DETACH PARTITION ... CONCURRENTLY`; `FINALIZE` runs in a transaction.
fn detaches_partition_concurrently(tokens: &[Token]) -> bool {
    word_pair_position(tokens, "DETACH", "PARTITION").is_some_and(|position| {
        tokens
            .iter()
            .skip(position)
            .any(|token| token_word(token).as_deref() == Some("CONCURRENTLY"))
    })
}

/// `CLUSTER` without a table re-clusters every table, which Postgres refuses in a transaction.
/// The optional option list and `VERBOSE` may precede the (absent) table name.
fn cluster_without_table(tokens: &[Token]) -> Option<String> {
    let mut rest = tokens.get(1..).unwrap_or_default();
    if matches!(rest.first(), Some(Token::LParen)) {
        let closing = rest
            .iter()
            .position(|token| matches!(token, Token::RParen))?;
        rest = rest.get(closing + 1..).unwrap_or_default();
    }
    if rest.first().and_then(token_word).as_deref() == Some("VERBOSE") {
        rest = rest.get(1..).unwrap_or_default();
    }
    rest.iter()
        .all(|token| matches!(token, Token::SemiColon))
        .then(|| "CLUSTER".to_string())
}

/// `CREATE [UNIQUE] INDEX CONCURRENTLY` and `DROP INDEX CONCURRENTLY`: CONCURRENTLY directly
/// follows the INDEX keyword.
fn index_is_concurrent(words: &[String]) -> bool {
    words
        .iter()
        .take(3)
        .position(|word| word == "INDEX")
        .and_then(|index| words.get(index + 1))
        .is_some_and(|word| word == "CONCURRENTLY")
}

/// `REINDEX [ ( option, ... ) ] { INDEX | TABLE | SCHEMA | DATABASE | SYSTEM } [ CONCURRENTLY ] name`.
/// The object kind is the word right after the option list, so a table named `database` is not
/// a database reindex.
fn reindex_command(tokens: &[Token]) -> Option<String> {
    let mut position = 1;
    let mut concurrently = false;
    if matches!(tokens.get(position), Some(Token::LParen)) {
        loop {
            position += 1;
            match tokens.get(position)? {
                Token::RParen => {
                    position += 1;
                    break;
                }
                token if token_word(token).as_deref() == Some("CONCURRENTLY") => {
                    concurrently = !option_is_disabled(tokens.get(position + 1));
                }
                _ => {}
            }
        }
    }
    let kind = token_word_at(tokens, position)?;
    if token_word_at(tokens, position + 1).as_deref() == Some("CONCURRENTLY") {
        concurrently = true;
    }
    match kind.as_str() {
        "DATABASE" | "SYSTEM" => Some(format!("REINDEX {kind}")),
        "INDEX" | "TABLE" | "SCHEMA" if concurrently => Some("REINDEX CONCURRENTLY".to_string()),
        _ => None,
    }
}

/// `CONCURRENTLY` alone or with `true`, `on` or `1` is on; `false`, `off` or `0` turn it off.
fn option_is_disabled(value: Option<&Token>) -> bool {
    match value {
        Some(Token::Number(number, _)) => number == "0",
        Some(Token::SingleQuotedString(text)) => {
            matches!(text.to_ascii_uppercase().as_str(), "FALSE" | "OFF" | "0")
        }
        Some(token) => matches!(token_word(token).as_deref(), Some("FALSE" | "OFF")),
        None => false,
    }
}

/// The statement's tokens without whitespace, so punctuation keeps its position.
fn significant_tokens(sql: &str) -> Vec<Token> {
    let dialect = PostgreSqlDialect {};
    Tokenizer::new(&dialect, sql)
        .tokenize()
        .map(|tokens| {
            tokens
                .into_iter()
                .filter(|token| !matches!(token, Token::Whitespace(_)))
                .collect()
        })
        .unwrap_or_default()
}

fn token_word(token: &Token) -> Option<String> {
    match token {
        Token::Word(word) => Some(word.value.to_ascii_uppercase()),
        _ => None,
    }
}

fn token_word_at(tokens: &[Token], position: usize) -> Option<String> {
    tokens.get(position).and_then(token_word)
}

/// Whether the statement can be wrapped in `DECLARE ... CURSOR FOR` so its
/// result can be paged from the server.
pub fn is_cursor_eligible(sql: &str) -> bool {
    match leading_keyword(sql).as_deref() {
        Some("SELECT" | "VALUES" | "TABLE") => !has_top_level_into(sql),
        Some("WITH") => with_query_is_cursor_eligible(sql),
        _ => false,
    }
}

fn has_top_level_into(sql: &str) -> bool {
    let dialect = PostgreSqlDialect {};
    let Ok(tokens) = Tokenizer::new(&dialect, sql).tokenize() else {
        return true;
    };
    let mut depth = 0usize;
    for token in tokens {
        match token {
            Token::LParen => depth += 1,
            Token::RParen => depth = depth.saturating_sub(1),
            Token::Word(word) if depth == 0 && word.keyword == Keyword::INTO => return true,
            _ => {}
        }
    }
    false
}

fn with_query_is_cursor_eligible(sql: &str) -> bool {
    let dialect = PostgreSqlDialect {};
    match Parser::parse_sql(&dialect, sql) {
        Ok(statements) => match statements.as_slice() {
            [Statement::Query(query)] => query_is_cursor_eligible(query),
            _ => false,
        },
        Err(_) => false,
    }
}

fn query_is_cursor_eligible(query: &Query) -> bool {
    let ctes_eligible = query.with.as_ref().is_none_or(|with| {
        with.cte_tables
            .iter()
            .all(|cte| query_is_cursor_eligible(&cte.query))
    });
    ctes_eligible && set_expr_is_cursor_eligible(&query.body)
}

fn set_expr_is_cursor_eligible(body: &SetExpr) -> bool {
    match body {
        SetExpr::Select(select) => select.into.is_none(),
        SetExpr::Query(query) => query_is_cursor_eligible(query),
        SetExpr::SetOperation { left, right, .. } => {
            set_expr_is_cursor_eligible(left) && set_expr_is_cursor_eligible(right)
        }
        SetExpr::Values(_) | SetExpr::Table(_) => true,
        _ => false,
    }
}

/// Every uppercased word token in `sql`, in order. `None` when tokenizing fails.
fn uppercase_words(sql: &str) -> Option<Vec<String>> {
    let dialect = PostgreSqlDialect {};
    let tokens = Tokenizer::new(&dialect, sql).tokenize().ok()?;
    Some(
        tokens
            .into_iter()
            .filter_map(|token| match token {
                Token::Word(word) => Some(word.value.to_ascii_uppercase()),
                _ => None,
            })
            .collect(),
    )
}

/// Up to `count` uppercased leading words, skipping whitespace and comments.
fn leading_words(sql: &str, count: usize) -> Vec<String> {
    let dialect = PostgreSqlDialect {};
    let Ok(tokens) = Tokenizer::new(&dialect, sql).tokenize() else {
        return Vec::new();
    };
    tokens
        .into_iter()
        .filter(|token| !matches!(token, Token::Whitespace(_)))
        .map_while(|token| match token {
            Token::Word(word) => Some(word.value.to_ascii_uppercase()),
            _ => None,
        })
        .take(count)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_select_as_read() {
        assert_eq!(
            classify_sql("SELECT * FROM users"),
            QueryClassification::Read
        );
    }

    #[test]
    fn select_into_creates_a_table_and_is_a_write() {
        assert_eq!(
            classify_sql("SELECT 1 AS x INTO pgblade_tmp_select_into"),
            QueryClassification::Write
        );
        assert_eq!(
            classify_sql("SELECT * INTO TEMP scratch FROM users"),
            QueryClassification::Write
        );
        assert_eq!(
            classify_sql("SELECT id INTO merged FROM a UNION SELECT id FROM b"),
            QueryClassification::Write
        );
    }

    #[test]
    fn row_locking_selects_are_writes() {
        for sql in [
            "SELECT * FROM users WHERE id = 1 FOR UPDATE",
            "SELECT * FROM users WHERE id = 1 FOR SHARE",
            "WITH c AS (SELECT 1 AS id) SELECT * FROM c FOR UPDATE",
        ] {
            assert_eq!(classify_sql(sql), QueryClassification::Write, "{sql}");
        }
    }

    #[test]
    fn lock_strengths_the_parser_does_not_model_are_not_reads() {
        for sql in [
            "SELECT * FROM users WHERE id = 1 FOR NO KEY UPDATE",
            "SELECT * FROM users WHERE id = 1 FOR KEY SHARE",
        ] {
            assert_ne!(classify_sql(sql), QueryClassification::Read, "{sql}");
        }
    }

    #[test]
    fn lock_keywords_inside_literals_and_comments_stay_reads() {
        assert_eq!(
            classify_sql("SELECT 'FOR UPDATE', id FROM users"),
            QueryClassification::Read
        );
        assert_eq!(
            classify_sql("SELECT id FROM users -- FOR UPDATE"),
            QueryClassification::Read
        );
    }

    #[test]
    fn classifies_explain_as_read() {
        assert_eq!(classify_sql("EXPLAIN SELECT 1"), QueryClassification::Read);
    }

    #[test]
    fn classifies_insert_as_write() {
        assert_eq!(
            classify_sql("INSERT INTO users (name) VALUES ('Alice')"),
            QueryClassification::Write
        );
    }

    #[test]
    fn classifies_update_as_write() {
        assert_eq!(
            classify_sql("UPDATE users SET name = 'Bob' WHERE id = 1"),
            QueryClassification::Write
        );
    }

    #[test]
    fn classifies_create_table_as_write() {
        assert_eq!(
            classify_sql("CREATE TABLE items (id INT PRIMARY KEY)"),
            QueryClassification::Write
        );
    }

    #[test]
    fn classifies_drop_as_destructive() {
        assert_eq!(
            classify_sql("DROP TABLE users"),
            QueryClassification::Destructive
        );
    }

    #[test]
    fn classifies_delete_as_destructive() {
        assert_eq!(
            classify_sql("DELETE FROM users WHERE id = 1"),
            QueryClassification::Destructive
        );
    }

    #[test]
    fn classifies_truncate_as_destructive() {
        assert_eq!(
            classify_sql("TRUNCATE TABLE users"),
            QueryClassification::Destructive
        );
    }

    #[test]
    fn classifies_begin_as_transaction_control() {
        assert_eq!(
            classify_sql("BEGIN"),
            QueryClassification::TransactionControl
        );
    }

    #[test]
    fn classifies_commit_as_transaction_control() {
        assert_eq!(
            classify_sql("COMMIT"),
            QueryClassification::TransactionControl
        );
    }

    #[test]
    fn classifies_rollback_as_transaction_control() {
        assert_eq!(
            classify_sql("ROLLBACK"),
            QueryClassification::TransactionControl
        );
    }

    #[test]
    fn classifies_invalid_sql_as_unknown() {
        assert_eq!(
            classify_sql("NOT VALID SQL AT ALL !!!"),
            QueryClassification::Unknown
        );
    }

    #[test]
    fn classifies_empty_string_as_unknown() {
        assert_eq!(classify_sql(""), QueryClassification::Unknown);
    }

    #[test]
    fn cursor_eligibility() {
        assert!(is_cursor_eligible("SELECT 1"));
        assert!(is_cursor_eligible("  -- c\n (select 1) union (select 2)"));
        assert!(is_cursor_eligible("VALUES (1), (2)"));
        assert!(is_cursor_eligible("TABLE users"));
        assert!(is_cursor_eligible(
            "WITH x AS (SELECT 1 AS a) SELECT * FROM x"
        ));
        assert!(!is_cursor_eligible("SELECT * INTO newtable FROM t"));
        assert!(!is_cursor_eligible("UPDATE t SET a = 1 RETURNING a"));
        assert!(!is_cursor_eligible("SHOW server_version"));
        assert!(!is_cursor_eligible("EXPLAIN SELECT 1"));
        assert!(!is_cursor_eligible(
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d"
        ));
        assert!(!is_cursor_eligible(
            "WITH i AS (INSERT INTO t VALUES (1) RETURNING *) SELECT * FROM i"
        ));
        assert!(!is_cursor_eligible(
            "WITH x AS (SELECT 1) INSERT INTO t SELECT * FROM x"
        ));
        assert!(!is_cursor_eligible(
            "WITH x AS (SELECT 1) SELECT * INTO n FROM x"
        ));
    }

    #[test]
    fn transaction_effects() {
        use TransactionEffect::*;
        assert_eq!(transaction_effect("BEGIN"), Begin);
        assert_eq!(
            transaction_effect("begin isolation level serializable"),
            Begin
        );
        assert_eq!(transaction_effect("/* c */ START TRANSACTION"), Begin);
        assert_eq!(transaction_effect("COMMIT"), End);
        assert_eq!(transaction_effect("END"), End);
        assert_eq!(transaction_effect("ROLLBACK"), End);
        assert_eq!(transaction_effect("ABORT"), End);
        assert_eq!(transaction_effect("ROLLBACK WORK"), End);
        assert_eq!(
            transaction_effect("ROLLBACK TO SAVEPOINT a"),
            RollbackToSavepoint
        );
        assert_eq!(transaction_effect("ROLLBACK TO a"), RollbackToSavepoint);
        assert_eq!(
            transaction_effect("ROLLBACK WORK TO SAVEPOINT a"),
            RollbackToSavepoint
        );
        assert_eq!(transaction_effect("ROLLBACK PREPARED 'x'"), None);
        assert_eq!(transaction_effect("COMMIT PREPARED 'x'"), None);
        assert_eq!(transaction_effect("COMMIT AND NO CHAIN"), End);
        assert_eq!(transaction_effect("ROLLBACK AND NO CHAIN"), End);
        assert_eq!(transaction_effect("COMMIT AND CHAIN"), Chain);
        assert_eq!(transaction_effect("ROLLBACK AND CHAIN"), Chain);
        assert_eq!(transaction_effect("COMMIT WORK AND CHAIN"), Chain);
        assert_eq!(transaction_effect("ROLLBACK TRANSACTION AND CHAIN"), Chain);
        assert_eq!(transaction_effect("COMMIT WORK"), End);
        assert_eq!(transaction_effect("ROLLBACK"), End);
        assert_eq!(transaction_effect("PREPARE TRANSACTION 'x'"), EndOnSuccess);
        assert_eq!(transaction_effect("PREPARE stmt AS SELECT 1"), None);
        assert_eq!(transaction_effect("SELECT 1"), None);
        assert_eq!(transaction_effect(""), None);
    }

    #[test]
    fn unbounded_update_and_delete_are_detected() {
        assert!(is_unbounded_write("UPDATE t SET a = 1"));
        assert!(is_unbounded_write("DELETE FROM t"));
        assert!(!is_unbounded_write("UPDATE t SET a = 1 WHERE id = 1"));
        assert!(!is_unbounded_write("DELETE FROM t WHERE id = 1"));
    }

    #[test]
    fn unbounded_write_inside_parseable_cte_is_detected() {
        assert!(is_unbounded_write(
            "WITH x AS (SELECT 1) UPDATE t SET a = 1"
        ));
        assert!(!is_unbounded_write(
            "WITH x AS (SELECT 1) UPDATE t SET a = 1 WHERE id = x.id"
        ));
    }

    #[test]
    fn unbounded_write_inside_data_modifying_cte_is_detected() {
        assert!(is_unbounded_write(
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d"
        ));
        assert!(is_unbounded_write(
            "WITH d AS (DELETE FROM t WHERE id = 1 RETURNING *) SELECT * FROM d"
        ));
    }

    #[test]
    fn unbounded_write_is_detected_in_any_statement() {
        assert!(is_unbounded_write("SELECT 1; DELETE FROM t"));
        assert!(!is_unbounded_write("SELECT 1; DELETE FROM t WHERE id = 1"));
    }

    #[test]
    fn reads_are_not_unbounded_writes() {
        assert!(!is_unbounded_write("SELECT * FROM t"));
        assert!(!is_unbounded_write("WITH x AS (SELECT 1) SELECT * FROM x"));
    }

    #[test]
    fn cte_wrapped_writes_are_classified_as_writes() {
        assert_eq!(
            classify_sql("WITH x AS (SELECT 1) UPDATE t SET a = 1 WHERE id = 1"),
            QueryClassification::Write
        );
        assert_eq!(
            classify_sql("WITH x AS (SELECT 1) INSERT INTO t VALUES (1)"),
            QueryClassification::Write
        );
        assert_eq!(
            classify_sql("WITH x AS (SELECT 1) SELECT * FROM x"),
            QueryClassification::Read
        );
    }

    #[test]
    fn plain_explain_is_read_only() {
        assert_eq!(
            classify_sql("EXPLAIN DELETE FROM t"),
            QueryClassification::Read
        );
    }

    #[test]
    fn explain_analyze_is_classified_as_its_inner_statement() {
        assert_eq!(
            classify_sql("EXPLAIN ANALYZE DELETE FROM t"),
            QueryClassification::Destructive
        );
        assert_eq!(
            classify_sql("EXPLAIN (ANALYZE, BUFFERS) INSERT INTO t VALUES (1)"),
            QueryClassification::Write
        );
        assert_eq!(
            classify_sql("EXPLAIN ANALYZE SELECT 1"),
            QueryClassification::Read
        );
    }

    #[test]
    fn explain_analyze_unbounded_delete_is_detected() {
        assert!(is_unbounded_write("EXPLAIN ANALYZE DELETE FROM t"));
        assert!(!is_unbounded_write("EXPLAIN DELETE FROM t"));
        assert!(!is_unbounded_write(
            "EXPLAIN ANALYZE DELETE FROM t WHERE id = 1"
        ));
    }

    #[test]
    fn unparseable_delete_without_where_is_unbounded() {
        assert!(is_unbounded_write("DELETE FROM t garbage("));
        assert!(is_unbounded_write("UPDATE t SET a = 1 garbage("));
        assert!(is_unbounded_write(
            "UPDATE t SET a = 1 WHERE id = 1 garbage("
        ));
        assert!(is_unbounded_write(
            "DELETE FROM t garbage(; SELECT 1 WHERE 1=1"
        ));
    }

    #[test]
    fn unparseable_outer_where_does_not_bound_data_modifying_cte() {
        assert!(is_unbounded_write(
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d WHERE x = 1"
        ));
    }

    #[test]
    fn unparseable_locking_and_referential_keywords_are_not_writes() {
        assert!(!is_unbounded_write("SELECT * FROM t FOR UPDATE garbage("));
        assert!(!is_unbounded_write(
            "SELECT * FROM t FOR NO KEY UPDATE garbage("
        ));
        assert!(!is_unbounded_write(
            "CREATE TABLE t (id int REFERENCES u(id) ON DELETE CASCADE garbage("
        ));
        assert!(!is_unbounded_write(
            "CREATE TABLE t (id int REFERENCES u(id) ON UPDATE CASCADE garbage("
        ));
    }

    #[test]
    fn statements_that_cannot_run_in_a_transaction_block_are_detected() {
        assert_eq!(
            non_transactional_command("VACUUM t").as_deref(),
            Some("VACUUM")
        );
        assert_eq!(
            non_transactional_command("  vacuum (analyze) t").as_deref(),
            Some("VACUUM")
        );
        assert_eq!(
            non_transactional_command("CREATE DATABASE d").as_deref(),
            Some("CREATE DATABASE")
        );
        assert_eq!(
            non_transactional_command("DROP DATABASE d").as_deref(),
            Some("DROP DATABASE")
        );
        assert_eq!(
            non_transactional_command("CREATE INDEX CONCURRENTLY i ON t (a)").as_deref(),
            Some("CREATE INDEX CONCURRENTLY")
        );
        assert_eq!(
            non_transactional_command("DROP INDEX CONCURRENTLY i").as_deref(),
            Some("DROP INDEX CONCURRENTLY")
        );
        assert_eq!(
            non_transactional_command("REINDEX TABLE CONCURRENTLY t").as_deref(),
            Some("REINDEX CONCURRENTLY")
        );
        assert_eq!(
            non_transactional_command("REINDEX DATABASE d").as_deref(),
            Some("REINDEX DATABASE")
        );
        assert_eq!(
            non_transactional_command("ALTER SYSTEM SET work_mem = '4MB'").as_deref(),
            Some("ALTER SYSTEM")
        );
        assert_eq!(
            non_transactional_command("CREATE TABLESPACE ts LOCATION '/x'").as_deref(),
            Some("CREATE TABLESPACE")
        );
        assert_eq!(
            non_transactional_command("DROP TABLESPACE ts").as_deref(),
            Some("DROP TABLESPACE")
        );
    }

    #[test]
    fn session_and_replication_statements_are_refused_in_a_transaction_block() {
        let cases = [
            ("DISCARD ALL", Some("DISCARD ALL")),
            ("discard all;", Some("DISCARD ALL")),
            ("DISCARD TEMP", None),
            ("COMMIT PREPARED 'gid'", Some("COMMIT PREPARED")),
            ("ROLLBACK PREPARED 'gid'", Some("ROLLBACK PREPARED")),
            ("ROLLBACK TO SAVEPOINT s", None),
            (
                "CREATE SUBSCRIPTION s CONNECTION 'host=x' PUBLICATION p",
                Some("CREATE SUBSCRIPTION"),
            ),
            ("DROP SUBSCRIPTION s", Some("DROP SUBSCRIPTION")),
            (
                "ALTER SUBSCRIPTION s REFRESH PUBLICATION",
                Some("ALTER SUBSCRIPTION REFRESH PUBLICATION"),
            ),
            (
                "ALTER SUBSCRIPTION s REFRESH PUBLICATION WITH (copy_data = true)",
                Some("ALTER SUBSCRIPTION REFRESH PUBLICATION"),
            ),
            (
                "ALTER SUBSCRIPTION s REFRESH PUBLICATION WITH (copy_data = false)",
                None,
            ),
            ("ALTER SUBSCRIPTION s SET PUBLICATION p", None),
            ("CLUSTER", Some("CLUSTER")),
            ("CLUSTER (VERBOSE)", Some("CLUSTER")),
            ("CLUSTER VERBOSE;", Some("CLUSTER")),
            ("CLUSTER t", None),
            (
                "ALTER TABLE parent DETACH PARTITION child CONCURRENTLY",
                Some("DETACH PARTITION CONCURRENTLY"),
            ),
            ("ALTER TABLE parent DETACH PARTITION child FINALIZE", None),
        ];
        for (sql, expected) in cases {
            assert_eq!(
                non_transactional_command(sql).as_deref(),
                expected,
                "classification of {sql:?}"
            );
        }
    }

    #[test]
    fn reindex_forms_are_classified_by_their_object_kind_and_options() {
        assert_eq!(
            non_transactional_command("REINDEX (CONCURRENTLY) TABLE t").as_deref(),
            Some("REINDEX CONCURRENTLY")
        );
        assert_eq!(
            non_transactional_command("REINDEX (VERBOSE, CONCURRENTLY) INDEX i").as_deref(),
            Some("REINDEX CONCURRENTLY")
        );
        assert_eq!(
            non_transactional_command("REINDEX (VERBOSE) DATABASE d").as_deref(),
            Some("REINDEX DATABASE")
        );
        assert_eq!(
            non_transactional_command("REINDEX SYSTEM").as_deref(),
            Some("REINDEX SYSTEM")
        );
        assert_eq!(
            non_transactional_command("REINDEX (CONCURRENTLY true) TABLE t").as_deref(),
            Some("REINDEX CONCURRENTLY")
        );
        assert_eq!(
            non_transactional_command("REINDEX (CONCURRENTLY false) TABLE t"),
            None
        );
        assert_eq!(
            non_transactional_command("REINDEX (CONCURRENTLY off) INDEX i"),
            None
        );
        assert_eq!(
            non_transactional_command("REINDEX (CONCURRENTLY 0) TABLE t"),
            None
        );
        assert_eq!(non_transactional_command("REINDEX TABLE database"), None);
        assert_eq!(non_transactional_command("REINDEX TABLE t"), None);
        assert_eq!(non_transactional_command("REINDEX INDEX i"), None);
    }

    #[test]
    fn chained_end_statements_are_classified_regardless_of_case_comments_and_keyword() {
        assert_eq!(
            transaction_effect("commit and chain"),
            TransactionEffect::Chain
        );
        assert_eq!(
            transaction_effect("rollback work and chain"),
            TransactionEffect::Chain
        );
        assert_eq!(
            transaction_effect("COMMIT /* note */ AND CHAIN"),
            TransactionEffect::Chain
        );
        assert_eq!(
            transaction_effect("END AND CHAIN"),
            TransactionEffect::Chain
        );
        assert_eq!(
            transaction_effect("ABORT AND CHAIN"),
            TransactionEffect::Chain
        );
        assert_eq!(
            transaction_effect("ROLLBACK WORK AND CHAIN"),
            TransactionEffect::Chain
        );
    }

    #[test]
    fn an_and_clause_other_than_chain_is_not_a_transaction_end() {
        assert_eq!(
            transaction_effect("COMMIT AND NO CHAIN"),
            TransactionEffect::End
        );
        assert_eq!(transaction_effect("COMMIT AND"), TransactionEffect::None);
        assert_eq!(
            transaction_effect("COMMIT AND FOO"),
            TransactionEffect::None
        );
        assert_eq!(
            transaction_effect("ROLLBACK AND NO"),
            TransactionEffect::None
        );
    }

    #[test]
    fn quoted_and_lowercase_reindex_concurrently_values_are_read_like_the_server() {
        assert_eq!(
            non_transactional_command("REINDEX (CONCURRENTLY 'false') TABLE t"),
            None
        );
        assert_eq!(
            non_transactional_command("REINDEX (CONCURRENTLY 'OFF') INDEX i"),
            None
        );
        assert_eq!(
            non_transactional_command("REINDEX (concurrently false) table t"),
            None
        );
        assert_eq!(
            non_transactional_command("reindex (concurrently 'true') table t").as_deref(),
            Some("REINDEX CONCURRENTLY")
        );
    }

    #[test]
    fn ordinary_statements_are_not_flagged_as_non_transactional() {
        assert_eq!(non_transactional_command("SELECT 1"), None);
        assert_eq!(non_transactional_command("CREATE INDEX i ON t (a)"), None);
        assert_eq!(non_transactional_command("REINDEX INDEX i"), None);
        assert_eq!(
            non_transactional_command("ALTER TABLE t ADD COLUMN c int"),
            None
        );
        assert_eq!(
            non_transactional_command("CREATE DATABASE"),
            Some("CREATE DATABASE".to_string())
        );
    }
}
