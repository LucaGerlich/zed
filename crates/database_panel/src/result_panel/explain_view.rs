use std::collections::HashSet;

use gpui::*;
use ui::prelude::*;
use ui::{
    Button, ButtonStyle, IconButton, IconName, IconSize, Label, LabelCommon, LabelSize, Tooltip,
};

use super::{ResultPanel, ResultState, format_explain_plan};
use crate::explain_plan::{
    ExplainPlan, Hint, HintKind, PlanNode, VisibleRow, parse_explain_plan, visible_rows,
};

const INDENT_PER_LEVEL: f32 = 14.;
const TREE_MIN_WIDTH: f32 = 920.;

/// Keeps the raw JSON so the tree and the text view both render from it. The collapsed set
/// is stored rather than the expanded set, so every node starts expanded.
#[derive(Clone)]
pub(crate) struct ExplainView {
    raw: String,
    plan: Option<ExplainPlan>,
    collapsed: HashSet<Vec<usize>>,
    show_raw: bool,
}

impl ExplainView {
    pub(crate) fn new(raw: String) -> Self {
        let plan = parse_explain_plan(&raw);
        Self {
            raw,
            plan,
            collapsed: HashSet::new(),
            show_raw: false,
        }
    }

    fn text(&self) -> String {
        format_explain_plan(&self.raw)
    }
}

impl ResultPanel {
    pub(super) fn toggle_explain_node(
        &mut self,
        tab_id: u64,
        path: Vec<usize>,
        cx: &mut Context<Self>,
    ) {
        self.update_explain_view(tab_id, cx, |view| {
            if !view.collapsed.remove(&path) {
                view.collapsed.insert(path);
            }
        });
    }

    fn toggle_explain_raw(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        self.update_explain_view(tab_id, cx, |view| view.show_raw = !view.show_raw);
    }

    fn update_explain_view(
        &mut self,
        tab_id: u64,
        cx: &mut Context<Self>,
        update: impl FnOnce(&mut ExplainView),
    ) {
        if let Some(ResultState::Explain(view)) = self.tab_mut(tab_id).map(|tab| &mut tab.state) {
            update(view);
        }
        cx.notify();
    }

    pub(super) fn render_explain(
        &self,
        view: &ExplainView,
        tab_id: u64,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let text = view.text();
        let body = match &view.plan {
            Some(plan) if !view.show_raw => self
                .render_plan_tree(plan, view, tab_id, cx)
                .into_any_element(),
            _ => render_plan_text(&text, cx).into_any_element(),
        };
        v_flex()
            .size_full()
            .overflow_hidden()
            .child(render_explain_header(view, tab_id, &text, cx))
            .child(body)
    }

    fn render_plan_tree(
        &self,
        plan: &ExplainPlan,
        view: &ExplainView,
        tab_id: u64,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let rows: Vec<AnyElement> = visible_rows(&plan.root, &view.collapsed)
            .into_iter()
            .map(|row| {
                self.render_plan_row(plan, &row, tab_id, cx)
                    .into_any_element()
            })
            .collect();
        v_flex()
            .id("explain-tree-scroll")
            .flex_1()
            .overflow_scroll()
            .p_2()
            .child(
                v_flex()
                    .min_w(px(TREE_MIN_WIDTH))
                    .child(render_column_headers(cx))
                    .children(rows),
            )
    }

