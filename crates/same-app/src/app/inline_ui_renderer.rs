//! Native GPUI renderer for validated `DeclarativeUiTree` trees shared by both
//! Chat Inline Extensions (`same.generative-ui`, etc.) and WASM Extensions.
//!
//! Renders all basic/layout primitives, data visualizations (Metric, Progress,
//! Gauge, Bar/Line/Area/Pie/Donut/Scatter charts, Table, Timeline), structured
//! Diagrams, Vector Canvas, sanitized SVG (`gpui::Image(ImageFormat::Svg)`),
//! and interactive controls natively in GPUI without any WebView/HTML/CSS/JS.

pub(in crate::app) mod charts;
pub(in crate::app) mod controls;
pub(in crate::app) mod diagram;
pub(in crate::app) mod svg_view;
pub(in crate::app) mod theme_contrast;
pub(in crate::app) mod vector_canvas;

use self::charts::{
    render_chart, render_gauge, render_metric, render_progress, render_table, render_timeline,
    ChartKind,
};
use self::controls::{
    clamp_and_step, render_button, render_checkbox, render_checklist, render_number_input,
    render_radio, render_segmented_control, render_select, render_slider, render_text_input,
    render_toggle,
};
use self::diagram::{render_diagram, DiagramSpec};
use self::svg_view::{render_svg_node, SvgImageCache};
use self::theme_contrast::tone_color_aa;
use self::vector_canvas::{render_vector_scene, VectorScene};
use super::SameAppView;
use crate::i18n::t;
use gpui::{
    div, prelude::FluentBuilder as _, px, AnyElement, Context, Entity, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _,
};
use gpui_component::input::InputState;
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, Theme};
use same_core::Language;
use same_ext_api::ui::{DeclarativeUiTree, UiAlign, UiNode, UiSection, UiTextSize, UiTone};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Callback invoked when a chat inline UI control triggers an extension action.
#[allow(dead_code)]
pub(in crate::app) type OnInlineAction =
    Rc<dyn Fn(String, serde_json::Value, &mut gpui::Window, &mut gpui::App)>;

thread_local! {
    static CHAT_INLINE_UI_STORE: RefCell<InlineUiStore> = RefCell::new(InlineUiStore::default());
    static CHAT_INLINE_EMPTY_INPUTS: HashMap<(String, String), Entity<InputState>> = HashMap::new();
}

/// Renders a validated `DeclarativeUiTree` for an inline chat block using the
/// shared native GPUI renderer, persisting ephemeral view state (tabs,
/// accordions, chart kind/legend toggles, diagram highlights, control values)
/// per `scope_id`.
#[allow(dead_code)]
pub(in crate::app) fn render_inline_tree(
    tree: &DeclarativeUiTree,
    scope_id: &str,
    lang: Language,
    actions_enabled: bool,
    on_action: OnInlineAction,
    cx: &mut Context<SameAppView>,
) -> AnyElement {
    let theme = cx.theme().clone();
    let available_width = (cx.entity().read(cx).viewport_width - 360.0).max(280.0);
    let view = cx.entity().downgrade();
    let scope_owned = scope_id.to_string();

    CHAT_INLINE_UI_STORE.with(|cell| {
        cell.borrow_mut().collect_defaults(scope_id, &tree.root);
        let store = cell.borrow();
        CHAT_INLINE_EMPTY_INPUTS.with(|empty_inputs| {
            let render_ctx = InlineRenderCtx {
                scope_id,
                surface_key: scope_id,
                available_width,
                lang,
                theme: &theme,
                store: &store,
                text_inputs: empty_inputs,
            };
            render_inline_ui_node(&render_ctx, &tree.root, 0, move |ev, window, app| {
                let mut dispatch: Option<(String, serde_json::Value)> = None;
                CHAT_INLINE_UI_STORE.with(|store_cell| {
                    let mut st = store_cell.borrow_mut();
                    match ev {
                        InlineUiEvent::Action { action_id } => {
                            let mut map = serde_json::Map::new();
                            st.export_scope_values(&scope_owned, &mut map);
                            dispatch = Some((action_id, serde_json::Value::Object(map)));
                        }
                        InlineUiEvent::SetNumber {
                            state_key,
                            value,
                            action_id,
                        } => {
                            st.numbers
                                .insert((scope_owned.clone(), state_key.clone()), value);
                            if let Some(aid) = action_id {
                                dispatch = Some((aid, serde_json::json!({ state_key: value })));
                            }
                        }
                        InlineUiEvent::SetBool {
                            state_key,
                            value,
                            action_id,
                        } => {
                            st.booleans
                                .insert((scope_owned.clone(), state_key.clone()), value);
                            if let Some(aid) = action_id {
                                dispatch = Some((aid, serde_json::json!({ state_key: value })));
                            }
                        }
                        InlineUiEvent::SetChoice {
                            state_key,
                            value,
                            action_id,
                        } => {
                            st.choices
                                .insert((scope_owned.clone(), state_key.clone()), value.clone());
                            if let Some(aid) = action_id {
                                dispatch = Some((aid, serde_json::json!({ state_key: value })));
                            }
                        }
                        InlineUiEvent::ToggleMultiChoice {
                            state_key,
                            value,
                            action_id,
                        } => {
                            st.toggle_checklist_item(&scope_owned, &state_key, &value);
                            if let Some(aid) = action_id {
                                let vals = st
                                    .multi_choices
                                    .get(&(scope_owned.clone(), state_key.clone()))
                                    .cloned()
                                    .unwrap_or_default();
                                dispatch = Some((aid, serde_json::json!({ state_key: vals })));
                            }
                        }
                        InlineUiEvent::SelectTab { node_key, index } => {
                            st.active_tabs.insert(node_key, index);
                        }
                        InlineUiEvent::ToggleAccordion { node_key, index } => {
                            st.toggle_accordion_section(&node_key, index);
                        }
                        InlineUiEvent::SetChartKind { node_key, kind } => {
                            st.chart_kinds.insert(node_key, kind);
                        }
                        InlineUiEvent::ToggleChartSeries {
                            node_key,
                            series_idx,
                        } => {
                            st.toggle_chart_series(&node_key, series_idx);
                        }
                        InlineUiEvent::SelectDiagramNode { node_key, node_id } => match node_id {
                            Some(id) => {
                                st.active_diagram_nodes.insert(node_key, id);
                            }
                            None => {
                                st.active_diagram_nodes.remove(&node_key);
                            }
                        },
                    }
                });
                if actions_enabled {
                    if let Some((aid, val)) = dispatch {
                        on_action(aid, val, window, app);
                    }
                }
                let _ = view.update(app, |_, cx| cx.notify());
            })
        })
    })
}

