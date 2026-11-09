use std::collections::HashSet;

use serde_json::{Value, json};

use super::*;

const SUM_TOLERANCE_MS: f64 = 0.05;
const CLOSE_MS: f64 = 1e-6;

fn parse(value: Value) -> ExplainPlan {
    parse_explain_plan(&value.to_string()).expect("fixture parses")
}

fn plan_with_execution(plan_node: Value, execution_time: f64) -> ExplainPlan {
    parse(json!([{ "Plan": plan_node, "Execution Time": execution_time }]))
}

fn hint_kinds(plan: &ExplainPlan) -> Vec<HintKind> {
    plan.hints_for(&plan.root)
        .into_iter()
        .map(|hint| hint.kind)
        .collect()
}

fn seq_scan(total_time: f64, loops: f64, rows: f64) -> Value {
    json!({
        "Node Type": "Seq Scan",
        "Relation Name": "users",
        "Alias": "users",
        "Startup Cost": 0.0,
        "Total Cost": 18.5,
        "Plan Rows": 100,
        "Actual Startup Time": 0.01,
        "Actual Total Time": total_time,
        "Actual Rows": rows,
        "Actual Loops": loops,
    })
}

fn node_at<'a>(root: &'a PlanNode, path: &[usize]) -> &'a PlanNode {
    path.iter().fold(root, |node, index| {
        node.children.get(*index).expect("path exists in plan")
    })
}

fn self_times(node: &PlanNode) -> Vec<f64> {
    let mut times = vec![node.self_time.unwrap_or(0.0)];
    for child in &node.children {
        times.extend(self_times(child));
    }
    times
}

/// Time that the main tree accounts for. InitPlan subtrees run outside their parent's
/// measured time in captured plans, so they are excluded from the sum.
fn accounted_self_time(node: &PlanNode) -> f64 {
    node.self_time.unwrap_or(0.0)
        + node
            .children
            .iter()
            .filter(|child| child.parent_relationship.as_deref() != Some("InitPlan"))
            .map(accounted_self_time)
            .sum::<f64>()
}

fn assert_accounts_within_execution(plan: &ExplainPlan) {
    let execution = plan.execution_time.expect("ANALYZE reports execution time");
    let accounted = accounted_self_time(&plan.root);
    assert!(
        accounted <= execution + SUM_TOLERANCE_MS,
        "accounted {accounted} ms exceeds execution {execution} ms"
    );
    assert!(self_times(&plan.root).iter().all(|time| *time >= 0.0));
}

fn assert_close(actual: Option<f64>, expected: f64) {
    let actual = actual.expect("self time is reported");
    assert!(
        (actual - expected).abs() < CLOSE_MS,
        "expected {expected}, got {actual}"
    );
}

fn cte_fixture() -> ExplainPlan {
    parse_explain_plan(include_str!("fixtures/cte.json")).expect("cte fixture parses")
}

fn initplan_fixture() -> ExplainPlan {
    parse_explain_plan(include_str!("fixtures/initplan.json")).expect("initplan fixture parses")
}

fn subplan_fixture() -> ExplainPlan {
    parse_explain_plan(include_str!("fixtures/subplan.json")).expect("subplan fixture parses")
}

fn parallel_count_fixture() -> ExplainPlan {
    parse_explain_plan(include_str!("fixtures/parallel_count.json"))
        .expect("parallel fixture parses")
}

#[test]
fn parses_simple_seq_scan_with_actuals() {
    let plan = parse(json!([{
        "Plan": {
            "Node Type": "Seq Scan",
            "Relation Name": "users",
            "Alias": "u",
            "Startup Cost": 0.0,
            "Total Cost": 18.5,
            "Plan Rows": 850,
            "Actual Total Time": 0.21,
            "Actual Rows": 800,
            "Actual Loops": 1,
            "Shared Hit Blocks": 8,
            "Shared Read Blocks": 2,
            "Rows Removed by Filter": 5,
            "Filter": "(active)"
        },
        "Planning Time": 0.08,
        "Execution Time": 0.26
    }]));

    assert_eq!(plan.root.node_type, "Seq Scan");
    assert_eq!(plan.root.relation.as_deref(), Some("users"));
    assert_eq!(plan.root.alias.as_deref(), Some("u"));
    assert_eq!(plan.root.plan_rows, Some(850.0));
    assert_eq!(plan.root.actual_rows, Some(800.0));
    assert_eq!(plan.root.shared_hit_blocks, Some(8));
    assert_eq!(plan.root.shared_read_blocks, Some(2));
    assert_eq!(plan.root.rows_removed_by_filter, Some(5.0));
    assert_eq!(plan.root.filter.as_deref(), Some("(active)"));
    assert_eq!(plan.root.self_time, Some(0.21));
    assert_eq!(plan.planning_time, Some(0.08));
    assert_eq!(plan.execution_time, Some(0.26));
    assert_eq!(plan.max_self_time, Some(0.21));
}

