//! Native GPUI structured Diagram engine supporting flowcharts, architecture
//! diagrams, and DAGs.
//!
//! Supports nodes, edges, groups/clusters, automatic layered DAG layout with
//! cycle-breaking fallback, explicit `(x, y)` coordinate placement, directional
//! Bezier arrows painted via GPUI `canvas` + `PathBuilder`, and interactive
//! hover/click highlighting of upstream & downstream paths.

use super::theme_contrast::{tone_color_aa, tone_graphic_color};
use crate::i18n::t;
use gpui::{
    canvas, div, point, prelude::FluentBuilder as _, px, AnyElement, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, PathBuilder, SharedString,
    StatefulInteractiveElement as _, Styled as _,
};
use gpui_component::tooltip::Tooltip;
use gpui_component::Theme;
use same_core::Language;
use same_ext_api::ui::{UiDiagramEdge, UiDiagramNode, UiTone};
use std::collections::{HashMap, HashSet, VecDeque};

const NODE_W: f32 = 156.0;
const NODE_H: f32 = 48.0;
const H_GAP: f32 = 32.0;
const V_GAP: f32 = 52.0;
const PAD: f32 = 24.0;
const GROUP_PAD: f32 = 16.0;
const GROUP_HEADER_H: f32 = 22.0;

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiagramDirection {
    #[default]
    TopToBottom,
    LeftToRight,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DiagramNodeSpec {
    pub id: String,
    pub label: String,
    pub group: Option<String>,
    pub tone: UiTone,
    pub x: Option<f32>,
    pub y: Option<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DiagramEdgeSpec {
    pub from: String,
    pub to: String,
    pub label: Option<String>,
    pub dashed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DiagramGroupSpec {
    pub id: String,
    pub label: String,
    pub tone: UiTone,
}

#[derive(Debug, Clone, Default)]
pub struct DiagramSpec {
    pub direction: DiagramDirection,
    pub nodes: Vec<DiagramNodeSpec>,
    pub edges: Vec<DiagramEdgeSpec>,
    pub groups: Vec<DiagramGroupSpec>,
}

impl DiagramSpec {
    /// Builds a `DiagramSpec` from `same_ext_api` diagram nodes & edges.
    pub fn from_ui_diagram(nodes: &[UiDiagramNode], edges: &[UiDiagramEdge]) -> Self {
        Self {
            direction: DiagramDirection::TopToBottom,
            nodes: nodes
                .iter()
                .map(|n| DiagramNodeSpec {
                    id: n.id.clone(),
                    label: n.label.clone(),
                    group: None,
                    tone: UiTone::Default,
                    x: None,
                    y: None,
                })
                .collect(),
            edges: edges
                .iter()
                .map(|e| DiagramEdgeSpec {
                    from: e.from.clone(),
                    to: e.to.clone(),
                    label: None,
                    dashed: false,
                })
                .collect(),
            groups: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PositionedNode {
    pub id: String,
    pub label: String,
    pub tone: UiTone,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub layer: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PositionedEdge {
    pub from: String,
    pub to: String,
    pub label: Option<String>,
    pub dashed: bool,
    pub start: (f32, f32),
    pub end: (f32, f32),
    pub ctrl1: (f32, f32),
    pub ctrl2: (f32, f32),
}

#[derive(Debug, Clone, PartialEq)]
pub struct PositionedGroup {
    pub id: String,
    pub label: String,
    pub tone: UiTone,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DiagramLayout {
    pub width: f32,
    pub height: f32,
    pub nodes: Vec<PositionedNode>,
    pub edges: Vec<PositionedEdge>,
    pub groups: Vec<PositionedGroup>,
}

/// Computes automatic layered DAG/flowchart layout with cycle-breaking fallback,
/// honors explicit `(x, y)` coordinates where provided, and computes enclosing
/// group bounding boxes.
pub fn layout_diagram(spec: &DiagramSpec) -> DiagramLayout {
    if spec.nodes.is_empty() {
        return DiagramLayout {
            width: 0.0,
            height: 0.0,
            nodes: Vec::new(),
            edges: Vec::new(),
            groups: Vec::new(),
        };
    }

    let node_ids: Vec<&str> = spec.nodes.iter().map(|n| n.id.as_str()).collect();
    let id_set: HashSet<&str> = node_ids.iter().copied().collect();

    // Build adjacency and in-degree maps for topological layering.
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut in_deg: HashMap<&str, usize> = node_ids.iter().map(|&id| (id, 0usize)).collect();
    for edge in &spec.edges {
        let from = edge.from.as_str();
        let to = edge.to.as_str();
        if from != to && id_set.contains(from) && id_set.contains(to) {
            adj.entry(from).or_default().push(to);
            *in_deg.entry(to).or_insert(0) += 1;
        }
    }

    // Kahn's topological sort with longest-path layer assignment + cycle fallback.
    let mut layer_of: HashMap<&str, usize> = HashMap::new();
    let mut processed: HashSet<&str> = HashSet::new();
    let mut queue: VecDeque<&str> = node_ids
        .iter()
        .copied()
        .filter(|id| in_deg.get(id).copied().unwrap_or(0) == 0)
        .collect();
    for &id in &queue {
        layer_of.insert(id, 0);
    }

    while processed.len() < node_ids.len() {
        if queue.is_empty() {
            // Cycle fallback: pick first unprocessed node and assign next layer.
            if let Some(&next) = node_ids.iter().find(|id| !processed.contains(*id)) {
                let fallback_layer = layer_of.values().copied().max().unwrap_or(0) + 1;
                layer_of.entry(next).or_insert(fallback_layer);
                queue.push_back(next);
            } else {
                break;
            }
        }
        while let Some(u) = queue.pop_front() {
            if !processed.insert(u) {
                continue;
            }
            let u_layer = layer_of.get(u).copied().unwrap_or(0);
            if let Some(neighbors) = adj.get(u) {
                for &v in neighbors {
                    if processed.contains(v) {
                        continue;
                    }
                    let entry = layer_of.entry(v).or_insert(0);
                    if *entry <= u_layer {
                        *entry = u_layer + 1;
                    }
                    if let Some(deg) = in_deg.get_mut(v) {
                        *deg = deg.saturating_sub(1);
                        if *deg == 0 {
                            queue.push_back(v);
                        }
                    }
                }
            }
        }
    }

    let max_layer = layer_of.values().copied().max().unwrap_or(0);
    let mut layers: Vec<Vec<&DiagramNodeSpec>> = vec![Vec::new(); max_layer + 1];
    for node in &spec.nodes {
        let l = layer_of.get(node.id.as_str()).copied().unwrap_or(0);
        layers[l].push(node);
    }

    let widest = layers.iter().map(Vec::len).max().unwrap_or(1) as f32;
    let mut positioned = Vec::with_capacity(spec.nodes.len());

    match spec.direction {
        DiagramDirection::TopToBottom => {
            let row_w = widest * NODE_W + (widest - 1.0).max(0.0) * H_GAP;
            for (l_idx, layer) in layers.iter().enumerate() {
                let n = layer.len() as f32;
                let this_w = n * NODE_W + (n - 1.0).max(0.0) * H_GAP;
                let x0 = PAD + (row_w - this_w) * 0.5;
                let auto_y = PAD + l_idx as f32 * (NODE_H + V_GAP);
                for (i, node) in layer.iter().enumerate() {
                    let auto_x = x0 + i as f32 * (NODE_W + H_GAP);
                    positioned.push(PositionedNode {
                        id: node.id.clone(),
                        label: node.label.clone(),
                        tone: node.tone,
                        x: node.x.unwrap_or(auto_x).clamp(8.0, 3600.0),
                        y: node.y.unwrap_or(auto_y).clamp(8.0, 3600.0),
                        w: NODE_W,
                        h: NODE_H,
                        layer: l_idx,
                    });
                }
            }
        }
        DiagramDirection::LeftToRight => {
            let col_h = widest * NODE_H + (widest - 1.0).max(0.0) * V_GAP;
            for (l_idx, layer) in layers.iter().enumerate() {
                let n = layer.len() as f32;
                let this_h = n * NODE_H + (n - 1.0).max(0.0) * V_GAP;
                let y0 = PAD + (col_h - this_h) * 0.5;
                let auto_x = PAD + l_idx as f32 * (NODE_W + H_GAP * 1.4);
                for (i, node) in layer.iter().enumerate() {
                    let auto_y = y0 + i as f32 * (NODE_H + V_GAP * 0.75);
                    positioned.push(PositionedNode {
                        id: node.id.clone(),
                        label: node.label.clone(),
                        tone: node.tone,
                        x: node.x.unwrap_or(auto_x).clamp(8.0, 3600.0),
                        y: node.y.unwrap_or(auto_y).clamp(8.0, 3600.0),
                        w: NODE_W,
                        h: NODE_H,
                        layer: l_idx,
                    });
                }
            }
        }
    }

    let by_id: HashMap<&str, &PositionedNode> =
        positioned.iter().map(|n| (n.id.as_str(), n)).collect();

    // Compute group bounding boxes around member nodes.
    let mut groups = Vec::new();
    for g in &spec.groups {
        let members: Vec<&PositionedNode> = spec
            .nodes
            .iter()
            .filter(|n| n.group.as_deref() == Some(g.id.as_str()))
            .filter_map(|n| by_id.get(n.id.as_str()).copied())
            .collect();
        if members.is_empty() {
            continue;
        }
        let min_x = members.iter().map(|m| m.x).fold(f32::INFINITY, f32::min) - GROUP_PAD;
        let min_y =
            members.iter().map(|m| m.y).fold(f32::INFINITY, f32::min) - GROUP_PAD - GROUP_HEADER_H;
        let max_x = members
            .iter()
            .map(|m| m.x + m.w)
            .fold(f32::NEG_INFINITY, f32::max)
            + GROUP_PAD;
        let max_y = members
            .iter()
            .map(|m| m.y + m.h)
            .fold(f32::NEG_INFINITY, f32::max)
            + GROUP_PAD;
        groups.push(PositionedGroup {
            id: g.id.clone(),
            label: g.label.clone(),
            tone: g.tone,
            x: min_x.max(4.0),
            y: min_y.max(4.0),
            w: (max_x - min_x.max(4.0)).max(NODE_W),
            h: (max_y - min_y.max(4.0)).max(NODE_H + GROUP_HEADER_H),
        });
    }

    // Compute Bezier edge endpoints & control points.
    let mut edges = Vec::new();
    for edge in &spec.edges {
        let (Some(src), Some(dst)) = (by_id.get(edge.from.as_str()), by_id.get(edge.to.as_str()))
        else {
            continue;
        };
        let (start, end, ctrl1, ctrl2) = match spec.direction {
            DiagramDirection::TopToBottom => {
                let s = (src.x + src.w * 0.5, src.y + src.h);
                let e = (dst.x + dst.w * 0.5, dst.y);
                let dy = ((e.1 - s.1).abs() * 0.5).max(26.0);
                (s, e, (s.0, s.1 + dy), (e.0, e.1 - dy))
            }
            DiagramDirection::LeftToRight => {
                let s = (src.x + src.w, src.y + src.h * 0.5);
                let e = (dst.x, dst.y + dst.h * 0.5);
                let dx = ((e.0 - s.0).abs() * 0.5).max(26.0);
                (s, e, (s.0 + dx, s.1), (e.0 - dx, e.1))
            }
        };
        edges.push(PositionedEdge {
            from: edge.from.clone(),
            to: edge.to.clone(),
            label: edge.label.clone(),
            dashed: edge.dashed,
            start,
            end,
            ctrl1,
            ctrl2,
        });
    }

    let max_x = positioned
        .iter()
        .map(|n| n.x + n.w)
        .chain(groups.iter().map(|g| g.x + g.w))
        .fold(0.0f32, f32::max);
    let max_y = positioned
        .iter()
        .map(|n| n.y + n.h)
        .chain(groups.iter().map(|g| g.y + g.h))
        .fold(0.0f32, f32::max);

    DiagramLayout {
        width: max_x + PAD,
        height: max_y + PAD,
        nodes: positioned,
        edges,
        groups,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagramEdgeHighlight {
    Normal,
    Upstream,
    Downstream,
    Dimmed,
}

pub fn classify_edge_highlight(
    edge: &PositionedEdge,
    active_node_id: Option<&str>,
) -> DiagramEdgeHighlight {
    match active_node_id {
        None => DiagramEdgeHighlight::Normal,
        Some(active) if edge.to == active => DiagramEdgeHighlight::Upstream,
        Some(active) if edge.from == active => DiagramEdgeHighlight::Downstream,
        Some(_) => DiagramEdgeHighlight::Dimmed,
    }
}

/// Renders a `DiagramSpec` natively with GPUI `canvas` + `PathBuilder` edges
/// and interactive focus/hover-highlighted node cards.
pub fn render_diagram(
    id_prefix: &str,
    spec: &DiagramSpec,
    active_node_id: Option<&str>,
    theme: &Theme,
    lang: Language,
    on_select_node: impl Fn(Option<String>, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let layout = layout_diagram(spec);
    if layout.nodes.is_empty() {
        return div()
            .p_3()
            .rounded(px(8.0))
            .border_1()
            .border_color(theme.border)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(t(lang, "図解ノードがありません", "No diagram nodes"))
            .into_any_element();
    }

    let upstream: HashSet<&str> = active_node_id
        .map(|aid| {
            layout
                .edges
                .iter()
                .filter(|e| e.to == aid)
                .map(|e| e.from.as_str())
                .collect()
        })
        .unwrap_or_default();
    let downstream: HashSet<&str> = active_node_id
        .map(|aid| {
            layout
                .edges
                .iter()
                .filter(|e| e.from == aid)
                .map(|e| e.to.as_str())
                .collect()
        })
        .unwrap_or_default();

    let normal_col = theme.muted_foreground.opacity(0.65);
    let dimmed_col = theme.border.opacity(0.45);
    let up_col = tone_graphic_color(UiTone::Warning, theme);
    let down_col = tone_graphic_color(UiTone::Success, theme);

    let edge_paint: Vec<(
        (f32, f32),
        (f32, f32),
        (f32, f32),
        (f32, f32),
        Hsla,
        f32,
        bool,
    )> = layout
        .edges
        .iter()
        .map(|e| {
            let (color, width) = match classify_edge_highlight(e, active_node_id) {
                DiagramEdgeHighlight::Normal => (normal_col, 1.5),
                DiagramEdgeHighlight::Upstream => (up_col, 2.5),
                DiagramEdgeHighlight::Downstream => (down_col, 2.5),
                DiagramEdgeHighlight::Dimmed => (dimmed_col, 1.0),
            };
            (e.start, e.end, e.ctrl1, e.ctrl2, color, width, e.dashed)
        })
        .collect();

    let edges_canvas = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let at = |p: (f32, f32)| point(px(ox + p.0), px(oy + p.1));
            for (start, end, c1, c2, color, w, dashed) in &edge_paint {
                let mut pb = PathBuilder::stroke(px(*w));
                if *dashed {
                    pb = pb.dash_array(&[px(5.0), px(4.0)]);
                }
                pb.move_to(at(*start));
                pb.cubic_bezier_to(at(*end), at(*c1), at(*c2));
                if let Ok(path) = pb.build() {
                    window.paint_path(path, *color);
                }
                // Oriented arrowhead along incoming tangent (end - c2)
                let dx = end.0 - c2.0;
                let dy = end.1 - c2.1;
                let len = (dx * dx + dy * dy).sqrt().max(1e-4);
                let ux = dx / len;
                let uy = dy / len;
                let px_n = -uy;
                let py_n = ux;
                let tip = *end;
                let left = (end.0 - ux * 8.0 + px_n * 4.5, end.1 - uy * 8.0 + py_n * 4.5);
                let right = (end.0 - ux * 8.0 - px_n * 4.5, end.1 - uy * 8.0 - py_n * 4.5);
                let mut head = PathBuilder::fill();
                head.move_to(at(tip));
                head.line_to(at(left));
                head.line_to(at(right));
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
    .w(px(layout.width))
    .h(px(layout.height));

    let mut stage = div().relative().w(px(layout.width)).h(px(layout.height));

    // Groups underneath edges and nodes
    for g in &layout.groups {
        let g_col = tone_graphic_color(g.tone, theme);
        stage = stage.child(
            div()
                .absolute()
                .left(px(g.x))
                .top(px(g.y))
                .w(px(g.w))
                .h(px(g.h))
                .rounded(px(10.0))
                .border_1()
                .border_color(g_col.opacity(0.45))
                .bg(g_col.opacity(0.06))
                .px_2()
                .py_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(tone_color_aa(g.tone, theme))
                        .truncate()
                        .child(g.label.clone()),
                ),
        );
    }

    stage = stage.child(edges_canvas);

    // Optional edge labels
    for (idx, edge) in layout.edges.iter().enumerate() {
        if let Some(lbl) = &edge.label {
            let mx = (edge.start.0 + edge.end.0) * 0.5;
            let my = (edge.start.1 + edge.end.1) * 0.5;
            stage = stage.child(
                div()
                    .id(SharedString::from(format!("diag-elbl-{id_prefix}-{idx}")))
                    .absolute()
                    .left(px((mx - 36.0).max(2.0)))
                    .top(px((my - 9.0).max(2.0)))
                    .px_1()
                    .rounded(px(4.0))
                    .bg(theme.background.opacity(0.9))
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(lbl.clone()),
            );
        }
    }

    // Nodes
    for (idx, node) in layout.nodes.iter().enumerate() {
        let is_selected = active_node_id == Some(node.id.as_str());
        let is_up = upstream.contains(node.id.as_str());
        let is_down = downstream.contains(node.id.as_str());
        let related = active_node_id.is_none() || is_selected || is_up || is_down;

        let accent_col = tone_graphic_color(UiTone::Accent, theme);
        let border_col = if is_selected {
            accent_col
        } else if is_up {
            up_col
        } else if is_down {
            down_col
        } else if node.tone != UiTone::Default {
            tone_graphic_color(node.tone, theme).opacity(0.65)
        } else {
            theme.border
        };

        let nid = node.id.clone();
        let cb_click = on_select_node.clone();
        let cb_hover = on_select_node.clone();
        let tip = if is_selected {
            format!(
                "{} ({})",
                node.label,
                t(lang, "クリックで選択解除", "Click to clear highlight")
            )
        } else {
            format!(
                "{} ({})",
                node.label,
                t(
                    lang,
                    "ホバー/クリックで接続を強調",
                    "Hover/click to highlight edges"
                )
            )
        };

        let nid_hover = nid.clone();
        stage = stage.child(
            div()
                .id(SharedString::from(format!("diag-node-{id_prefix}-{idx}")))
                .absolute()
                .left(px(node.x))
                .top(px(node.y))
                .w(px(node.w))
                .h(px(node.h))
                .px_2p5()
                .py_1p5()
                .rounded(px(8.0))
                .border_1()
                .when(is_selected, |d| d.border_2())
                .border_color(border_col)
                .bg(if is_selected {
                    accent_col.opacity(0.14)
                } else {
                    theme.background
                })
                .when(!related, |d| d.opacity(0.45))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_hover(move |hovered, window, cx| {
                    if *hovered {
                        cb_hover(Some(nid_hover.clone()), window, cx);
                    }
                })
                .on_click(move |_, window, cx| {
                    if is_selected {
                        cb_click(None, window, cx);
                    } else {
                        cb_click(Some(nid.clone()), window, cx);
                    }
                })
                .child(
                    div()
                        .text_xs()
                        .font_weight(if is_selected {
                            FontWeight::BOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(theme.foreground)
                        .truncate()
                        .child(node.label.clone()),
                ),
        );
    }

    div()
        .id(SharedString::from(format!("diag-scroll-{id_prefix}")))
        .w_full()
        .min_w_0()
        .rounded(px(8.0))
        .border_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
        .overflow_x_scroll()
        .child(stage)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_dag_assigns_topological_layers_and_edges() {
        let spec = DiagramSpec {
            direction: DiagramDirection::TopToBottom,
            nodes: vec![
                DiagramNodeSpec {
                    id: "a".into(),
                    label: "Start".into(),
                    group: Some("g1".into()),
                    tone: UiTone::Accent,
                    x: None,
                    y: None,
                },
                DiagramNodeSpec {
                    id: "b".into(),
                    label: "Process".into(),
                    group: Some("g1".into()),
                    tone: UiTone::Default,
                    x: None,
                    y: None,
                },
                DiagramNodeSpec {
                    id: "c".into(),
                    label: "Done".into(),
                    group: None,
                    tone: UiTone::Success,
                    x: None,
                    y: None,
                },
            ],
            edges: vec![
                DiagramEdgeSpec {
                    from: "a".into(),
                    to: "b".into(),
                    label: Some("next".into()),
                    dashed: false,
                },
                DiagramEdgeSpec {
                    from: "b".into(),
                    to: "c".into(),
                    label: None,
                    dashed: true,
                },
            ],
            groups: vec![DiagramGroupSpec {
                id: "g1".into(),
                label: "Core".into(),
                tone: UiTone::Accent,
            }],
        };
        let layout = layout_diagram(&spec);
        assert_eq!(layout.nodes.len(), 3);
        assert_eq!(layout.edges.len(), 2);
        assert_eq!(layout.groups.len(), 1);
        let by_id: HashMap<_, _> = layout.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        assert!(by_id["a"].y < by_id["b"].y);
        assert!(by_id["b"].y < by_id["c"].y);
        assert_eq!(
            classify_edge_highlight(&layout.edges[0], Some("b")),
            DiagramEdgeHighlight::Upstream
        );
        assert_eq!(
            classify_edge_highlight(&layout.edges[1], Some("b")),
            DiagramEdgeHighlight::Downstream
        );
    }

    #[test]
    fn layout_handles_cycles_and_explicit_coordinates() {
        let spec = DiagramSpec {
            direction: DiagramDirection::LeftToRight,
            nodes: vec![
                DiagramNodeSpec {
                    id: "x".into(),
                    label: "X".into(),
                    group: None,
                    tone: UiTone::Default,
                    x: Some(120.0),
                    y: Some(80.0),
                },
                DiagramNodeSpec {
                    id: "y".into(),
                    label: "Y".into(),
                    group: None,
                    tone: UiTone::Default,
                    x: None,
                    y: None,
                },
            ],
            edges: vec![
                DiagramEdgeSpec {
                    from: "x".into(),
                    to: "y".into(),
                    label: None,
                    dashed: false,
                },
                DiagramEdgeSpec {
                    from: "y".into(),
                    to: "x".into(),
                    label: None,
                    dashed: false,
                },
            ],
            groups: Vec::new(),
        };
        let layout = layout_diagram(&spec);
        assert_eq!(layout.nodes.len(), 2);
        let nx = layout.nodes.iter().find(|n| n.id == "x").unwrap();
        assert_eq!(nx.x, 120.0);
        assert_eq!(nx.y, 80.0);
    }
}