/// Per-scope UI state for inline and WASM declarative UI trees:
/// holds interactive control values, tab/accordion view state, chart toggles,
/// diagram highlights, and a bounded SVG image cache.
#[derive(Default)]
pub(in crate::app) struct InlineUiStore {
    pub numbers: HashMap<(String, String), f64>,
    pub booleans: HashMap<(String, String), bool>,
    pub choices: HashMap<(String, String), String>,
    pub multi_choices: HashMap<(String, String), Vec<String>>,
    pub active_tabs: HashMap<String, usize>,
    pub open_accordions: HashMap<String, HashSet<usize>>,
    pub chart_kinds: HashMap<String, ChartKind>,
    pub hidden_chart_series: HashMap<String, HashSet<usize>>,
    pub active_diagram_nodes: HashMap<String, String>,
    pub svg_cache: SvgImageCache,
}

impl InlineUiStore {
    /// Seeds initial control defaults from a `UiNode` tree without overwriting
    /// existing user edits.
    pub fn collect_defaults(&mut self, scope_id: &str, node: &UiNode) {
        match node {
            UiNode::VStack { children, .. }
            | UiNode::HStack { children, .. }
            | UiNode::Card { children, .. }
            | UiNode::Scroll { children, .. }
            | UiNode::Grid { children, .. } => {
                for ch in children {
                    self.collect_defaults(scope_id, ch);
                }
            }
            UiNode::Accordion { sections } | UiNode::Tabs { tabs: sections } => {
                for sec in sections {
                    for ch in &sec.children {
                        self.collect_defaults(scope_id, ch);
                    }
                }
            }
            UiNode::Slider { control } | UiNode::NumberInput { control } => {
                self.numbers
                    .entry((scope_id.to_string(), control.state_key.clone()))
                    .or_insert(control.value);
            }
            UiNode::Toggle {
                state_key, checked, ..
            }
            | UiNode::Checkbox {
                state_key, checked, ..
            } => {
                self.booleans
                    .entry((scope_id.to_string(), state_key.clone()))
                    .or_insert(*checked);
            }
            UiNode::Select {
                state_key,
                selected,
                ..
            } => {
                if let Some(sel) = selected {
                    self.choices
                        .entry((scope_id.to_string(), state_key.clone()))
                        .or_insert_with(|| sel.clone());
                }
            }
            UiNode::Radio { control, selected }
            | UiNode::SegmentedControl { control, selected } => {
                if let Some(sel) = selected {
                    self.choices
                        .entry((scope_id.to_string(), control.state_key.clone()))
                        .or_insert_with(|| sel.clone());
                }
            }
            UiNode::Checklist { control, selected } => {
                self.multi_choices
                    .entry((scope_id.to_string(), control.state_key.clone()))
                    .or_insert_with(|| selected.clone());
            }
            _ => {}
        }
    }

    /// Exports all current control values for `scope_id` into a JSON object map.
    pub fn export_scope_values(
        &self,
        scope_id: &str,
        out: &mut serde_json::Map<String, serde_json::Value>,
    ) {
        for ((sid, key), val) in &self.numbers {
            if sid == scope_id {
                if let Some(n) = serde_json::Number::from_f64(*val) {
                    out.insert(key.clone(), serde_json::Value::Number(n));
                }
            }
        }
        for ((sid, key), val) in &self.booleans {
            if sid == scope_id {
                out.insert(key.clone(), serde_json::Value::Bool(*val));
            }
        }
        for ((sid, key), val) in &self.choices {
            if sid == scope_id {
                out.insert(key.clone(), serde_json::Value::String(val.clone()));
            }
        }
        for ((sid, key), vals) in &self.multi_choices {
            if sid == scope_id {
                out.insert(
                    key.clone(),
                    serde_json::Value::Array(
                        vals.iter()
                            .cloned()
                            .map(serde_json::Value::String)
                            .collect(),
                    ),
                );
            }
        }
    }

