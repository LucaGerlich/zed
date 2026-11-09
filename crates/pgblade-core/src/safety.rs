use crate::classifier::{classify_sql, is_truncate, is_unbounded_write};
use crate::connection::Environment;
use crate::query::QueryClassification;

const TRUNCATE_REASON: &str = "TRUNCATE removes every row";
const UNBOUNDED_WRITE_REASON: &str = "UPDATE/DELETE without WHERE affects every row";
const PRODUCTION_WRITE_REASON: &str = "Writing to a production database";
const NON_SQL_MULTI_STATEMENT_REASON: &str =
    "Running multiple statements extracted from a non-SQL file";

/// A statement batch that must be confirmed before it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmationRequest {
    pub reason: String,
    pub statements: Vec<String>,
}

/// Returns the confirmation a batch needs, listing each statement that triggered any rule once,
/// in the original order.
///
/// Every rule is evaluated and every applicable reason is joined with `"; "`. TRUNCATE always
/// needs confirmation, on every environment. Unbounded UPDATE/DELETE always needs confirmation.
/// On production, anything that is not a read or transaction control (including unparseable
/// text) needs confirmation too.
pub fn confirmation_needed(
    statements: &[String],
    environment: Environment,
) -> Option<ConfirmationRequest> {
    let mut flagged: Vec<String> = Vec::new();
    let mut has_truncate = false;
    let mut has_unbounded = false;
    let mut has_production_write = false;

    for statement in statements {
        let truncate = is_truncate(statement);
        let unbounded = is_unbounded_write(statement);
        let production_write = environment.is_production()
            && matches!(
                classify_sql(statement),
                QueryClassification::Write
                    | QueryClassification::Destructive
                    | QueryClassification::Unknown
            );
        has_truncate |= truncate;
        has_unbounded |= unbounded;
        has_production_write |= production_write;
        if truncate || unbounded || production_write {
            flagged.push(statement.clone());
        }
    }

    if flagged.is_empty() {
        return None;
    }
    let mut reasons: Vec<&str> = Vec::new();
    if has_truncate {
        reasons.push(TRUNCATE_REASON);
    }
    if has_unbounded {
        reasons.push(UNBOUNDED_WRITE_REASON);
    }
    if has_production_write {
        reasons.push(PRODUCTION_WRITE_REASON);
    }
    Some(ConfirmationRequest {
        reason: reasons.join("; "),
        statements: flagged,
    })
}

/// Like [`confirmation_needed`], but a batch extracted from a non-SQL buffer that holds more
/// than one statement always needs confirmation. Every statement is listed in that case, so the
/// user sees exactly what would run. When a risk rule also applies, the reason names both.
pub fn run_confirmation(
    statements: &[String],
    environment: Environment,
    from_non_sql_buffer: bool,
) -> Option<ConfirmationRequest> {
    if from_non_sql_buffer && statements.len() > 1 {
        let reason = match confirmation_needed(statements, environment) {
            Some(risk) => format!("{NON_SQL_MULTI_STATEMENT_REASON} \u{2014} {}", risk.reason),
            None => NON_SQL_MULTI_STATEMENT_REASON.to_string(),
        };
        return Some(ConfirmationRequest {
            reason,
            statements: statements.to_vec(),
        });
    }
    confirmation_needed(statements, environment)
}

/// The safety verdict for a query given the current write policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafetyLevel {
    /// Query is safe to execute without confirmation.
    Safe,
    /// Query requires explicit user confirmation before execution.
    RequiresConfirmation,
    /// Query is blocked and cannot execute under current policy.
    Blocked,
}

/// The active write policy for the current session/connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WritePolicy {
    /// No writes allowed. Production default.
    ReadOnly,
    /// Writes require confirmation dialog.
    ConfirmWrites,
    /// All queries allowed without extra friction.
    AllowAll,
}

