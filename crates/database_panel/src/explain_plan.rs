//! Pure model of `EXPLAIN (FORMAT JSON)` output and the hot-spot hints derived from it.

use std::collections::HashSet;

use serde_json::Value;

const SLOW_SELF_TIME_SHARE: f64 = 0.20;
const MISESTIMATE_RATIO: f64 = 10.0;
const MISESTIMATE_MIN_ROWS: f64 = 10.0;
const FILTER_MIN_SCANNED_ROWS: f64 = 10_000.0;
const FILTER_REMOVED_SHARE: f64 = 0.90;
const NESTED_LOOP_MIN_INNER_LOOPS: f64 = 1_000.0;
const DISK_READ_MIN_BLOCKS: u64 = 1_000;
const DISK_READ_RATIO: u64 = 10;

#[derive(Clone, Debug, PartialEq)]
pub struct PlanNode {
    pub node_type: String,
    pub relation: Option<String>,
    pub alias: Option<String>,
    pub index_name: Option<String>,
    pub filter: Option<String>,
    pub startup_cost: Option<f64>,
    pub total_cost: Option<f64>,
    pub plan_rows: Option<f64>,
    pub actual_rows: Option<f64>,
    pub actual_loops: Option<f64>,
    pub actual_total_time: Option<f64>,
    /// Time spent in this node itself, across all loops. `None` without ANALYZE.
    pub self_time: Option<f64>,
    pub shared_hit_blocks: Option<u64>,
    pub shared_read_blocks: Option<u64>,
    pub sort_method: Option<String>,
    pub sort_space_type: Option<String>,
    pub hash_batches: Option<u64>,
    /// Per loop, as PostgreSQL reports it.
    pub rows_removed_by_filter: Option<f64>,
    pub workers_planned: Option<u64>,
    pub children: Vec<PlanNode>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExplainPlan {
    pub root: PlanNode,
    pub planning_time: Option<f64>,
    pub execution_time: Option<f64>,
    pub max_self_time: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintKind {
    SlowestNode,
    RowMisestimate,
    FilterRemovesRows,
    SpilledToDisk,
    NestedLoopInner,
    DiskReads,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hint {
    pub kind: HintKind,
    pub reason: String,
}

/// One rendered row of the plan tree. `path` holds child indices from the root.
pub struct VisibleRow<'a> {
    pub path: Vec<usize>,
    pub depth: usize,
    pub node: &'a PlanNode,
    pub expanded: bool,
}

/// Returns `None` for anything that is not an `EXPLAIN (FORMAT JSON)` document, so
/// callers can fall back to showing the text as it arrived.
pub fn parse_explain_plan(json_text: &str) -> Option<ExplainPlan> {
    let value: Value = serde_json::from_str(json_text).ok()?;
    let entry = value.as_array()?.first()?;
    let root = build_node(entry.get("Plan")?);
    let max_self_time = largest_self_time(&root);
    Some(ExplainPlan {
        planning_time: number(entry, "Planning Time"),
        execution_time: number(entry, "Execution Time"),
        max_self_time,
        root,
    })
}

impl ExplainPlan {
    pub fn hints_for(&self, node: &PlanNode) -> Vec<Hint> {
        [
            slowest_hint(node, self.execution_time, self.max_self_time),
            misestimate_hint(node),
            filter_hint(node),
            spill_hint(node),
            nested_loop_hint(node),
            disk_read_hint(node),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

/// Depth-first rows, skipping the children of collapsed nodes.
pub fn visible_rows<'a>(
    root: &'a PlanNode,
    collapsed: &HashSet<Vec<usize>>,
) -> Vec<VisibleRow<'a>> {
    let mut rows = Vec::new();
    collect_rows(root, Vec::new(), 0, collapsed, &mut rows);
    rows
}

fn collect_rows<'a>(
    node: &'a PlanNode,
    path: Vec<usize>,
    depth: usize,
    collapsed: &HashSet<Vec<usize>>,
    rows: &mut Vec<VisibleRow<'a>>,
) {
    let expanded = !collapsed.contains(&path);
    rows.push(VisibleRow {
        path: path.clone(),
        depth,
        node,
        expanded,
    });
    if !expanded {
        return;
    }
    for (index, child) in node.children.iter().enumerate() {
        let child_path: Vec<usize> = path.iter().copied().chain([index]).collect();
        collect_rows(child, child_path, depth + 1, collapsed, rows);
    }
}

fn build_node(value: &Value) -> PlanNode {
    let children: Vec<PlanNode> = value
        .get("Plans")
        .and_then(Value::as_array)
        .map(|plans| plans.iter().map(build_node).collect())
        .unwrap_or_default();
    let actual_loops = number(value, "Actual Loops");
    let actual_total_time = number(value, "Actual Total Time");
    // Children are subtracted with their own loop counts, so a node that runs 100 times
    // per parent loop is charged for all 100 runs.
    let self_time = actual_total_time.map(|total| {
        let children_time: f64 = children.iter().map(inclusive_time).sum();
        (total * actual_loops.unwrap_or(1.0) - children_time).max(0.0)
    });
    PlanNode {
        node_type: text(value, "Node Type").unwrap_or_else(|| "Unknown".to_string()),
        relation: text(value, "Relation Name"),
        alias: text(value, "Alias"),
        index_name: text(value, "Index Name"),
        filter: text(value, "Filter"),
        startup_cost: number(value, "Startup Cost"),
        total_cost: number(value, "Total Cost"),
        plan_rows: number(value, "Plan Rows"),
        actual_rows: number(value, "Actual Rows"),
        actual_loops,
        actual_total_time,
        self_time,
        shared_hit_blocks: count(value, "Shared Hit Blocks"),
        shared_read_blocks: count(value, "Shared Read Blocks"),
        sort_method: text(value, "Sort Method"),
        sort_space_type: text(value, "Sort Space Type"),
        hash_batches: count(value, "Hash Batches"),
        rows_removed_by_filter: number(value, "Rows Removed by Filter"),
        workers_planned: count(value, "Workers Planned"),
        children,
    }
}

fn inclusive_time(node: &PlanNode) -> f64 {
    node.actual_total_time.unwrap_or(0.0) * node.actual_loops.unwrap_or(1.0)
}

fn largest_self_time(node: &PlanNode) -> Option<f64> {
    node.children
        .iter()
        .filter_map(largest_self_time)
        .chain(node.self_time)
        .reduce(f64::max)
}

fn number(value: &Value, key: &str) -> Option<f64> {
    value.get(key)?.as_f64()
}

fn count(value: &Value, key: &str) -> Option<u64> {
    value.get(key)?.as_u64()
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_owned)
}

fn describe(node: &PlanNode) -> String {
    match node.relation.as_deref() {
        Some(relation) => format!("{} on {relation}", node.node_type),
        None => node.node_type.clone(),
    }
}

fn slowest_hint(
    node: &PlanNode,
    execution_time: Option<f64>,
    largest: Option<f64>,
) -> Option<Hint> {
    let self_time = node.self_time?;
    let execution = execution_time.filter(|time| *time > 0.0)?;
    let largest = largest?;
    if self_time < largest || self_time / execution < SLOW_SELF_TIME_SHARE {
        return None;
    }
    Some(Hint {
        kind: HintKind::SlowestNode,
        reason: format!(
            "{} spends {:.1}% of the execution time in its own work",
            describe(node),
            self_time / execution * 100.0
        ),
    })
}

fn misestimate_hint(node: &PlanNode) -> Option<Hint> {
    let loops = node.actual_loops.unwrap_or(1.0);
    let actual = node.actual_rows? * loops;
    let estimated = node.plan_rows? * loops;
    if actual.max(estimated) <= MISESTIMATE_MIN_ROWS {
        return None;
    }
    let misestimated =
        actual >= MISESTIMATE_RATIO * estimated || estimated >= MISESTIMATE_RATIO * actual;
    misestimated.then(|| Hint {
        kind: HintKind::RowMisestimate,
        reason: format!(
            "{} estimated {estimated:.0} rows but produced {actual:.0}; run ANALYZE on the table or raise its statistics target",
            describe(node)
        ),
    })
}

fn filter_hint(node: &PlanNode) -> Option<Hint> {
    if !matches!(node.node_type.as_str(), "Seq Scan" | "Parallel Seq Scan") {
        return None;
    }
    let filter = node.filter.as_deref()?;
    let loops = node.actual_loops.unwrap_or(1.0);
    let removed = node.rows_removed_by_filter? * loops;
    let scanned = removed + node.actual_rows.unwrap_or(0.0) * loops;
    if scanned < FILTER_MIN_SCANNED_ROWS || removed / scanned < FILTER_REMOVED_SHARE {
        return None;
    }
    let relation = node.relation.as_deref().unwrap_or("an unnamed relation");
    Some(Hint {
        kind: HintKind::FilterRemovesRows,
        reason: format!(
            "Seq Scan on {relation} removed {removed:.0} of {scanned:.0} scanned rows with filter {filter}; consider an index that matches the filter"
        ),
    })
}

fn spill_hint(node: &PlanNode) -> Option<Hint> {
    if node.sort_space_type.as_deref() == Some("Disk") {
        let method = node.sort_method.as_deref().unwrap_or("external sort");
        return Some(Hint {
            kind: HintKind::SpilledToDisk,
            reason: format!(
                "{} spilled to disk ({method}); raise work_mem for this query",
                node.node_type
            ),
        });
    }
    node.hash_batches
        .filter(|batches| *batches > 1)
        .map(|batches| Hint {
            kind: HintKind::SpilledToDisk,
            reason: format!(
                "{} used {batches} batches and spilled to disk; raise work_mem for this query",
                node.node_type
            ),
        })
}

fn nested_loop_hint(node: &PlanNode) -> Option<Hint> {
    if node.node_type != "Nested Loop" {
        return None;
    }
    let inner_loops = node
        .children
        .iter()
        .filter_map(|child| child.actual_loops)
        .reduce(f64::max)?;
    (inner_loops >= NESTED_LOOP_MIN_INNER_LOOPS).then(|| Hint {
        kind: HintKind::NestedLoopInner,
        reason: format!(
            "Nested Loop runs its inner side {inner_loops:.0} times; a hash or merge join may be cheaper"
        ),
    })
}

fn disk_read_hint(node: &PlanNode) -> Option<Hint> {
    let read = node.shared_read_blocks?;
    let hit = node.shared_hit_blocks.unwrap_or(0);
    let disk_heavy = read > DISK_READ_MIN_BLOCKS && read > hit.saturating_mul(DISK_READ_RATIO);
    disk_heavy.then(|| Hint {
        kind: HintKind::DiskReads,
        reason: format!(
            "{} read {read} blocks from disk and found only {hit} in shared buffers",
            describe(node)
        ),
    })
}

#[cfg(test)]
mod tests;
