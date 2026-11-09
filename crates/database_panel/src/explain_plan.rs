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
const INIT_PLAN: &str = "InitPlan";

#[derive(Clone, Debug, PartialEq)]
pub struct PlanNode {
    pub node_type: String,
    pub relation: Option<String>,
    pub alias: Option<String>,
    pub index_name: Option<String>,
    pub filter: Option<String>,
    pub parent_relationship: Option<String>,
    pub startup_cost: Option<f64>,
    pub total_cost: Option<f64>,
    pub plan_rows: Option<f64>,
    pub actual_rows: Option<f64>,
    pub actual_loops: Option<f64>,
    pub actual_total_time: Option<f64>,
    pub self_time: Option<f64>,
    pub shared_hit_blocks: Option<u64>,
    pub shared_read_blocks: Option<u64>,
    pub sort_method: Option<String>,
    pub sort_space_type: Option<String>,
    pub hash_batches: Option<u64>,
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

pub struct VisibleRow<'a> {
    pub path: Vec<usize>,
    pub depth: usize,
    pub node: &'a PlanNode,
    pub expanded: bool,
}

pub fn parse_explain_plan(json_text: &str) -> Option<ExplainPlan> {
    let value: Value = serde_json::from_str(json_text).ok()?;
    let entry = value.as_array()?.first()?;
    let (root, _) = build_node(entry.get("Plan")?, false, None);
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

/// Gather children report per-process averages, so their time is not multiplied by loops.
/// The budget caps each child at its parent's frame, so self time never goes negative.
fn build_node(value: &Value, in_parallel: bool, budget: Option<f64>) -> (PlanNode, Option<f64>) {
    let node_type = text(value, "Node Type").unwrap_or_else(|| "Unknown".to_string());
    let actual_loops = number(value, "Actual Loops");
    let actual_total_time = number(value, "Actual Total Time");
    let raw = actual_total_time.map(|total| {
        if in_parallel {
            total
        } else {
            total * actual_loops.unwrap_or(1.0)
        }
    });
    let frame = match (raw, budget) {
        (Some(raw), Some(budget)) => Some(raw.min(budget)),
        (raw, None) => raw,
        (None, Some(_)) => None,
    };
    let child_in_parallel = in_parallel || is_gather(&node_type);
    let plans = value
        .get("Plans")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    // InitPlan and CTE subplans are not inside their parent's measured time in captured
    // plans (the CTE producer runs inside whichever scan first pulls it), so they neither
    // draw on the parent's frame nor get subtracted from it.
    let built: Vec<(PlanNode, Option<f64>)> = plans
        .iter()
        .map(|plan| {
            let is_init_plan = text(plan, "Parent Relationship").as_deref() == Some(INIT_PLAN);
            build_node(
                plan,
                child_in_parallel,
                if is_init_plan { None } else { frame },
            )
        })
        .collect();
    let subtracted: f64 = built
        .iter()
        .filter(|(child, _)| child.parent_relationship.as_deref() != Some(INIT_PLAN))
        .filter_map(|(_, child_frame)| *child_frame)
        .sum();
    let self_time = frame.map(|frame| (frame - subtracted).max(0.0));
    let node = PlanNode {
        node_type,
        relation: text(value, "Relation Name"),
        alias: text(value, "Alias"),
        index_name: text(value, "Index Name"),
        filter: text(value, "Filter"),
        parent_relationship: text(value, "Parent Relationship"),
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
        children: built.into_iter().map(|(child, _)| child).collect(),
    };
    (node, frame)
}

fn is_gather(node_type: &str) -> bool {
    matches!(node_type, "Gather" | "Gather Merge")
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
    let inner = node
        .children
        .iter()
        .find(|child| child.parent_relationship.as_deref() == Some("Inner"))?;
    let inner_loops = inner.actual_loops?;
    (inner_loops >= NESTED_LOOP_MIN_INNER_LOOPS).then(|| Hint {
        kind: HintKind::NestedLoopInner,
        reason: format!(
            "Nested Loop runs its inner side {inner_loops:.0} times; a hash or merge join may be cheaper"
        ),
    })
}

fn disk_read_hint(node: &PlanNode) -> Option<Hint> {
    let read = exclusive_blocks(node, |candidate| candidate.shared_read_blocks)?;
    let hit = exclusive_blocks(node, |candidate| candidate.shared_hit_blocks).unwrap_or(0);
    let disk_heavy = read > DISK_READ_MIN_BLOCKS && read > hit.saturating_mul(DISK_READ_RATIO);
    disk_heavy.then(|| Hint {
        kind: HintKind::DiskReads,
        reason: format!(
            "{} read {read} blocks from disk and found only {hit} in shared buffers",
            describe(node)
        ),
    })
}

fn exclusive_blocks(node: &PlanNode, blocks: fn(&PlanNode) -> Option<u64>) -> Option<u64> {
    let inclusive = blocks(node)?;
    let inside_children: u64 = node
        .children
        .iter()
        .filter(|child| child.parent_relationship.as_deref() != Some(INIT_PLAN))
        .filter_map(blocks)
        .sum();
    Some(inclusive.saturating_sub(inside_children))
}

#[cfg(test)]
mod tests;
