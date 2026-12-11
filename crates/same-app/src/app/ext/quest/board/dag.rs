//! Dependency Graph (DAG) view: stage-layered nodes at fixed, absolutely positioned
//! slots, with Bézier dependency edges painted underneath via `canvas()` + `PathBuilder`.
//! Selecting a node highlights its prerequisites / downstream nodes and their edges and
//! dims everything unrelated.

use super::{task_status_color, BoardTaskItem, DagNode};
use crate::app::SameAppView;
use crate::i18n::t;
use crate::theme::{accent, accent_text, status_amber, status_green, status_surface};
use gpui::{
    canvas, div, point, prelude::FluentBuilder as _, px, Context, Div, FontWeight, Hsla,
    InteractiveElement, ParentElement, PathBuilder, SharedString, StatefulInteractiveElement,
    Styled,
};
use gpui_component::{IconName, Sizable as _, StyledExt as _, Theme};
use same_core::Language;
use same_ext_quest::Quest;
use std::collections::{HashMap, HashSet};

pub(super) const DAG_NODE_W: f32 = 210.0;
pub(super) const DAG_NODE_H: f32 = 78.0;
const DAG_H_GAP: f32 = 24.0;
const DAG_V_GAP: f32 = 56.0;
const DAG_PAD: f32 = 16.0;
/// Left gutter holding the "Stage n" labels.
const DAG_LABEL_W: f32 = 64.0;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct DagNodeRect {
    pub planned_id: String,
    pub stage: usize,
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct DagEdge {
    pub from: String,
    pub to: String,
    /// Bottom-centre of the prerequisite node.
    pub start: (f32, f32),
    /// Top-centre of the dependent node.
    pub end: (f32, f32),
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct DagGeometry {
    pub width: f32,
    pub height: f32,
    pub nodes: Vec<DagNodeRect>,
    pub edges: Vec<DagEdge>,
    /// Top y of every stage row (for the stage labels).
    pub stage_tops: Vec<f32>,
}

/// Pure layout: each stage is one row, nodes centred horizontally; one edge per
/// `depends_on` entry that resolves to a laid-out node.
pub(super) fn layout_dag(layers: &[Vec<DagNode>]) -> DagGeometry {
    let widest = layers.iter().map(Vec::len).max().unwrap_or(0) as f32;
    let row_w = if widest > 0.0 {
        widest * DAG_NODE_W + (widest - 1.0) * DAG_H_GAP
    } else {
        0.0
    };
    let width = DAG_PAD * 2.0 + DAG_LABEL_W + row_w;
    let mut nodes = Vec::new();
    let mut stage_tops = Vec::new();
    for (stage, layer) in layers.iter().enumerate() {
        let y = DAG_PAD + stage as f32 * (DAG_NODE_H + DAG_V_GAP);
        stage_tops.push(y);
        let n = layer.len() as f32;
        let this_w = n * DAG_NODE_W + (n - 1.0).max(0.0) * DAG_H_GAP;
        let x0 = DAG_PAD + DAG_LABEL_W + (row_w - this_w) / 2.0;
        for (i, node) in layer.iter().enumerate() {
            nodes.push(DagNodeRect {
                planned_id: node.task.planned_id.clone(),
                stage,
                x: x0 + i as f32 * (DAG_NODE_W + DAG_H_GAP),
                y,
            });
        }
    }
    let height = if layers.is_empty() {
        0.0
    } else {
        DAG_PAD * 2.0 + layers.len() as f32 * DAG_NODE_H + (layers.len() as f32 - 1.0) * DAG_V_GAP
    };
    let pos: HashMap<&str, &DagNodeRect> =
        nodes.iter().map(|n| (n.planned_id.as_str(), n)).collect();
    let mut edges = Vec::new();
    for node in layers.iter().flatten() {
        let Some(to) = pos.get(node.task.planned_id.as_str()) else {
            continue;
        };
        for dep in &node.task.depends_on {
            if let Some(from) = pos.get(dep.as_str()) {
                edges.push(DagEdge {
                    from: dep.clone(),
                    to: node.task.planned_id.clone(),
                    start: (from.x + DAG_NODE_W / 2.0, from.y + DAG_NODE_H),
                    end: (to.x + DAG_NODE_W / 2.0, to.y),
                });
            }
        }
    }
    DagGeometry {
        width,
        height,
        nodes,
        edges,
        stage_tops,
    }
}

/// Edge role relative to the selected node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EdgeRole {
    /// No selection: every edge normal.
    Normal,
    /// prerequisite → selected.
    Upstream,
    /// selected → dependent.
    Downstream,
    /// Unrelated to the selection (dimmed).
    Dimmed,
}

pub(super) fn edge_role(edge: &DagEdge, selected: Option<&str>) -> EdgeRole {
    match selected {
        None => EdgeRole::Normal,
        Some(sel) if edge.to == sel => EdgeRole::Upstream,
        Some(sel) if edge.from == sel => EdgeRole::Downstream,
        Some(_) => EdgeRole::Dimmed,
    }
}

/// Control points of the vertical S-curve from `start` to `end`.
pub(super) fn bezier_controls(start: (f32, f32), end: (f32, f32)) -> ((f32, f32), (f32, f32)) {
    let dy = ((end.1 - start.1).abs() / 2.0).max(28.0);
    ((start.0, start.1 + dy), (end.0, end.1 - dy))
}

impl SameAppView {
    pub(super) fn render_board_dag(
        &self,
        quest: &Quest,
        layers: &[Vec<DagNode>],
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let selected_id = self.quest_board_ui.selected_task_id.as_deref();
        let selected_node =
            selected_id.and_then(|sid| layers.iter().flatten().find(|n| n.task.planned_id == sid));
        let upstream: HashSet<&str> = selected_node
            .map(|n| n.task.depends_on.iter().map(String::as_str).collect())
            .unwrap_or_default();
        let downstream: HashSet<&str> = selected_node
            .map(|n| n.dependents.iter().map(String::as_str).collect())
            .unwrap_or_default();
        let selected_id = selected_node.map(|n| n.task.planned_id.as_str());

        let geo = layout_dag(layers);
        let total_edges = geo.edges.len();
        let by_id: HashMap<&str, &BoardTaskItem> = layers
            .iter()
            .flatten()
            .map(|n| (n.task.planned_id.as_str(), &n.task))
            .collect();

        // Owned edge paint data for the 'static canvas closure.
        let normal: Hsla = theme.muted_foreground.opacity(0.55);
        let dimmed: Hsla = theme.border.opacity(0.6);
        let edge_paint: Vec<((f32, f32), (f32, f32), Hsla, f32)> = geo
            .edges
            .iter()
            .map(|e| {
                let (color, w) = match edge_role(e, selected_id) {
                    EdgeRole::Normal => (normal, 1.5),
                    EdgeRole::Upstream => (Hsla::from(status_amber()), 2.5),
                    EdgeRole::Downstream => (Hsla::from(status_green()), 2.5),
                    EdgeRole::Dimmed => (dimmed, 1.0),
                };
                (e.start, e.end, color, w)
            })
            .collect();
        let edges_canvas = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let o = bounds.origin;
                let at = |p: (f32, f32)| point(o.x + px(p.0), o.y + px(p.1));
                for (start, end, color, w) in &edge_paint {
                    let (ca, cb) = bezier_controls(*start, *end);
                    let mut pb = PathBuilder::stroke(px(*w));
                    pb.move_to(at(*start));
                    pb.cubic_bezier_to(at(*end), at(ca), at(cb));
                    if let Ok(path) = pb.build() {
                        window.paint_path(path, *color);
                    }
                    // Arrow head into the dependent node.
                    let mut head = PathBuilder::fill();
                    head.move_to(at((end.0, end.1)));
                    head.line_to(at((end.0 - 4.5, end.1 - 7.0)));
                    head.line_to(at((end.0 + 4.5, end.1 - 7.0)));
                    head.close();
                    if let Ok(path) = head.build() {
                        window.paint_path(path, *color);
                    }
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .w(px(geo.width))
        .h(px(geo.height));

        let stage_labels = geo.stage_tops.iter().enumerate().map(|(i, y)| {
            div()
                .absolute()
                .left(px(DAG_PAD))
                .top(px(*y + DAG_NODE_H / 2.0 - 8.0))
                .w(px(DAG_LABEL_W - 8.0))
                .text_xs()
                .font_weight(FontWeight::BOLD)
                .text_color(theme.muted_foreground)
                .child(format!("{} {}", t(lang, "ステージ", "Stage"), i + 1))
        });

        let nodes = geo.nodes.iter().filter_map(|rect| {
            let task = by_id.get(rect.planned_id.as_str())?;
            let pid = task.planned_id.as_str();
            let is_selected = selected_id == Some(pid);
            let is_up = upstream.contains(pid);
            let is_down = downstream.contains(pid);
            let related = selected_id.is_none() || is_selected || is_up || is_down;
            let s_color = task_status_color(task.status, theme);
            let border: Hsla = if is_selected {
                accent().into()
            } else if is_up {
                status_amber().into()
            } else if is_down {
                status_green().into()
            } else {
                theme.border
            };
            let tag = if is_selected {
                Some((t(lang, "選択中", "Selected"), Hsla::from(accent_text())))
            } else if is_up {
                Some((t(lang, "前提", "Prerequisite"), Hsla::from(status_amber())))
            } else if is_down {
                Some((t(lang, "後続", "Downstream"), Hsla::from(status_green())))
            } else {
                None
            };
            let warn = task.error.is_some() || task.blocker_reason.is_some();
            let click_pid = task.planned_id.clone();
            let session_jump = task.assignee_session_id.clone().map(|sid| {
                let proj_id = quest.project_id.clone();
                let quest_id = quest.id.clone();
                let btn_id = SharedString::from(format!("qb-dag-sess-{pid}"));
                div()
                    .id(btn_id)
                    .flex_shrink_0()
                    .px_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(accent_text())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.secondary))
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.open_quest_session_from_board(
                            &proj_id,
                            &quest_id,
                            Some(sid.clone()),
                            window,
                            cx,
                        );
                        cx.notify();
                    }))
                    .child(t(lang, "セッション↗", "Session↗"))
            });
            Some(
                div()
                    .id(SharedString::from(format!("qb-dag-node-{pid}")))
                    .absolute()
                    .left(px(rect.x))
                    .top(px(rect.y))
                    .w(px(DAG_NODE_W))
                    .h(px(DAG_NODE_H))
                    .v_flex()
                    .gap_0p5()
                    .px_2()
                    .py_1p5()
                    .rounded(px(6.0))
                    .bg(theme.background)
                    .border_1()
                    .when(is_selected, |el| el.border_2())
                    .border_color(border)
                    .when(!related, |el| el.opacity(0.35))
                    .cursor_pointer()
                    .hover(|s| s.border_color(accent().opacity(0.6)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_board_task(&click_pid);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(7.0))
                                    .rounded_full()
                                    .bg(s_color),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.muted_foreground)
                                    .child(task.planned_id.clone()),
                            )
                            .when(warn, |el| {
                                el.child(
                                    gpui_component::Icon::new(IconName::TriangleAlert)
                                        .xsmall()
                                        .text_color(status_amber()),
                                )
                            })
                            .child(div().flex_1())
                            .when_some(tag, |el, (lbl, col)| {
                                el.child(
                                    div()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(status_surface(col))
                                        .text_xs()
                                        .text_color(col)
                                        .child(lbl),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .line_clamp(2)
                            .child(task.title.clone()),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .truncate()
                                    .child(format!("@{}", task.assignee_label)),
                            )
                            .children(session_jump),
                    ),
            )
        });

        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .gap_2()
            .p_4()
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!(
                        "{} {} · {} {} — {}",
                        layers.len(),
                        t(lang, "ステージ", "stage(s)"),
                        total_edges,
                        t(lang, "依存エッジ", "dependency edge(s)"),
                        t(
                            lang,
                            "ノードを選ぶと前提・後続を強調し、右の「詳細」に表示します",
                            "Select a node to highlight its prerequisites / downstream and open Details",
                        )
                    )),
            )
            .when(layers.is_empty(), |el| {
                el.child(super::board_empty_card(
                    t(lang, "依存関係グラフがありません", "No dependency graph yet"),
                    t(
                        lang,
                        "タスクを含む実行計画が作成されると、ステージ別の DAG が表示されます。",
                        "A stage-layered DAG will appear once a plan with tasks is available.",
                    ),
                    theme,
                ))
            })
            .when(!layers.is_empty(), |el| {
                el.child(
                    div()
                        .id("qb-dag-scroll")
                        .flex_1()
                        .min_h_0()
                        .rounded(px(8.0))
                        .bg(theme.sidebar.opacity(0.45))
                        .border_1()
                        .border_color(theme.border)
                        .overflow_scroll()
                        .child(
                            div()
                                .relative()
                                .flex_shrink_0()
                                .w(px(geo.width))
                                .h(px(geo.height))
                                .child(edges_canvas)
                                .children(stage_labels)
                                .children(nodes),
                        ),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{compute_dag_layers, tests::make_task};
    use super::*;
    use same_ext_quest::QuestTaskStatus;

    #[test]
    fn dag_layout_places_stages_in_rows_and_connects_edges_bottom_to_top() {
        let tasks = vec![
            make_task("a", &[], Some(QuestTaskStatus::Completed)),
            make_task("b", &["a"], None),
            make_task("c", &["a"], None),
            make_task("d", &["b", "c"], None),
        ];
        let layers = compute_dag_layers(&tasks);
        let geo = layout_dag(&layers);
        assert_eq!(geo.nodes.len(), 4);
        assert_eq!(geo.edges.len(), 4);
        assert_eq!(geo.stage_tops.len(), 3);
        let pos = |id: &str| {
            geo.nodes
                .iter()
                .find(|n| n.planned_id == id)
                .unwrap()
                .clone()
        };
        // Rows go downward; same-stage nodes share y and do not overlap.
        assert!(pos("a").y < pos("b").y && pos("b").y < pos("d").y);
        assert_eq!(pos("b").y, pos("c").y);
        assert!((pos("c").x - pos("b").x).abs() >= DAG_NODE_W);
        // Single nodes are centred in the widest row.
        let mid = (pos("b").x + pos("c").x) / 2.0;
        assert!((pos("a").x - mid).abs() < 0.01);
        // Every edge leaves the prerequisite's bottom and enters the dependent's top.
        for e in &geo.edges {
            let f = pos(&e.from);
            let to = pos(&e.to);
            assert_eq!(e.start, (f.x + DAG_NODE_W / 2.0, f.y + DAG_NODE_H));
            assert_eq!(e.end, (to.x + DAG_NODE_W / 2.0, to.y));
        }
        // Content box encloses all nodes.
        for n in &geo.nodes {
            assert!(n.x + DAG_NODE_W <= geo.width && n.y + DAG_NODE_H <= geo.height);
        }
        assert_eq!(layout_dag(&[]).nodes.len(), 0);
    }

    #[test]
    fn dag_edge_roles_highlight_only_direct_neighbours_of_selection() {
        let tasks = vec![
            make_task("a", &[], None),
            make_task("b", &["a"], None),
            make_task("c", &["b"], None),
        ];
        let geo = layout_dag(&compute_dag_layers(&tasks));
        let role = |from: &str, to: &str, sel: Option<&str>| {
            let e = geo
                .edges
                .iter()
                .find(|e| e.from == from && e.to == to)
                .unwrap();
            edge_role(e, sel)
        };
        assert_eq!(role("a", "b", None), EdgeRole::Normal);
        assert_eq!(role("a", "b", Some("b")), EdgeRole::Upstream);
        assert_eq!(role("b", "c", Some("b")), EdgeRole::Downstream);
        assert_eq!(role("a", "b", Some("c")), EdgeRole::Dimmed);
        let (ca, cb) = bezier_controls((0.0, 0.0), (0.0, 100.0));
        assert_eq!(ca, (0.0, 50.0));
        assert_eq!(cb, (0.0, 50.0));
    }
}
