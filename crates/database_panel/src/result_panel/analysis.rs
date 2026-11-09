use super::*;

impl ResultPanel {
    /// Runs the performance analysis as a cancellable operation, so other runs are rejected
    /// until it finishes. The caller checks that the panel is idle before asking for confirmation.
    pub fn start_performance_analysis(
        &mut self,
        sql: String,
        session: Arc<dyn DatabaseSession>,
        runtime: Arc<Runtime>,
        cx: &mut Context<Self>,
    ) {
        if self.is_busy_or_owns_cursor() {
            self.reject_busy(cx);
            return;
        }
        let context = QueryContext {
            session,
            runtime,
            source_table: None,
            origin: QueryOrigin::User,
        };
        self.reset_view();
        let tab_id = self.allocate_tab_id();
        self.push_tab(ResultTab::new(
            tab_id,
            "Perf Analysis".to_string(),
            ResultState::Loading,
        ));
        self.begin_operation(
            &context,
            true,
            format!("Running performance analysis ({PERFORMANCE_ITERATIONS} iterations)..."),
        );
        cx.notify();

        let session = context.session.clone();
        let runtime = context.runtime.clone();
        cx.spawn(async move |this, cx| {
            let mut samples = Vec::with_capacity(PERFORMANCE_ITERATIONS);
            let mut failure = None;
            let mut cancelled = false;
            for _ in 0..PERFORMANCE_ITERATIONS {
                // A cancel requested during the previous sample stops the rest.
                if this
                    .read_with(cx, |panel, _| panel.cancel_requested())
                    .unwrap_or(true)
                {
                    cancelled = true;
                    break;
                }
                let outcome = run_on_runtime(
                    &runtime,
                    time_read_query(session.clone(), sql.clone()),
                )
                .await;
                match outcome {
                    Ok(sample) => samples.push(sample),
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
            }
            let report = match failure {
                Some(error) => format!(
                    "Performance analysis failed: {}",
                    format_query_error(&error)
                ),
                None => {
                    let report = performance_report(&sql, &samples);
                    if cancelled {
                        format!(
                            "Performance analysis cancelled after {} of {PERFORMANCE_ITERATIONS} samples.\n\n{report}",
                            samples.len()
                        )
                    } else {
                        report
                    }
                }
            };
            this.update(cx, |panel, cx| {
                panel.finish_performance_analysis(tab_id, report, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_performance_analysis(&mut self, tab_id: u64, report: String, cx: &mut Context<Self>) {
        self.end_operation(cx);
        self.set_tab_state(tab_id, ResultState::Ddl(report));
        cx.notify();
    }

    /// Execute an EXPLAIN query and display the plan. Only ANALYZE runs the statement.
    pub(crate) fn execute_explain(
        &mut self,
        mode: ExplainMode,
        sql: String,
        session: Arc<dyn DatabaseSession>,
        runtime: Arc<Runtime>,
        source: Option<(EditorRun, StatementToRun)>,
        cx: &mut Context<Self>,
    ) {
        if self.operation.is_some() {
            self.reject_busy(cx);
            return;
        }
        self.dismiss_error_highlight(cx);
        let context = QueryContext {
            session,
            runtime,
            source_table: None,
            origin: QueryOrigin::User,
        };
        self.reset_view();
        let tab_id = self.allocate_tab_id();
        self.push_tab(ResultTab::new(
            tab_id,
            "Explain".to_string(),
            ResultState::Loading,
        ));
        // Executing a statement on the user connection replaces any open cursor.
        self.cursor_owner = None;
        self.cursor = None;
        let label = match mode {
            ExplainMode::Analyze => "Running EXPLAIN ANALYZE...",
            ExplainMode::Estimate => "Running EXPLAIN...",
        };
        self.begin_operation(&context, true, label.to_string());
        cx.notify();

        let session = context.session.clone();
        let runtime = context.runtime.clone();
        cx.spawn(async move |this, cx| {
            let outcome = run_on_runtime(&runtime, async move {
                session.execute_user(&sql, PAGE_SIZE).await
            })
            .await;
            this.update(cx, |panel, cx| {
                panel.finish_explain(tab_id, outcome, mode, source, cx)
            })
            .ok();
        })
        .detach();
    }

    fn finish_explain(
        &mut self,
        tab_id: u64,
        outcome: Result<ExecutionOutcome, QueryError>,
        mode: ExplainMode,
        source: Option<(EditorRun, StatementToRun)>,
        cx: &mut Context<Self>,
    ) {
        let state = match outcome {
            Ok(ExecutionOutcome::Rows { rows, .. }) => {
                // The JSON plan is in the first column of the first row
                let plan_text = rows
                    .first()
                    .and_then(|row| row.first())
                    .map(|cell| cell.display())
                    .unwrap_or_else(|| "No plan available".to_string());
                ResultState::Explain(Arc::new(ExplainView::new(plan_text)))
            }
            Ok(ExecutionOutcome::Command { .. }) => {
                ResultState::Error("EXPLAIN returned no plan.".to_string())
            }
            Err(error) => {
                let error = mode.rebase_error(error);
                if let Some((editor_run, statement)) = source.as_ref() {
                    self.show_error_position(tab_id, Some(editor_run), statement, &error, cx);
                }
                ResultState::Error(format_query_error(&error))
            }
        };
        self.end_operation(cx);
        self.set_tab_state(tab_id, state);
        cx.notify();
    }
}

/// Times the first page of a query on the user connection, then closes its cursor.
async fn time_read_query(
    session: Arc<dyn DatabaseSession>,
    sql: String,
) -> Result<PerformanceSample, QueryError> {
    let start = std::time::Instant::now();
    let outcome = session.execute_user(&sql, PERFORMANCE_PAGE_SIZE).await?;
    let elapsed_micros = start.elapsed().as_micros();

    // Plain queries keep a server-side cursor open until it is closed.
    if let ExecutionOutcome::Rows {
        cursor: Some(token),
        ..
    } = &outcome
    {
        session.close_cursor(*token).await?;
    }

    Ok(match outcome {
        ExecutionOutcome::Rows { rows, has_more, .. } => PerformanceSample {
            elapsed_micros,
            rows_returned: rows.len(),
            has_more,
        },
        ExecutionOutcome::Command { .. } => PerformanceSample {
            elapsed_micros,
            rows_returned: 0,
            has_more: false,
        },
    })
}
/// Parse EXPLAIN (FORMAT JSON) output and produce a human-readable tree.
pub fn format_explain_plan(json_text: &str) -> String {
    let Ok(plan) = serde_json::from_str::<serde_json::Value>(json_text) else {
        // Not valid JSON — return as-is (plain text EXPLAIN output)
        return json_text.to_string();
    };

    let mut output = String::new();

    // PostgreSQL EXPLAIN JSON returns an array with one element
    let plan_array = if let Some(arr) = plan.as_array() {
        arr
    } else {
        return json_text.to_string();
    };

    // Add execution summary at the top
    if let Some(plan_entry) = plan_array.first()
        && let Some(plan_node) = plan_entry.get("Plan")
    {
        let total_time = plan_node
            .get("Actual Total Time")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let total_rows = plan_node
            .get("Actual Rows")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        output.push_str("=== Execution Summary ===\n");
        output.push_str(&format!(
            "Total Time: {:.3}ms | Rows: {}\n\n",
            total_time, total_rows
        ));
    }

    for plan_entry in plan_array {
        if let Some(plan_node) = plan_entry.get("Plan") {
            format_plan_node(plan_node, 0, &mut output);
        }

        // Add summary
        if let Some(planning_time) = plan_entry.get("Planning Time") {
            output.push_str(&format!(
                "\nPlanning Time: {:.3} ms\n",
                planning_time.as_f64().unwrap_or(0.0)
            ));
        }
        if let Some(execution_time) = plan_entry.get("Execution Time") {
            output.push_str(&format!(
                "Execution Time: {:.3} ms\n",
                execution_time.as_f64().unwrap_or(0.0)
            ));
        }
    }

    output
}

pub fn format_plan_node(node: &serde_json::Value, depth: usize, output: &mut String) {
    let indent = "  ".repeat(depth);

    let node_type = node
        .get("Node Type")
        .and_then(|v| v.as_str())
        .unwrap_or("Unknown");
    let relation = node
        .get("Relation Name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let alias = node.get("Alias").and_then(|v| v.as_str()).unwrap_or("");

    let total_cost = node
        .get("Total Cost")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let actual_total = node
        .get("Actual Total Time")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let rows = node
        .get("Actual Rows")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let plan_rows = node.get("Plan Rows").and_then(|v| v.as_i64()).unwrap_or(0);
    let loops = node
        .get("Actual Loops")
        .and_then(|v| v.as_i64())
        .unwrap_or(1);

    // Warning indicators
    let mut warnings = Vec::new();
    if actual_total > 100.0 {
        warnings.push("SLOW");
    }
    if plan_rows > 0
        && rows > 0
        && (rows as f64 / plan_rows as f64 > 10.0 || (plan_rows as f64 / rows as f64) > 10.0)
    {
        warnings.push("BAD ESTIMATE");
    }
    if node_type == "Seq Scan" && rows > 10000 {
        warnings.push("LARGE SEQ SCAN");
    }

    let warning_str = if warnings.is_empty() {
        String::new()
    } else {
        format!("  !! {} !!", warnings.join(", "))
    };

    let relation_info = if !relation.is_empty() {
        if !alias.is_empty() && alias != relation {
            format!(" on {} ({})", relation, alias)
        } else {
            format!(" on {}", relation)
        }
    } else {
        String::new()
    };

    output.push_str(&format!(
        "{indent}-> {node_type}{relation_info}  (rows={rows} loops={loops}){warning_str}\n"
    ));
    output.push_str(&format!(
        "{indent}   Cost: {:.2}  Actual: {:.3}ms\n",
        total_cost, actual_total
    ));

    // Filter
    if let Some(filter) = node.get("Filter").and_then(|v| v.as_str()) {
        let rows_removed = node
            .get("Rows Removed by Filter")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        if rows_removed > 0 {
            output.push_str(&format!(
                "{indent}   Filter: {filter} (removed {rows_removed} rows)\n"
            ));
        } else {
            output.push_str(&format!("{indent}   Filter: {filter}\n"));
        }
    }

    // Join conditions
    for key in &[
        "Hash Cond",
        "Join Filter",
        "Index Cond",
        "Merge Cond",
        "Recheck Cond",
    ] {
        if let Some(cond) = node.get(*key).and_then(|v| v.as_str()) {
            output.push_str(&format!("{indent}   {key}: {cond}\n"));
        }
    }

    // Sort info
    if let Some(sort_key) = node.get("Sort Key").and_then(|v| v.as_array()) {
        let keys: Vec<&str> = sort_key.iter().filter_map(|v| v.as_str()).collect();
        output.push_str(&format!("{indent}   Sort Key: {}\n", keys.join(", ")));
        if let Some(method) = node.get("Sort Method").and_then(|v| v.as_str()) {
            let space = node
                .get("Sort Space Used")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let space_type = node
                .get("Sort Space Type")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            output.push_str(&format!(
                "{indent}   Sort Method: {method} ({space}kB {space_type})\n"
            ));
        }
    }

    // Buffers
    let hit = node
        .get("Shared Hit Blocks")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let read = node
        .get("Shared Read Blocks")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let written = node
        .get("Shared Written Blocks")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    if hit > 0 || read > 0 || written > 0 {
        output.push_str(&format!(
            "{indent}   Buffers: hit={hit} read={read} written={written}\n"
        ));
    }

    // Workers
    if let Some(workers) = node.get("Workers").and_then(|v| v.as_array()) {
        output.push_str(&format!("{indent}   Workers: {} launched\n", workers.len()));
    }

    // Child plans
    if let Some(plans) = node.get("Plans").and_then(|v| v.as_array()) {
        for child in plans {
            format_plan_node(child, depth + 1, output);
        }
    }
}