    pub fn toggle_checklist_item(&mut self, scope_id: &str, state_key: &str, value: &str) {
        let entry = self
            .multi_choices
            .entry((scope_id.to_string(), state_key.to_string()))
            .or_default();
        if let Some(pos) = entry.iter().position(|v| v == value) {
            entry.remove(pos);
        } else {
            entry.push(value.to_string());
        }
    }

    pub fn toggle_accordion_section(&mut self, node_key: &str, section_idx: usize) {
        let set = self
            .open_accordions
            .entry(node_key.to_string())
            .or_insert_with(|| {
                let mut s = HashSet::new();
                s.insert(0);
                s
            });
        if !set.remove(&section_idx) {
            set.insert(section_idx);
        }
    }

    pub fn toggle_chart_series(&mut self, node_key: &str, series_idx: usize) {
        let set = self
            .hidden_chart_series
            .entry(node_key.to_string())
            .or_default();
        if !set.remove(&series_idx) {
            set.insert(series_idx);
        }
    }
}

/// UI interaction events emitted by [`render_inline_ui_node`].
#[derive(Debug, Clone)]
pub(in crate::app) enum InlineUiEvent {
    Action {
        action_id: String,
    },
    SetNumber {
        state_key: String,
        value: f64,
        action_id: Option<String>,
    },
    SetBool {
        state_key: String,
        value: bool,
        action_id: Option<String>,
    },
    SetChoice {
        state_key: String,
        value: String,
        action_id: Option<String>,
    },
    ToggleMultiChoice {
        state_key: String,
        value: String,
        action_id: Option<String>,
    },
    SelectTab {
        node_key: String,
        index: usize,
    },
    ToggleAccordion {
        node_key: String,
        index: usize,
    },
    SetChartKind {
        node_key: String,
        kind: ChartKind,
    },
    ToggleChartSeries {
        node_key: String,
        series_idx: usize,
    },
    SelectDiagramNode {
        node_key: String,
        node_id: Option<String>,
    },
}

/// Computes responsive grid column count for the current available width so
/// narrow panes automatically wrap instead of squishing cards/metrics.
pub fn responsive_grid_columns(requested: u16, available_width: f32) -> usize {
    let req = (requested as usize).clamp(1, 16);
    if !available_width.is_finite() || available_width <= 0.0 {
        return req.min(4);
    }
    let max_fit = if available_width < 360.0 {
        1
    } else if available_width < 560.0 {
        2
    } else if available_width < 820.0 {
        3
    } else {
        (available_width / 220.0).floor().max(1.0) as usize
    };
    req.min(max_fit).max(1)
}

/// Maps a semantic icon name string to a native `gpui_component::IconName`.
pub fn resolve_icon_name(name: &str) -> IconName {
    match name.trim().to_ascii_lowercase().as_str() {
        "check" | "ok" | "success" | "done" => IconName::Check,
        "info" => IconName::Info,
        "warning" | "warn" | "alert" | "triangle-alert" => IconName::TriangleAlert,
        "error" | "danger" | "close" | "x" => IconName::CircleX,
        "search" => IconName::Search,
        "settings" | "gear" | "cog" => IconName::Settings,
        "star" | "favorite" => IconName::Star,
        "file" | "doc" | "document" => IconName::File,
        "folder" | "dir" => IconName::Folder,
        "terminal" | "console" => IconName::SquareTerminal,
        "plus" | "add" => IconName::Plus,
        "minus" | "remove" => IconName::Minus,
        "copy" | "clipboard" => IconName::Copy,
        "arrow-right" | "next" => IconName::ArrowRight,
        "arrow-left" | "prev" => IconName::ArrowLeft,
        "arrow-up" => IconName::ArrowUp,
        "arrow-down" => IconName::ArrowDown,
        "chevron-right" => IconName::ChevronRight,
        "chevron-down" => IconName::ChevronDown,
        "eye" | "view" => IconName::Eye,
        "trash" | "delete" => IconName::Delete,
        "globe" | "web" => IconName::Globe,
        "inbox" => IconName::Inbox,
        "bot" | "ai" | "sparkle" | "sparkles" => IconName::Bot,
        _ => IconName::Info,
    }
}

/// Context passed into [`render_inline_ui_node`] by either `wasm_ui` or
/// `chat_inline_host`.
pub(in crate::app) struct InlineRenderCtx<'a> {
    pub scope_id: &'a str,
    pub surface_key: &'a str,
    pub available_width: f32,
    pub lang: Language,
    pub theme: &'a Theme,
    pub store: &'a InlineUiStore,
    pub text_inputs: &'a HashMap<(String, String), Entity<InputState>>,
}