/// Evaluate the safety level for a query given its classification and the active write policy.
///
/// This is advisory — not a security boundary. The execution layer should also
/// use database-level protections (e.g., read-only transactions) where possible.
pub fn evaluate_safety(classification: QueryClassification, policy: WritePolicy) -> SafetyLevel {
    match policy {
        WritePolicy::AllowAll => SafetyLevel::Safe,

        WritePolicy::ReadOnly => match classification {
            QueryClassification::Read | QueryClassification::TransactionControl => {
                SafetyLevel::Safe
            }
            _ => SafetyLevel::Blocked,
        },

        WritePolicy::ConfirmWrites => match classification {
            QueryClassification::Read | QueryClassification::TransactionControl => {
                SafetyLevel::Safe
            }
            QueryClassification::Write | QueryClassification::Unknown => {
                SafetyLevel::RequiresConfirmation
            }
            QueryClassification::Destructive => SafetyLevel::RequiresConfirmation,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_blocks_select_into_and_row_locks() {
        for sql in [
            "SELECT 1 AS x INTO pgblade_tmp_select_into",
            "SELECT * FROM users WHERE id = 1 FOR UPDATE",
        ] {
            assert_eq!(
                evaluate_safety(crate::classifier::classify_sql(sql), WritePolicy::ReadOnly),
                SafetyLevel::Blocked,
                "{sql}"
            );
        }
    }

    #[test]
    fn read_only_blocks_writes() {
        assert_eq!(
            evaluate_safety(QueryClassification::Write, WritePolicy::ReadOnly),
            SafetyLevel::Blocked
        );
        assert_eq!(
            evaluate_safety(QueryClassification::Destructive, WritePolicy::ReadOnly),
            SafetyLevel::Blocked
        );
        assert_eq!(
            evaluate_safety(QueryClassification::Unknown, WritePolicy::ReadOnly),
            SafetyLevel::Blocked
        );
    }

    #[test]
    fn read_only_allows_reads() {
        assert_eq!(
            evaluate_safety(QueryClassification::Read, WritePolicy::ReadOnly),
            SafetyLevel::Safe
        );
        assert_eq!(
            evaluate_safety(
                QueryClassification::TransactionControl,
                WritePolicy::ReadOnly
            ),
            SafetyLevel::Safe
        );
    }

    #[test]
    fn confirm_writes_requires_confirmation() {
        assert_eq!(
            evaluate_safety(QueryClassification::Write, WritePolicy::ConfirmWrites),
            SafetyLevel::RequiresConfirmation
        );
        assert_eq!(
            evaluate_safety(QueryClassification::Destructive, WritePolicy::ConfirmWrites),
            SafetyLevel::RequiresConfirmation
        );
    }

    #[test]
    fn confirm_writes_allows_reads() {
        assert_eq!(
            evaluate_safety(QueryClassification::Read, WritePolicy::ConfirmWrites),
            SafetyLevel::Safe
        );
    }

    #[test]
    fn allow_all_permits_everything() {
        assert_eq!(
            evaluate_safety(QueryClassification::Destructive, WritePolicy::AllowAll),
            SafetyLevel::Safe
        );
        assert_eq!(
            evaluate_safety(QueryClassification::Write, WritePolicy::AllowAll),
            SafetyLevel::Safe
        );
        assert_eq!(
            evaluate_safety(QueryClassification::Read, WritePolicy::AllowAll),
            SafetyLevel::Safe
        );
    }
    fn statements(sql: &[&str]) -> Vec<String> {
        sql.iter().map(|statement| statement.to_string()).collect()
    }

    #[test]
    fn production_read_needs_no_confirmation() {
        assert_eq!(
            confirmation_needed(&statements(&["SELECT 1"]), Environment::Production),
            None
        );
    }

    #[test]
    fn production_insert_needs_confirmation() {
        let request = confirmation_needed(
            &statements(&["INSERT INTO t VALUES (1)"]),
            Environment::Production,
        )
        .expect("insert on production needs confirmation");
        assert_eq!(request.reason, PRODUCTION_WRITE_REASON);
        assert_eq!(
            request.statements,
            statements(&["INSERT INTO t VALUES (1)"])
        );
    }

    #[test]
    fn development_unbounded_delete_needs_confirmation() {
        let request =
            confirmation_needed(&statements(&["DELETE FROM t"]), Environment::Development)
                .expect("unbounded delete needs confirmation");
        assert_eq!(request.reason, UNBOUNDED_WRITE_REASON);
    }

    #[test]
    fn development_bounded_delete_needs_no_confirmation() {
        assert_eq!(
            confirmation_needed(
                &statements(&["DELETE FROM t WHERE id = 1"]),
                Environment::Development
            ),
            None
        );
    }

    #[test]
    fn data_modifying_cte_on_development_needs_confirmation() {
        assert!(
            confirmation_needed(
                &statements(&["WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d"]),
                Environment::Development,
            )
            .is_some()
        );
    }

    #[test]
    fn unparseable_text_on_production_needs_confirmation() {
        let request = confirmation_needed(
            &statements(&["THIS IS NOT SQL ((("]),
            Environment::Production,
        )
        .expect("unparseable text on production needs confirmation");
        assert_eq!(request.reason, PRODUCTION_WRITE_REASON);
    }

    #[test]
    fn transaction_control_on_production_needs_no_confirmation() {
        assert_eq!(
            confirmation_needed(&statements(&["BEGIN", "COMMIT"]), Environment::Production),
            None
        );
    }

    #[test]
    fn mixed_batch_lists_only_offending_statements() {
        let request = confirmation_needed(
            &statements(&[
                "SELECT 1",
                "INSERT INTO t VALUES (1)",
                "DELETE FROM t WHERE id = 1",
            ]),
            Environment::Production,
        )
        .expect("batch with a write on production needs confirmation");
        assert_eq!(
            request.statements,
            statements(&["INSERT INTO t VALUES (1)", "DELETE FROM t WHERE id = 1"])
        );
    }

    #[test]
    fn non_sql_multiple_statements_always_need_confirmation() {
        let request = run_confirmation(
            &statements(&["SELECT 1", "SELECT 2"]),
            Environment::Local,
            true,
        )
        .expect("multiple statements from a non-SQL file need confirmation");
        assert_eq!(request.reason, NON_SQL_MULTI_STATEMENT_REASON);
        assert_eq!(request.statements, statements(&["SELECT 1", "SELECT 2"]));
    }

    #[test]
    fn non_sql_single_statement_follows_normal_policy() {
        assert_eq!(
            run_confirmation(&statements(&["SELECT 1"]), Environment::Local, true),
            None
        );
    }

    #[test]
    fn sql_multiple_statements_follow_normal_policy() {
        assert_eq!(
            run_confirmation(
                &statements(&["SELECT 1", "SELECT 2"]),
                Environment::Local,
                false
            ),
            None
        );
    }

    #[test]
    fn production_cte_insert_needs_confirmation() {
        assert!(
            confirmation_needed(
                &statements(&["WITH x AS (SELECT 1) INSERT INTO t VALUES (1)"]),
                Environment::Production,
            )
            .is_some()
        );
    }

    #[test]
    fn development_explain_analyze_delete_needs_confirmation() {
        let request = confirmation_needed(
            &statements(&["EXPLAIN ANALYZE DELETE FROM t"]),
            Environment::Development,
        )
        .expect("EXPLAIN ANALYZE executes the delete and needs confirmation");
        assert_eq!(request.reason, UNBOUNDED_WRITE_REASON);
    }

    #[test]
    fn production_explain_analyze_select_needs_no_confirmation() {
        assert_eq!(
            confirmation_needed(
                &statements(&["EXPLAIN ANALYZE SELECT 1"]),
                Environment::Production
            ),
            None
        );
    }

    #[test]
    fn production_plain_explain_needs_no_confirmation() {
        assert_eq!(
            confirmation_needed(
                &statements(&["EXPLAIN DELETE FROM t"]),
                Environment::Production
            ),
            None
        );
    }

    #[test]
    fn development_unparseable_delete_needs_confirmation() {
        assert!(
            confirmation_needed(
                &statements(&["DELETE FROM t garbage("]),
                Environment::Development
            )
            .is_some()
        );
    }

    #[test]
    fn non_sql_multi_statement_reason_combines_with_risk_reason() {
        let request = run_confirmation(
            &statements(&["INSERT INTO t VALUES (1)", "SELECT 1"]),
            Environment::Production,
            true,
        )
        .expect("non-SQL multi-statement batch needs confirmation");
        assert_eq!(
            request.reason,
            "Running multiple statements extracted from a non-SQL file \u{2014} Writing to a production database"
        );
        assert_eq!(
            request.statements,
            statements(&["INSERT INTO t VALUES (1)", "SELECT 1"])
        );
    }

    #[test]
    fn development_cte_delete_with_outer_where_needs_confirmation() {
        assert!(
            confirmation_needed(
                &statements(&["WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d WHERE x = 1"]),
                Environment::Development,
            )
            .is_some()
        );
    }

    #[test]
    fn development_unparseable_for_update_needs_no_confirmation() {
        assert_eq!(
            confirmation_needed(
                &statements(&["SELECT * FROM t FOR UPDATE garbage("]),
                Environment::Development
            ),
            None
        );
    }

    #[test]
    fn development_unparseable_on_delete_cascade_needs_no_confirmation() {
        assert_eq!(
            confirmation_needed(
                &statements(&[
                    "CREATE TABLE t (id int REFERENCES u(id) ON DELETE CASCADE garbage("
                ]),
                Environment::Development
            ),
            None
        );
    }

    #[test]
    fn development_truncate_needs_confirmation() {
        let request = confirmation_needed(
            &statements(&["TRUNCATE public.users"]),
            Environment::Development,
        )
        .expect("truncate needs confirmation");
        assert_eq!(request.reason, TRUNCATE_REASON);
        assert_eq!(request.statements, statements(&["TRUNCATE public.users"]));
    }

    #[test]
    fn development_truncate_with_cascade_needs_confirmation() {
        let request = confirmation_needed(
            &statements(&["TRUNCATE a, b CASCADE"]),
            Environment::Development,
        )
        .expect("truncate cascade needs confirmation");
        assert_eq!(request.reason, TRUNCATE_REASON);
    }

    #[test]
    fn truncate_needs_confirmation_on_every_environment() {
        for environment in [
            Environment::Development,
            Environment::Staging,
            Environment::Production,
        ] {
            assert!(
                confirmation_needed(&statements(&["TRUNCATE t"]), environment).is_some(),
                "truncate must be confirmed on {environment:?}"
            );
        }
    }

    #[test]
    fn explain_analyze_truncate_needs_confirmation() {
        assert_eq!(
            confirmation_needed(
                &statements(&["EXPLAIN ANALYZE TRUNCATE t"]),
                Environment::Development
            )
            .map(|request| request.reason),
            Some(TRUNCATE_REASON.to_string())
        );
    }

    #[test]
    fn truncate_is_listed_alone_among_other_statements() {
        let request = confirmation_needed(
            &statements(&["SELECT 1", "TRUNCATE t", "DELETE FROM u WHERE id = 1"]),
            Environment::Development,
        )
        .expect("truncate needs confirmation");
        assert_eq!(request.reason, TRUNCATE_REASON);
        assert_eq!(request.statements, statements(&["TRUNCATE t"]));
    }

    #[test]
    fn truncate_and_unbounded_write_are_listed_together_in_order() {
        let request = confirmation_needed(
            &statements(&[
                "UPDATE t SET x = 1",
                "SELECT 1",
                "TRUNCATE t",
                "DELETE FROM u",
            ]),
            Environment::Development,
        )
        .expect("batch needs confirmation");
        assert_eq!(
            request.reason,
            format!("{TRUNCATE_REASON}; {UNBOUNDED_WRITE_REASON}")
        );
        assert_eq!(
            request.statements,
            statements(&["UPDATE t SET x = 1", "TRUNCATE t", "DELETE FROM u"])
        );
    }

    #[test]
    fn truncate_is_combined_with_non_sql_multi_statement_reason() {
        let request = run_confirmation(
            &statements(&["TRUNCATE t", "SELECT 1"]),
            Environment::Development,
            true,
        )
        .expect("non-sql batch needs confirmation");
        assert!(request.reason.starts_with(NON_SQL_MULTI_STATEMENT_REASON));
        assert!(request.reason.ends_with(TRUNCATE_REASON));
    }

    #[test]
    fn production_truncate_and_insert_list_both_with_both_reasons() {
        let request = confirmation_needed(
            &statements(&["TRUNCATE t", "INSERT INTO x VALUES (1)"]),
            Environment::Production,
        )
        .expect("batch needs confirmation");
        assert_eq!(
            request.reason,
            format!("{TRUNCATE_REASON}; {PRODUCTION_WRITE_REASON}")
        );
        assert_eq!(
            request.statements,
            statements(&["TRUNCATE t", "INSERT INTO x VALUES (1)"])
        );
    }

    #[test]
    fn production_unbounded_delete_and_insert_list_both_with_both_reasons() {
        let request = confirmation_needed(
            &statements(&["DELETE FROM t", "INSERT INTO x VALUES (1)"]),
            Environment::Production,
        )
        .expect("batch needs confirmation");
        assert_eq!(
            request.reason,
            format!("{UNBOUNDED_WRITE_REASON}; {PRODUCTION_WRITE_REASON}")
        );
        assert_eq!(
            request.statements,
            statements(&["DELETE FROM t", "INSERT INTO x VALUES (1)"])
        );
    }

    #[test]
    fn development_truncate_and_insert_list_only_truncate() {
        let request = confirmation_needed(
            &statements(&["TRUNCATE t", "INSERT INTO x VALUES (1)"]),
            Environment::Development,
        )
        .expect("truncate needs confirmation");
        assert_eq!(request.reason, TRUNCATE_REASON);
        assert_eq!(request.statements, statements(&["TRUNCATE t"]));
    }

    #[test]
    fn non_sql_batch_combines_prefix_with_every_applicable_reason() {
        let request = run_confirmation(
            &statements(&["TRUNCATE t", "INSERT INTO x VALUES (1)"]),
            Environment::Production,
            true,
        )
        .expect("non-sql batch needs confirmation");
        assert_eq!(
            request.reason,
            format!(
                "{NON_SQL_MULTI_STATEMENT_REASON} \u{2014} {TRUNCATE_REASON}; {PRODUCTION_WRITE_REASON}"
            )
        );
    }
}