#[test]
fn rejects_text_and_foreign_json() {
    assert!(parse_explain_plan("QUERY PLAN\n Seq Scan on users").is_none());
    assert!(parse_explain_plan(r#"[{"Other": 1}]"#).is_none());
    assert!(parse_explain_plan(r#"{"Plan": {"Node Type": "Seq Scan"}}"#).is_none());
}

#[test]
fn self_time_subtracts_child_time_scaled_by_loops() {
    let plan = parse(json!([{
        "Plan": {
            "Node Type": "Nested Loop",
            "Actual Total Time": 12.0,
            "Actual Loops": 1,
            "Plans": [
                {
                    "Node Type": "Seq Scan",
                    "Relation Name": "orders",
                    "Parent Relationship": "Outer",
                    "Actual Total Time": 2.0,
                    "Actual Loops": 1,
                    "Actual Rows": 100,
                    "Plan Rows": 100
                },
                {
                    "Node Type": "Index Scan",
                    "Relation Name": "items",
                    "Index Name": "items_order_id_idx",
                    "Parent Relationship": "Inner",
                    "Actual Total Time": 0.03,
                    "Actual Loops": 100,
                    "Actual Rows": 1,
                    "Plan Rows": 1
                }
            ]
        },
        "Execution Time": 12.5
    }]));

    let outer = node_at(&plan.root, &[0]);
    let inner = node_at(&plan.root, &[1]);
    assert_eq!(plan.root.self_time, Some(7.0));
    assert_eq!(outer.self_time, Some(2.0));
    assert_eq!(inner.self_time, Some(3.0));
    assert_eq!(inner.actual_loops, Some(100.0));
    assert_eq!(inner.index_name.as_deref(), Some("items_order_id_idx"));
    assert_eq!(plan.max_self_time, Some(7.0));
}

#[test]
fn self_time_never_goes_negative() {
    let plan = plan_with_execution(
        json!({
            "Node Type": "Append",
            "Actual Total Time": 1.0,
            "Actual Loops": 1,
            "Plans": [seq_scan(5.0, 1.0, 10.0)]
        }),
        6.0,
    );

    assert_eq!(plan.root.self_time, Some(0.0));
    assert!(self_times(&plan.root).iter().all(|time| *time >= 0.0));
}

#[test]
fn no_analyze_plan_has_estimates_without_times() {
    let plan = parse(json!([{
        "Plan": {
            "Node Type": "Seq Scan",
            "Relation Name": "events",
            "Startup Cost": 0.0,
            "Total Cost": 4000.0,
            "Plan Rows": 1000000,
            "Plan Width": 40,
            "Filter": "(kind = 'x')"
        }
    }]));

    assert_eq!(plan.root.plan_rows, Some(1_000_000.0));
    assert_eq!(plan.root.total_cost, Some(4000.0));
    assert_eq!(plan.root.actual_total_time, None);
    assert_eq!(plan.root.self_time, None);
    assert_eq!(plan.root.actual_rows, None);
    assert_eq!(plan.planning_time, None);
    assert_eq!(plan.execution_time, None);
    assert_eq!(plan.max_self_time, None);
    assert!(hint_kinds(&plan).is_empty());
}

#[test]
fn parallel_children_are_charged_per_process_average_not_summed() {
    let plan = plan_with_execution(
        json!({
            "Node Type": "Gather",
            "Workers Planned": 2,
            "Workers Launched": 2,
            "Actual Total Time": 70.0,
            "Actual Loops": 1,
            "Plans": [{
                "Node Type": "Parallel Seq Scan",
                "Relation Name": "big",
                "Parent Relationship": "Outer",
                "Parallel Aware": true,
                "Actual Total Time": 20.0,
                "Actual Loops": 3,
                "Actual Rows": 1000,
                "Plan Rows": 1000
            }]
        }),
        75.0,
    );

    let scan = node_at(&plan.root, &[0]);
    assert_eq!(plan.root.workers_planned, Some(2));
    assert_eq!(scan.actual_loops, Some(3.0));
    assert_eq!(scan.self_time, Some(20.0));
    assert_eq!(plan.root.self_time, Some(50.0));
    assert_eq!(plan.max_self_time, Some(50.0));
    assert_eq!(hint_kinds(&plan), vec![HintKind::SlowestNode]);
    assert!(plan.hints_for(scan).is_empty());
}

#[test]
fn cte_producer_is_not_subtracted_from_the_merge_join() {
    let plan = cte_fixture();

    assert_close(plan.root.self_time, 3.561 - 1.988 - 1.026);
    let producer = node_at(&plan.root, &[0]);
    assert_eq!(producer.parent_relationship.as_deref(), Some("InitPlan"));
    assert_close(producer.self_time, 0.783);
    assert_accounts_within_execution(&plan);
}

#[test]
fn scalar_initplan_is_not_subtracted_from_the_top_aggregate() {
    let plan = initplan_fixture();

    assert_close(plan.root.self_time, 16.438 - 16.378);
    let gather = node_at(&plan.root, &[1]);
    assert_eq!(gather.node_type, "Gather");
    assert_close(gather.self_time, 16.378 - 4.398);
    assert_accounts_within_execution(&plan);
}

#[test]
fn correlated_subplan_is_subtracted_because_its_time_sits_inside_the_parent() {
    let plan = subplan_fixture();

    assert_close(plan.root.self_time, 242.353 - 4.778 * 50.0);
    let subplan = node_at(&plan.root, &[0]);
    assert_close(subplan.self_time, 4.778 * 50.0 - 4.775 * 50.0);
    assert_accounts_within_execution(&plan);

    let scan = node_at(&plan.root, &[0, 0]);
    assert!(hint_kinds_of(&plan, scan).contains(&HintKind::SlowestNode));
    assert!(hint_kinds_of(&plan, scan).contains(&HintKind::FilterRemovesRows));
}

#[test]
fn parallel_scan_dominates_and_gets_the_slowest_hint() {
    let plan = parallel_count_fixture();

    let scan = node_at(&plan.root, &[0, 0, 0]);
    assert_eq!(scan.node_type, "Seq Scan");
    assert_close(scan.self_time, 8.804);
    assert!(hint_kinds_of(&plan, scan).contains(&HintKind::SlowestNode));
    assert_accounts_within_execution(&plan);
    assert!(self_times(&plan.root).iter().all(|time| *time >= 0.0));
}

fn hint_kinds_of(plan: &ExplainPlan, node: &PlanNode) -> Vec<HintKind> {
    plan.hints_for(node)
        .into_iter()
        .map(|hint| hint.kind)
        .collect()
}

#[test]
fn slowest_node_hint_fires_at_twenty_percent_of_execution() {
    let at_threshold = plan_with_execution(seq_scan(20.0, 1.0, 100.0), 100.0);
    let below_threshold = plan_with_execution(seq_scan(19.9, 1.0, 100.0), 100.0);

    assert_eq!(hint_kinds(&at_threshold), vec![HintKind::SlowestNode]);
    assert!(hint_kinds(&below_threshold).is_empty());
}

#[test]
fn slowest_node_hint_only_marks_the_maximum_self_time() {
    let plan = plan_with_execution(
        json!({
            "Node Type": "Hash Join",
            "Actual Total Time": 90.0,
            "Actual Loops": 1,
            "Plans": [seq_scan(30.0, 1.0, 100.0)]
        }),
        100.0,
    );

    let child = node_at(&plan.root, &[0]);
    assert_eq!(plan.root.self_time, Some(60.0));
    assert_eq!(child.self_time, Some(30.0));
    assert_eq!(hint_kinds(&plan), vec![HintKind::SlowestNode]);
    assert!(plan.hints_for(child).is_empty());
}

#[test]
fn misestimate_hint_fires_at_ten_times_the_estimate() {
    let at_threshold = plan_with_execution(
        json!({ "Node Type": "Seq Scan", "Plan Rows": 100, "Actual Rows": 1000,
                "Actual Loops": 1, "Actual Total Time": 1.0 }),
        10.0,
    );
    let below_threshold = plan_with_execution(
        json!({ "Node Type": "Seq Scan", "Plan Rows": 100, "Actual Rows": 999,
                "Actual Loops": 1, "Actual Total Time": 1.0 }),
        10.0,
    );

    assert!(hint_kinds(&at_threshold).contains(&HintKind::RowMisestimate));
    assert!(!hint_kinds(&below_threshold).contains(&HintKind::RowMisestimate));
}

#[test]
fn misestimate_hint_counts_rows_times_loops() {
    let over_estimated = plan_with_execution(
        json!({ "Node Type": "Index Scan", "Plan Rows": 10, "Actual Rows": 1,
                "Actual Loops": 100, "Actual Total Time": 1.0 }),
        10.0,
    );

    assert!(hint_kinds(&over_estimated).contains(&HintKind::RowMisestimate));
}

#[test]
fn misestimate_hint_skips_tiny_row_counts() {
    let tiny = plan_with_execution(
        json!({ "Node Type": "Seq Scan", "Plan Rows": 1, "Actual Rows": 10,
                "Actual Loops": 1, "Actual Total Time": 1.0 }),
        10.0,
    );
    let just_above = plan_with_execution(
        json!({ "Node Type": "Seq Scan", "Plan Rows": 1, "Actual Rows": 11,
                "Actual Loops": 1, "Actual Total Time": 1.0 }),
        10.0,
    );

    assert!(!hint_kinds(&tiny).contains(&HintKind::RowMisestimate));
    assert!(hint_kinds(&just_above).contains(&HintKind::RowMisestimate));
}

#[test]
fn filter_hint_fires_when_ninety_percent_of_ten_thousand_rows_are_removed() {
    let at_threshold = plan_with_execution(
        json!({ "Node Type": "Seq Scan", "Relation Name": "orders",
                "Filter": "(status = 'open')", "Plan Rows": 1000,
                "Actual Rows": 1000, "Actual Loops": 1,
                "Rows Removed by Filter": 9000, "Actual Total Time": 1.0 }),
        1.0,
    );
    let below_removed_share = plan_with_execution(
        json!({ "Node Type": "Seq Scan", "Relation Name": "orders",
                "Filter": "(status = 'open')", "Plan Rows": 1000,
                "Actual Rows": 1001, "Actual Loops": 1,
                "Rows Removed by Filter": 8999, "Actual Total Time": 1.0 }),
        1.0,
    );
    let below_scanned_floor = plan_with_execution(
        json!({ "Node Type": "Seq Scan", "Relation Name": "orders",
                "Filter": "(status = 'open')", "Plan Rows": 1000,
                "Actual Rows": 0, "Actual Loops": 1,
                "Rows Removed by Filter": 9999, "Actual Total Time": 1.0 }),
        1.0,
    );

    assert!(hint_kinds(&at_threshold).contains(&HintKind::FilterRemovesRows));
    assert!(!hint_kinds(&below_removed_share).contains(&HintKind::FilterRemovesRows));
    assert!(!hint_kinds(&below_scanned_floor).contains(&HintKind::FilterRemovesRows));

    let hint = at_threshold
        .hints_for(&at_threshold.root)
        .into_iter()
        .find(|hint| hint.kind == HintKind::FilterRemovesRows)
        .expect("filter hint");
    assert!(hint.reason.contains("orders"));
    assert!(hint.reason.contains("(status = 'open')"));
}

#[test]
fn filter_hint_is_limited_to_seq_scans() {
    let plan = plan_with_execution(
        json!({ "Node Type": "Index Scan", "Relation Name": "orders",
                "Filter": "(status = 'open')", "Plan Rows": 1000,
                "Actual Rows": 1000, "Actual Loops": 1,
                "Rows Removed by Filter": 9000, "Actual Total Time": 1.0 }),
        1.0,
    );

    assert!(!hint_kinds(&plan).contains(&HintKind::FilterRemovesRows));
}

#[test]
fn spill_hint_fires_for_disk_sorts_and_multi_batch_hashes() {
    let disk_sort = plan_with_execution(
        json!({ "Node Type": "Sort", "Sort Method": "external merge",
                "Sort Space Type": "Disk", "Actual Total Time": 1.0, "Actual Loops": 1 }),
        1.0,
    );
    let memory_sort = plan_with_execution(
        json!({ "Node Type": "Sort", "Sort Method": "quicksort",
                "Sort Space Type": "Memory", "Actual Total Time": 1.0, "Actual Loops": 1 }),
        1.0,
    );
    let spilled_hash = plan_with_execution(
        json!({ "Node Type": "Hash", "Hash Batches": 2, "Actual Total Time": 1.0,
                "Actual Loops": 1 }),
        1.0,
    );
    let single_batch_hash = plan_with_execution(
        json!({ "Node Type": "Hash", "Hash Batches": 1, "Actual Total Time": 1.0,
                "Actual Loops": 1 }),
        1.0,
    );

    assert!(hint_kinds(&disk_sort).contains(&HintKind::SpilledToDisk));
    assert!(!hint_kinds(&memory_sort).contains(&HintKind::SpilledToDisk));
    assert!(hint_kinds(&spilled_hash).contains(&HintKind::SpilledToDisk));
    assert!(!hint_kinds(&single_batch_hash).contains(&HintKind::SpilledToDisk));
}

fn nested_loop(outer_loops: f64, inner_loops: f64) -> ExplainPlan {
    plan_with_execution(
        json!({
            "Node Type": "Nested Loop",
            "Actual Total Time": 5.0,
            "Actual Loops": 1,
            "Plans": [
                {
                    "Node Type": "Index Scan",
                    "Parent Relationship": "Outer",
                    "Actual Total Time": 0.01,
                    "Actual Loops": outer_loops,
                    "Actual Rows": 1,
                    "Plan Rows": 1
                },
                {
                    "Node Type": "Index Scan",
                    "Parent Relationship": "Inner",
                    "Actual Total Time": 0.01,
                    "Actual Loops": inner_loops,
                    "Actual Rows": 1,
                    "Plan Rows": 1
                }
            ]
        }),
        10.0,
    )
}

#[test]
fn nested_loop_hint_fires_at_one_thousand_inner_loops() {
    assert!(hint_kinds(&nested_loop(1.0, 1000.0)).contains(&HintKind::NestedLoopInner));
    assert!(!hint_kinds(&nested_loop(1.0, 999.0)).contains(&HintKind::NestedLoopInner));
}

#[test]
fn nested_loop_ignores_a_busy_outer_side() {
    assert!(!hint_kinds(&nested_loop(1000.0, 1.0)).contains(&HintKind::NestedLoopInner));
}

fn disk_plan(read: u64, hit: u64, child_read: u64, child_hit: u64) -> ExplainPlan {
    plan_with_execution(
        json!({
            "Node Type": "Hash Join",
            "Shared Read Blocks": read,
            "Shared Hit Blocks": hit,
            "Actual Total Time": 1.0,
            "Actual Loops": 1,
            "Plans": [{
                "Node Type": "Seq Scan",
                "Parent Relationship": "Outer",
                "Shared Read Blocks": child_read,
                "Shared Hit Blocks": child_hit,
                "Actual Total Time": 0.5,
                "Actual Loops": 1
            }]
        }),
        1.0,
    )
}

#[test]
fn disk_read_hint_needs_more_than_ten_times_hits_and_a_thousand_blocks() {
    let block_hint = |read: u64, hit: u64| {
        plan_with_execution(
            json!({ "Node Type": "Seq Scan", "Shared Read Blocks": read,
                    "Shared Hit Blocks": hit, "Actual Total Time": 1.0,
                    "Actual Loops": 1 }),
            1.0,
        )
    };

    assert!(hint_kinds(&block_hint(1001, 100)).contains(&HintKind::DiskReads));
    assert!(!hint_kinds(&block_hint(1000, 100)).contains(&HintKind::DiskReads));
    assert!(!hint_kinds(&block_hint(1010, 101)).contains(&HintKind::DiskReads));
    assert!(hint_kinds(&block_hint(1011, 101)).contains(&HintKind::DiskReads));
}

#[test]
fn disk_read_hint_uses_blocks_exclusive_of_children() {
    let inclusive_only = disk_plan(1500, 100, 600, 0);
    let own_reads_heavy = disk_plan(1500, 100, 400, 0);

    assert!(!hint_kinds(&inclusive_only).contains(&HintKind::DiskReads));
    assert!(hint_kinds(&own_reads_heavy).contains(&HintKind::DiskReads));
}

#[test]
fn visible_rows_follow_collapsed_paths() {
    let plan = plan_with_execution(
        json!({
            "Node Type": "Hash Join",
            "Actual Total Time": 4.0,
            "Actual Loops": 1,
            "Plans": [
                seq_scan(1.0, 1.0, 1.0),
                {
                    "Node Type": "Hash",
                    "Actual Total Time": 2.0,
                    "Actual Loops": 1,
                    "Plans": [seq_scan(1.0, 1.0, 1.0)]
                }
            ]
        }),
        4.0,
    );

    let all = visible_rows(&plan.root, &HashSet::new());
    let depths: Vec<usize> = all.iter().map(|row| row.depth).collect();
    assert_eq!(depths, vec![0, 1, 1, 2]);

    let collapsed = HashSet::from([vec![1]]);
    let hidden = visible_rows(&plan.root, &collapsed);
    assert_eq!(hidden.len(), 3);
    assert!(
        hidden
            .iter()
            .any(|row| row.path == vec![1] && !row.expanded)
    );
}