/// Renders a validated `UiNode` tree natively in GPUI.
pub(in crate::app) fn render_inline_ui_node(
    ctx: &InlineRenderCtx<'_>,
    node: &UiNode,
    idx: usize,
    on_event: impl Fn(InlineUiEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let theme = ctx.theme;
    let lang = ctx.lang;
    let id_prefix = format!("{}-{idx}", ctx.surface_key);

    match node {
        UiNode::VStack {
            gap,
            padding,
            children,
        } => {
            let mut col = div()
                .v_flex()
                .w_full()
                .min_w_0()
                .gap(px(*gap as f32))
                .when(*padding > 0, |d| d.p(px(*padding as f32)));
            for (i, ch) in children.iter().enumerate() {
                col = col.child(render_inline_ui_node(
                    ctx,
                    ch,
                    idx * 31 + i + 1,
                    on_event.clone(),
                ));
            }
            col.into_any_element()
        }
        UiNode::HStack {
            gap,
            padding,
            align,
            wrap,
            children,
        } => {
            // Automatically wrap on narrow viewports so long rows never overflow.
            let auto_wrap = *wrap || ctx.available_width < 460.0;
            let mut row = div()
                .h_flex()
                .w_full()
                .min_w_0()
                .gap(px(*gap as f32))
                .when(*padding > 0, |d| d.p(px(*padding as f32)))
                .when(auto_wrap, |d| d.flex_wrap());
            row = match align {
                UiAlign::Start => row.items_start(),
                UiAlign::Center => row.items_center(),
                UiAlign::End => row.items_end(),
                UiAlign::Between => row.items_center().justify_between(),
            };
            for (i, ch) in children.iter().enumerate() {
                row = row.child(render_inline_ui_node(
                    ctx,
                    ch,
                    idx * 31 + i + 1,
                    on_event.clone(),
                ));
            }
            row.into_any_element()
        }
        UiNode::Grid { columns, children } => {
            let cols = responsive_grid_columns(*columns, ctx.available_width);
            let mut grid = div().v_flex().w_full().min_w_0().gap_2();
            let child_w = ((ctx.available_width - 16.0) / cols as f32).max(120.0);
            let child_ctx = InlineRenderCtx {
                available_width: child_w,
                ..*ctx
            };
            for (r_idx, chunk) in children.chunks(cols).enumerate() {
                let mut row = div().h_flex().w_full().min_w_0().gap_2().items_stretch();
                for (c_idx, ch) in chunk.iter().enumerate() {
                    let child_idx = idx * 31 + r_idx * cols + c_idx + 1;
                    row = row.child(div().flex_1().min_w_0().child(render_inline_ui_node(
                        &child_ctx,
                        ch,
                        child_idx,
                        on_event.clone(),
                    )));
                }
                for _ in chunk.len()..cols {
                    row = row.child(div().flex_1().min_w_0());
                }
                grid = grid.child(row);
            }
            grid.into_any_element()
        }
        UiNode::Card {
            title,
            subtitle,
            children,
        } => {
            let mut card = div()
                .v_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .p_3()
                .rounded(px(8.0))
                .border_1()
                .border_color(theme.border)
                .bg(theme.sidebar);
            if let Some(t_str) = title {
                card = card.child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(t_str.clone()),
                );
            }
            if let Some(sub) = subtitle {
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(sub.clone()),
                );
            }
            for (i, ch) in children.iter().enumerate() {
                card = card.child(render_inline_ui_node(
                    ctx,
                    ch,
                    idx * 31 + i + 1,
                    on_event.clone(),
                ));
            }
            card.into_any_element()
        }
        UiNode::Scroll {
            max_height,
            children,
        } => {
            let mut sc = div()
                .id(SharedString::from(format!("inline-scroll-{id_prefix}")))
                .v_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .overflow_y_scroll()
                .when_some(*max_height, |d, mh| d.max_h(px(mh as f32)));
            for (i, ch) in children.iter().enumerate() {
                sc = sc.child(render_inline_ui_node(
                    ctx,
                    ch,
                    idx * 31 + i + 1,
                    on_event.clone(),
                ));
            }
            sc.into_any_element()
        }
        UiNode::Accordion { sections } => {
            render_accordion(ctx, &id_prefix, sections, idx, on_event)
        }
        UiNode::Tabs { tabs } => render_tabs(ctx, &id_prefix, tabs, idx, on_event),
        UiNode::Text {
            text,
            size,
            tone,
            bold,
        } => {
            let mut d = div().min_w_0().text_color(tone_color_aa(*tone, theme));
            d = match size {
                UiTextSize::Xs => d.text_xs(),
                UiTextSize::Sm => d.text_sm(),
                UiTextSize::Base => d.text_base(),
                UiTextSize::Lg => d.text_lg(),
            };
            if *bold {
                d = d.font_weight(FontWeight::SEMIBOLD);
            }
            d.child(text.clone()).into_any_element()
        }
        UiNode::Badge { text, tone } => {
            let color = tone_color_aa(*tone, theme);
            div()
                .px_1p5()
                .py(px(1.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(color.opacity(0.45))
                .bg(color.opacity(0.10))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(color)
                .flex_shrink_0()
                .child(text.clone())
                .into_any_element()
        }
        UiNode::Icon { name, label } => {
            let icon_name = resolve_icon_name(name);
            let tip = if label.is_empty() {
                name.clone()
            } else {
                label.clone()
            };
            div()
                .id(SharedString::from(format!("inline-icon-{id_prefix}")))
                .h_flex()
                .items_center()
                .gap_1()
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .child(Icon::new(icon_name).small().text_color(theme.foreground))
                .when(!label.trim().is_empty(), |d| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(theme.foreground)
                            .truncate()
                            .child(label.clone()),
                    )
                })
                .into_any_element()
        }
        UiNode::Markdown { text } => render_lightweight_markdown(text, theme),
        UiNode::KeyValue { key, value, tone } => div()
            .h_flex()
            .flex_wrap()
            .justify_between()
            .items_center()
            .gap_2()
            .w_full()
            .min_w_0()
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .truncate()
                    .child(key.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tone_color_aa(*tone, theme))
                    .truncate()
                    .child(value.clone()),
            )
            .into_any_element(),
        UiNode::EmptyState { title, description } => div()
            .v_flex()
            .items_center()
            .justify_center()
            .gap_1()
            .p_4()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.foreground)
                    .child(title.clone()),
            )
            .when_some(description.clone(), |d, desc| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(desc),
                )
            })
            .into_any_element(),
        UiNode::Divider => div()
            .h(px(1.0))
            .w_full()
            .bg(theme.border)
            .into_any_element(),
        UiNode::Spacer => div().flex_1().into_any_element(),
        UiNode::Metric { label, value } => render_metric(&id_prefix, label, value, theme),
        UiNode::Progress { label, value } => render_progress(&id_prefix, label, *value, theme),
        UiNode::Gauge {
            label,
            value,
            min,
            max,
        } => render_gauge(&id_prefix, label, *value, *min, *max, theme),
        UiNode::Chart { labels, series } => {
            let node_key = format!("chart-{id_prefix}");
            let default_kind = if labels.len() > 16 {
                ChartKind::Line
            } else {
                ChartKind::Bar
            };
            let kind = ctx
                .store
                .chart_kinds
                .get(&node_key)
                .copied()
                .unwrap_or(default_kind);
            let empty_hidden = HashSet::new();
            let hidden = ctx
                .store
                .hidden_chart_series
                .get(&node_key)
                .unwrap_or(&empty_hidden);
            let nk1 = node_key.clone();
            let nk2 = node_key;
            let cb1 = on_event.clone();
            let cb2 = on_event;
            render_chart(
                &id_prefix,
                labels,
                series,
                kind,
                hidden,
                ctx.available_width,
                theme,
                lang,
                move |k, window, cx| {
                    cb1(
                        InlineUiEvent::SetChartKind {
                            node_key: nk1.clone(),
                            kind: k,
                        },
                        window,
                        cx,
                    );
                },
                move |s_idx, window, cx| {
                    cb2(
                        InlineUiEvent::ToggleChartSeries {
                            node_key: nk2.clone(),
                            series_idx: s_idx,
                        },
                        window,
                        cx,
                    );
                },
            )
        }
        UiNode::Table { headers, rows } => render_table(&id_prefix, headers, rows, theme, lang),
        UiNode::Timeline { items } => {
            render_timeline(&id_prefix, items, theme, move |aid, w, cx| {
                on_event(InlineUiEvent::Action { action_id: aid }, w, cx);
            })
        }
        UiNode::Diagram { nodes, edges } => {
            let node_key = format!("diag-{id_prefix}");
            let spec = DiagramSpec::from_ui_diagram(nodes, edges);
            let active = ctx
                .store
                .active_diagram_nodes
                .get(&node_key)
                .map(String::as_str);
            render_diagram(&id_prefix, &spec, active, theme, lang, move |nid, w, cx| {
                on_event(
                    InlineUiEvent::SelectDiagramNode {
                        node_key: node_key.clone(),
                        node_id: nid,
                    },
                    w,
                    cx,
                );
            })
        }
        UiNode::Canvas {
            width,
            height,
            primitives,
        } => {
            let scene = VectorScene::from_ui_canvas(*width, *height, primitives, theme);
            render_vector_scene(&id_prefix, &scene, ctx.available_width, theme)
        }
        UiNode::Svg { source, alt } => render_svg_node(
            &id_prefix,
            source,
            alt,
            ctx.available_width,
            &ctx.store.svg_cache,
            theme,
            lang,
        ),
        UiNode::Button {
            id,
            label,
            action_id,
            variant,
            disabled,
        } => {
            let aid = action_id.clone();
            render_button(&id_prefix, id, label, *variant, *disabled, move |w, cx| {
                on_event(
                    InlineUiEvent::Action {
                        action_id: aid.clone(),
                    },
                    w,
                    cx,
                );
            })
        }
        UiNode::TextInput {
            state_key,
            value,
            placeholder,
            submit_action_id,
            ..
        } => {
            let entity = ctx
                .text_inputs
                .get(&(ctx.scope_id.to_string(), state_key.clone()));
            render_text_input(
                &id_prefix,
                state_key,
                value,
                placeholder.as_deref(),
                entity,
                submit_action_id.as_deref(),
                theme,
                lang,
                move |aid, w, cx| {
                    on_event(InlineUiEvent::Action { action_id: aid }, w, cx);
                },
            )
        }
        UiNode::Slider { control } => {
            let current = ctx
                .store
                .numbers
                .get(&(ctx.scope_id.to_string(), control.state_key.clone()))
                .copied()
                .unwrap_or(control.value);
            let sk = control.state_key.clone();
            let aid = control.action_id.clone();
            render_slider(
                &id_prefix,
                control,
                current,
                theme,
                lang,
                move |v, w, cx| {
                    on_event(
                        InlineUiEvent::SetNumber {
                            state_key: sk.clone(),
                            value: v,
                            action_id: aid.clone(),
                        },
                        w,
                        cx,
                    );
                },
            )
        }
        UiNode::NumberInput { control } => {
            let current = ctx
                .store
                .numbers
                .get(&(ctx.scope_id.to_string(), control.state_key.clone()))
                .copied()
                .unwrap_or(control.value);
            let sk = control.state_key.clone();
            let aid = control.action_id.clone();
            let (min, max, step) = (control.min, control.max, control.step);
            render_number_input(
                &id_prefix,
                control,
                current,
                theme,
                lang,
                move |v, w, cx| {
                    on_event(
                        InlineUiEvent::SetNumber {
                            state_key: sk.clone(),
                            value: clamp_and_step(v, min, max, step),
                            action_id: aid.clone(),
                        },
                        w,
                        cx,
                    );
                },
            )
        }
        UiNode::Checkbox {
            id,
            state_key,
            label,
            checked,
            action_id,
        } => {
            let current = ctx
                .store
                .booleans
                .get(&(ctx.scope_id.to_string(), state_key.clone()))
                .copied()
                .unwrap_or(*checked);
            let sk = state_key.clone();
            let aid = action_id.clone();
            render_checkbox(
                &id_prefix,
                id,
                label,
                current,
                theme,
                lang,
                move |v, w, cx| {
                    on_event(
                        InlineUiEvent::SetBool {
                            state_key: sk.clone(),
                            value: v,
                            action_id: aid.clone(),
                        },
                        w,
                        cx,
                    );
                },
            )
        }
        UiNode::Toggle {
            id,
            state_key,
            label,
            checked,
            action_id,
        } => {
            let current = ctx
                .store
                .booleans
                .get(&(ctx.scope_id.to_string(), state_key.clone()))
                .copied()
                .unwrap_or(*checked);
            let sk = state_key.clone();
            let aid = action_id.clone();
            render_toggle(
                &id_prefix,
                id,
                label,
                current,
                theme,
                lang,
                move |v, w, cx| {
                    on_event(
                        InlineUiEvent::SetBool {
                            state_key: sk.clone(),
                            value: v,
                            action_id: aid.clone(),
                        },
                        w,
                        cx,
                    );
                },
            )
        }
        UiNode::Select {
            id,
            state_key,
            options,
            selected,
            action_id,
        } => {
            let current = ctx
                .store
                .choices
                .get(&(ctx.scope_id.to_string(), state_key.clone()))
                .map(String::as_str)
                .or(selected.as_deref());
            let sk = state_key.clone();
            let aid = action_id.clone();
            render_select(&id_prefix, id, options, current, move |v, w, cx| {
                on_event(
                    InlineUiEvent::SetChoice {
                        state_key: sk.clone(),
                        value: v,
                        action_id: aid.clone(),
                    },
                    w,
                    cx,
                );
            })
        }
        UiNode::Radio { control, selected } => {
            let current = ctx
                .store
                .choices
                .get(&(ctx.scope_id.to_string(), control.state_key.clone()))
                .map(String::as_str)
                .or(selected.as_deref());
            let sk = control.state_key.clone();
            let aid = control.action_id.clone();
            render_radio(&id_prefix, control, current, theme, move |v, w, cx| {
                on_event(
                    InlineUiEvent::SetChoice {
                        state_key: sk.clone(),
                        value: v,
                        action_id: aid.clone(),
                    },
                    w,
                    cx,
                );
            })
        }
        UiNode::SegmentedControl { control, selected } => {
            let current = ctx
                .store
                .choices
                .get(&(ctx.scope_id.to_string(), control.state_key.clone()))
                .map(String::as_str)
                .or(selected.as_deref());
            let sk = control.state_key.clone();
            let aid = control.action_id.clone();
            render_segmented_control(&id_prefix, control, current, theme, move |v, w, cx| {
                on_event(
                    InlineUiEvent::SetChoice {
                        state_key: sk.clone(),
                        value: v,
                        action_id: aid.clone(),
                    },
                    w,
                    cx,
                );
            })
        }
        UiNode::Checklist { control, selected } => {
            let current = ctx
                .store
                .multi_choices
                .get(&(ctx.scope_id.to_string(), control.state_key.clone()))
                .map(Vec::as_slice)
                .unwrap_or(selected.as_slice());
            let sk = control.state_key.clone();
            let aid = control.action_id.clone();
            render_checklist(
                &id_prefix,
                control,
                current,
                theme,
                lang,
                move |v, w, cx| {
                    on_event(
                        InlineUiEvent::ToggleMultiChoice {
                            state_key: sk.clone(),
                            value: v,
                            action_id: aid.clone(),
                        },
                        w,
                        cx,
                    );
                },
            )
        }
        UiNode::List { id, items } => {
            let mut list = div().v_flex().w_full().min_w_0().gap_1();
            for (i, item) in items.iter().enumerate() {
                let action_id = item.action_id.clone();
                let cb = on_event.clone();
                let tone_col = tone_color_aa(item.tone, theme);
                let mut row = div()
                    .id(SharedString::from(format!(
                        "inline-list-{id_prefix}-{id}-{}-{i}",
                        item.id
                    )))
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if item.selected {
                        tone_color_aa(UiTone::Accent, theme)
                    } else {
                        theme.border
                    })
                    .bg(if item.selected {
                        theme.accent.opacity(0.12)
                    } else {
                        theme.background
                    })
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(item.title.clone()),
                            )
                            .when_some(item.subtitle.clone(), |d, sub| {
                                d.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .truncate()
                                        .child(sub),
                                )
                            }),
                    )
                    .when_some(item.badge.clone(), |d, b| {
                        d.child(
                            div()
                                .text_xs()
                                .px_1p5()
                                .rounded(px(4.0))
                                .text_color(tone_col)
                                .bg(tone_col.opacity(0.12))
                                .flex_shrink_0()
                                .child(b),
                        )
                    });
                if let Some(aid) = action_id {
                    row = row
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.list_hover))
                        .on_click(move |_, w, cx| {
                            cx.stop_propagation();
                            cb(
                                InlineUiEvent::Action {
                                    action_id: aid.clone(),
                                },
                                w,
                                cx,
                            );
                        });
                }
                list = list.child(row);
            }
            list.into_any_element()
        }
    }
}