    fn render_plan_row(
        &self,
        plan: &ExplainPlan,
        row: &VisibleRow<'_>,
        tab_id: u64,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let node = row.node;
        let row_key = row
            .path
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join("-");
        let toggle = if node.children.is_empty() {
            div().w(px(16.)).into_any_element()
        } else {
            let path = row.path.clone();
            let icon = if row.expanded {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            };
            IconButton::new(
                SharedString::from(format!("explain-toggle-{tab_id}-{row_key}")),
                icon,
            )
            .icon_size(IconSize::XSmall)
            .icon_color(Color::Muted)
            .style(ButtonStyle::Subtle)
            .on_click(cx.listener(move |this, _, _window, cx| {
                this.toggle_explain_node(tab_id, path.clone(), cx);
            }))
            .into_any_element()
        };
        let hints: Vec<AnyElement> = plan
            .hints_for(node)
            .into_iter()
            .enumerate()
            .map(|(hint_index, hint)| render_hint_badge(tab_id, &row_key, hint_index, hint, cx))
            .collect();

        h_flex()
            .h(px(24.))
            .items_center()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                h_flex()
                    .w(px(COLUMN_NODE_WIDTH))
                    .gap_1()
                    .pl(px(row.depth as f32 * INDENT_PER_LEVEL))
                    .items_center()
                    .overflow_hidden()
                    .child(toggle)
                    .child(Label::new(node_title(node)).size(LabelSize::Small))
                    .children(hints),
            )
            .child(cell(COLUMN_TARGET_WIDTH, target_text(node), Color::Default))
            .child(cell(COLUMN_TIME_WIDTH, time_text(node), Color::Default))
            .child(cell(COLUMN_ROWS_WIDTH, rows_text(node), Color::Muted))
            .child(cell(COLUMN_LOOPS_WIDTH, loops_text(node), Color::Muted))
            .child(cell(COLUMN_BUFFERS_WIDTH, buffers_text(node), Color::Muted))
    }
}

const COLUMN_NODE_WIDTH: f32 = 340.;
const COLUMN_TARGET_WIDTH: f32 = 220.;
const COLUMN_TIME_WIDTH: f32 = 150.;
const COLUMN_ROWS_WIDTH: f32 = 150.;
const COLUMN_LOOPS_WIDTH: f32 = 70.;
const COLUMN_BUFFERS_WIDTH: f32 = 130.;

fn render_explain_header(
    view: &ExplainView,
    tab_id: u64,
    text: &str,
    cx: &mut Context<ResultPanel>,
) -> impl IntoElement {
    let copy_text = text.to_string();
    let timing = view
        .plan
        .as_ref()
        .map(|plan| {
            format!(
                "Planning {} ms  Execution {} ms",
                ms_text(plan.planning_time),
                ms_text(plan.execution_time)
            )
        })
        .unwrap_or_default();

    let mut actions = h_flex().gap_1().items_center();
    if view.plan.is_some() {
        actions = actions.child(
            Button::new("explain-raw-toggle", "Raw JSON")
                .style(ButtonStyle::Subtle)
                .label_size(LabelSize::Small)
                .toggle_state(view.show_raw)
                .on_click(cx.listener(move |this, _, _window, cx| {
                    this.toggle_explain_raw(tab_id, cx);
                })),
        );
    }
    actions = actions.child(
        IconButton::new("copy-plan", IconName::Copy)
            .icon_size(IconSize::XSmall)
            .icon_color(Color::Muted)
            .style(ButtonStyle::Subtle)
            .tooltip(Tooltip::text("Copy Plan"))
            .on_click(cx.listener(move |_this, _, _window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
            })),
    );

    h_flex()
        .h(px(30.))
        .px_2()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(cx.theme().colors().border)
        .bg(cx.theme().colors().title_bar_background)
        .child(
            h_flex()
                .gap_2()
                .child(
                    Icon::new(IconName::PlayFilled)
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                )
                .child(
                    Label::new("Query Execution Plan")
                        .size(LabelSize::Small)
                        .weight(FontWeight::SEMIBOLD),
                )
                .child(
                    Label::new(timing)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                ),
        )
        .child(actions)
}

fn render_plan_text(text: &str, cx: &mut Context<ResultPanel>) -> impl IntoElement {
    div()
        .id("explain-scroll-container")
        .flex_1()
        .overflow_y_scroll()
        .p_2()
        .child(
            div()
                .text_xs()
                .font_family("monospace")
                .text_color(cx.theme().colors().text)
                .whitespace_nowrap()
                .child(text.to_string()),
        )
}