fn render_accordion(
    ctx: &InlineRenderCtx<'_>,
    id_prefix: &str,
    sections: &[UiSection],
    idx: usize,
    on_event: impl Fn(InlineUiEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let theme = ctx.theme;
    let node_key = format!("acc-{id_prefix}");
    let mut col = div()
        .v_flex()
        .w_full()
        .min_w_0()
        .rounded(px(8.0))
        .border_1()
        .border_color(theme.border)
        .overflow_hidden();

    for (s_idx, sec) in sections.iter().enumerate() {
        let is_open = ctx
            .store
            .open_accordions
            .get(&node_key)
            .map(|set| set.contains(&s_idx))
            .unwrap_or(s_idx == 0);
        let nk = node_key.clone();
        let cb = on_event.clone();
        let chevron = if is_open {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };

        let mut item = div()
            .v_flex()
            .w_full()
            .when(s_idx > 0, |d| d.border_t_1().border_color(theme.border))
            .child(
                div()
                    .id(SharedString::from(format!(
                        "inline-acc-hdr-{id_prefix}-{s_idx}"
                    )))
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .bg(theme.sidebar)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.list_hover))
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        cb(
                            InlineUiEvent::ToggleAccordion {
                                node_key: nk.clone(),
                                index: s_idx,
                            },
                            w,
                            cx,
                        );
                    })
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .truncate()
                            .child(sec.label.clone()),
                    )
                    .child(
                        Icon::new(chevron)
                            .xsmall()
                            .text_color(theme.muted_foreground),
                    ),
            );

        if is_open {
            let mut body = div().v_flex().gap_2().p_3().bg(theme.background);
            for (c_idx, ch) in sec.children.iter().enumerate() {
                body = body.child(render_inline_ui_node(
                    ctx,
                    ch,
                    idx * 37 + s_idx * 17 + c_idx + 1,
                    on_event.clone(),
                ));
            }
            item = item.child(body);
        }
        col = col.child(item);
    }

    col.into_any_element()
}