fn render_column_headers(cx: &mut Context<ResultPanel>) -> impl IntoElement {
    let header = |width: f32, title: &'static str| cell(width, title.to_string(), Color::Muted);
    h_flex()
        .h(px(22.))
        .items_center()
        .border_b_1()
        .border_color(cx.theme().colors().border)
        .child(header(COLUMN_NODE_WIDTH, "Node"))
        .child(header(COLUMN_TARGET_WIDTH, "Relation / index"))
        .child(header(COLUMN_TIME_WIDTH, "Time self / total"))
        .child(header(COLUMN_ROWS_WIDTH, "Rows est -> actual"))
        .child(header(COLUMN_LOOPS_WIDTH, "Loops"))
        .child(header(COLUMN_BUFFERS_WIDTH, "Hit / read"))
}

fn cell(width: f32, text: String, color: Color) -> impl IntoElement {
    div()
        .w(px(width))
        .overflow_hidden()
        .whitespace_nowrap()
        .child(Label::new(text).size(LabelSize::Small).color(color))
}

fn render_hint_badge(
    tab_id: u64,
    row_key: &str,
    hint_index: usize,
    hint: Hint,
    cx: &mut Context<ResultPanel>,
) -> AnyElement {
    div()
        .id(SharedString::from(format!(
            "explain-hint-{tab_id}-{row_key}-{hint_index}"
        )))
        .px_1()
        .rounded_sm()
        .border_1()
        .border_color(cx.theme().status().warning_border)
        .tooltip(Tooltip::text(hint.reason))
        .child(
            Label::new(hint_label(hint.kind))
                .size(LabelSize::XSmall)
                .color(Color::Warning),
        )
        .into_any_element()
}

fn hint_label(kind: HintKind) -> &'static str {
    match kind {
        HintKind::SlowestNode => "Slowest",
        HintKind::RowMisestimate => "Estimate",
        HintKind::FilterRemovesRows => "Filter",
        HintKind::SpilledToDisk => "Spill",
        HintKind::NestedLoopInner => "Loops",
        HintKind::DiskReads => "Disk reads",
    }
}

fn node_title(node: &PlanNode) -> String {
    match node.workers_planned {
        Some(workers) => format!("{} ({workers} workers)", node.node_type),
        None => node.node_type.clone(),
    }
}

fn target_text(node: &PlanNode) -> String {
    let relation = node.alias.as_deref().or(node.relation.as_deref());
    match (relation, node.index_name.as_deref()) {
        (Some(relation), Some(index)) => format!("{relation} using {index}"),
        (None, Some(index)) => index.to_string(),
        (Some(relation), None) => relation.to_string(),
        (None, None) => String::new(),
    }
}

fn time_text(node: &PlanNode) -> String {
    format!(
        "{} / {}",
        ms_text(node.self_time),
        ms_text(node.actual_total_time)
    )
}

fn rows_text(node: &PlanNode) -> String {
    format!(
        "{} -> {}",
        count_text(node.plan_rows),
        count_text(node.actual_rows)
    )
}

fn loops_text(node: &PlanNode) -> String {
    count_text(node.actual_loops)
}

fn buffers_text(node: &PlanNode) -> String {
    let hit = node.shared_hit_blocks.map(|blocks| blocks.to_string());
    let read = node.shared_read_blocks.map(|blocks| blocks.to_string());
    format!(
        "{} / {}",
        hit.as_deref().unwrap_or("-"),
        read.as_deref().unwrap_or("-")
    )
}

fn ms_text(value: Option<f64>) -> String {
    value.map_or_else(|| "-".to_string(), |time| format!("{time:.3}"))
}

fn count_text(value: Option<f64>) -> String {
    value.map_or_else(|| "-".to_string(), |count| format!("{count:.0}"))
}