fn render_tabs(
    ctx: &InlineRenderCtx<'_>,
    id_prefix: &str,
    tabs: &[UiSection],
    idx: usize,
    on_event: impl Fn(InlineUiEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let theme = ctx.theme;
    if tabs.is_empty() {
        return div()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(t(ctx.lang, "タブがありません", "No tabs"))
            .into_any_element();
    }
    let node_key = format!("tabs-{id_prefix}");
    let active_idx = ctx
        .store
        .active_tabs
        .get(&node_key)
        .copied()
        .unwrap_or(0)
        .min(tabs.len() - 1);

    let mut header = div()
        .h_flex()
        .flex_wrap()
        .items_center()
        .gap_1()
        .px_2()
        .py_1p5()
        .bg(theme.sidebar)
        .border_b_1()
        .border_color(theme.border);

    for (t_idx, tab) in tabs.iter().enumerate() {
        let active = t_idx == active_idx;
        let nk = node_key.clone();
        let cb = on_event.clone();
        header = header.child(
            div()
                .id(SharedString::from(format!(
                    "inline-tab-btn-{id_prefix}-{t_idx}"
                )))
                .px_2p5()
                .py_1()
                .rounded(px(5.0))
                .cursor_pointer()
                .bg(if active {
                    theme.background
                } else {
                    gpui::transparent_black()
                })
                .border_1()
                .border_color(if active {
                    theme.border
                } else {
                    gpui::transparent_black()
                })
                .hover(|s| s.bg(theme.list_hover))
                .on_click(move |_, w, cx| {
                    cx.stop_propagation();
                    cb(
                        InlineUiEvent::SelectTab {
                            node_key: nk.clone(),
                            index: t_idx,
                        },
                        w,
                        cx,
                    );
                })
                .child(
                    div()
                        .text_xs()
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if active {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .child(tab.label.clone()),
                ),
        );
    }

    let mut panel = div().v_flex().gap_2().p_3().bg(theme.background);
    if let Some(sec) = tabs.get(active_idx) {
        for (c_idx, ch) in sec.children.iter().enumerate() {
            panel = panel.child(render_inline_ui_node(
                ctx,
                ch,
                idx * 41 + active_idx * 19 + c_idx + 1,
                on_event.clone(),
            ));
        }
    }

    div()
        .v_flex()
        .w_full()
        .min_w_0()
        .rounded(px(8.0))
        .border_1()
        .border_color(theme.border)
        .overflow_hidden()
        .child(header)
        .child(panel)
        .into_any_element()
}

/// Lightweight native GPUI Markdown block renderer for `UiNode::Markdown`
/// supporting headings, lists, blockquotes, fenced code blocks, and paragraphs
/// with full CJK/English wrapping.
fn render_lightweight_markdown(text: &str, theme: &Theme) -> AnyElement {
    let mut col = div().v_flex().w_full().min_w_0().gap_1();
    let mut in_code = false;
    let mut code_lines: Vec<&str> = Vec::new();

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            if in_code {
                col = col.child(
                    div()
                        .w_full()
                        .p_2()
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.background)
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(code_lines.join("\n")),
                );
                code_lines.clear();
                in_code = false;
            } else {
                in_code = true;
            }
            continue;
        }
        if in_code {
            code_lines.push(line);
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        if let Some(h) = trimmed.strip_prefix("### ") {
            col = col.child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.foreground)
                    .child(h.to_string()),
            );
        } else if let Some(h) = trimmed.strip_prefix("## ") {
            col = col.child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.foreground)
                    .child(h.to_string()),
            );
        } else if let Some(h) = trimmed.strip_prefix("# ") {
            col = col.child(
                div()
                    .text_base()
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.foreground)
                    .child(h.to_string()),
            );
        } else if let Some(q) = trimmed.strip_prefix("> ") {
            col = col.child(
                div()
                    .pl_2p5()
                    .py_0p5()
                    .border_l_2()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(q.to_string()),
            );
        } else if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            col = col.child(
                div()
                    .h_flex()
                    .items_start()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("•"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(theme.foreground)
                            .child(item.to_string()),
                    ),
            );
        } else {
            col = col.child(
                div()
                    .text_xs()
                    .text_color(theme.foreground)
                    .child(trimmed.to_string()),
            );
        }
    }
    if !code_lines.is_empty() {
        col = col.child(
            div()
                .w_full()
                .p_2()
                .rounded(px(6.0))
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .text_color(theme.foreground)
                .child(code_lines.join("\n")),
        );
    }

    col.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responsive_grid_columns_adapts_to_viewport_width() {
        assert_eq!(responsive_grid_columns(4, 300.0), 1);
        assert_eq!(responsive_grid_columns(4, 480.0), 2);
        assert_eq!(responsive_grid_columns(4, 720.0), 3);
        assert_eq!(responsive_grid_columns(4, 1000.0), 4);
        assert_eq!(responsive_grid_columns(2, 1000.0), 2);
    }

    #[test]
    fn inline_ui_store_collects_and_exports_all_control_types() {
        let mut store = InlineUiStore::default();
        let tree = UiNode::VStack {
            gap: 8,
            padding: 0,
            children: vec![
                UiNode::Slider {
                    control: same_ext_api::ui::UiNumberControl {
                        id: "s1".into(),
                        state_key: "rate".into(),
                        label: "Rate".into(),
                        min: 0.0,
                        max: 10.0,
                        step: 0.5,
                        value: 3.5,
                        action_id: None,
                    },
                },
                UiNode::Checkbox {
                    id: "c1".into(),
                    state_key: "enabled".into(),
                    label: "Enabled".into(),
                    checked: true,
                    action_id: None,
                },
                UiNode::Checklist {
                    control: same_ext_api::ui::UiChoiceControl {
                        id: "cl1".into(),
                        state_key: "tasks".into(),
                        label: "Tasks".into(),
                        options: vec![
                            same_ext_api::ui::UiSelectOption {
                                value: "a".into(),
                                label: "A".into(),
                            },
                            same_ext_api::ui::UiSelectOption {
                                value: "b".into(),
                                label: "B".into(),
                            },
                        ],
                        action_id: None,
                    },
                    selected: vec!["a".into()],
                },
            ],
        };
        store.collect_defaults("scope-1", &tree);
        store.toggle_checklist_item("scope-1", "tasks", "b");

        let mut map = serde_json::Map::new();
        store.export_scope_values("scope-1", &mut map);
        assert_eq!(map["rate"], serde_json::json!(3.5));
        assert_eq!(map["enabled"], serde_json::json!(true));
        assert_eq!(map["tasks"], serde_json::json!(["a", "b"]));
    }
}
