//! Native GPUI data visualization components:
//! Metric, Progress, Gauge, BarChart, LineChart, AreaChart, PieChart, DonutChart,
//! ScatterChart, Table, and Timeline.
//!
//! All charts paint natively via GPUI `canvas` + `PathBuilder` with interactive
//! legend series toggles, hover tooltips, WCAG AA contrast protection, and
//! deterministic data-point upper-bound protection.

use super::theme_contrast::{
    chart_label_color, chart_series_palette, tone_color_aa, tone_graphic_color,
};
use crate::i18n::t;
use gpui::{
    canvas, div, linear_color_stop, linear_gradient, point, prelude::FluentBuilder as _, px,
    AnyElement, FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    PathBuilder, SharedString, StatefulInteractiveElement as _, Styled as _,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::tooltip::Tooltip;
use gpui_component::{Sizable as _, StyledExt as _, Theme};
use same_core::Language;
use same_ext_api::ui::{UiChartKind, UiListItem, UiSeries, UiTone};
use std::collections::HashSet;
use std::f32::consts::PI;

pub const MAX_CHART_POINTS_PER_SERIES: usize = 256;
pub const MAX_CHART_SERIES: usize = 12;
pub const MAX_TABLE_ROWS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChartKind {
    Bar,
    Line,
    Area,
    Pie,
    Donut,
    Scatter,
}

impl ChartKind {
    pub const ALL: [ChartKind; 6] = [
        ChartKind::Bar,
        ChartKind::Line,
        ChartKind::Area,
        ChartKind::Pie,
        ChartKind::Donut,
        ChartKind::Scatter,
    ];

    pub fn label(self, lang: Language) -> &'static str {
        match self {
            ChartKind::Bar => t(lang, "棒", "Bar"),
            ChartKind::Line => t(lang, "折れ線", "Line"),
            ChartKind::Area => t(lang, "面", "Area"),
            ChartKind::Pie => t(lang, "円", "Pie"),
            ChartKind::Donut => t(lang, "ドーナツ", "Donut"),
            ChartKind::Scatter => t(lang, "散布", "Scatter"),
        }
    }
}

impl From<UiChartKind> for ChartKind {
    fn from(kind: UiChartKind) -> Self {
        match kind {
            UiChartKind::Bar => Self::Bar,
            UiChartKind::Line => Self::Line,
            UiChartKind::Area => Self::Area,
            UiChartKind::Pie => Self::Pie,
            UiChartKind::Donut => Self::Donut,
            UiChartKind::Scatter => Self::Scatter,
        }
    }
}

fn uses_combined_plot(series: &[UiSeries], overridden: bool) -> bool {
    !overridden
        && [UiChartKind::Bar, UiChartKind::Line]
            .iter()
            .all(|kind| series.iter().any(|series| series.chart_type == Some(*kind)))
}

/// Normalized, point-clamped chart dataset ready for painting.
#[derive(Debug, Clone)]
pub struct PreparedChartData {
    pub labels: Vec<String>,
    pub series: Vec<UiSeries>,
    pub clamped: bool,
    pub original_points: usize,
}

/// Enforces `MAX_CHART_SERIES` and `MAX_CHART_POINTS_PER_SERIES` with
/// deterministic stride downsampling so huge datasets stay smooth.
pub fn prepare_chart_data(labels: &[String], series: &[UiSeries]) -> PreparedChartData {
    let series_clamped = series.len() > MAX_CHART_SERIES;
    let limited_series = &series[..series.len().min(MAX_CHART_SERIES)];
    let n_points = labels.len();
    if n_points <= MAX_CHART_POINTS_PER_SERIES {
        return PreparedChartData {
            labels: labels.to_vec(),
            series: limited_series.to_vec(),
            clamped: series_clamped,
            original_points: n_points,
        };
    }

    let step = (n_points as f64) / (MAX_CHART_POINTS_PER_SERIES as f64);
    let mut indices = Vec::with_capacity(MAX_CHART_POINTS_PER_SERIES);
    for i in 0..MAX_CHART_POINTS_PER_SERIES {
        let idx = ((i as f64) * step).floor() as usize;
        indices.push(idx.min(n_points - 1));
    }
    let sampled_labels = indices.iter().map(|&i| labels[i].clone()).collect();
    let sampled_series = limited_series
        .iter()
        .map(|s| UiSeries {
            chart_type: s.chart_type,
            label: s.label.clone(),
            values: indices
                .iter()
                .map(|&i| s.values.get(i).copied().unwrap_or(0.0))
                .collect(),
        })
        .collect();
    PreparedChartData {
        labels: sampled_labels,
        series: sampled_series,
        clamped: true,
        original_points: n_points,
    }
}

/// Formats numbers compactly for axis ticks and KPI badges without overflow.
pub fn format_compact_number(v: f64) -> String {
    if !v.is_finite() {
        return "—".to_string();
    }
    let abs = v.abs();
    if abs >= 1_000_000_000_000.0 {
        format!("{:.2}T", v / 1_000_000_000_000.0)
    } else if abs >= 1_000_000_000.0 {
        format!("{:.2}B", v / 1_000_000_000.0)
    } else if abs >= 1_000_000.0 {
        format!("{:.2}M", v / 1_000_000.0)
    } else if abs >= 10_000.0 {
        format!("{:.1}K", v / 1_000.0)
    } else if (v - v.round()).abs() < 1e-6 {
        format!("{:.0}", v)
    } else {
        format!("{:.2}", v)
    }
}

/// Renders a responsive KPI `Metric` card with overflow-safe value display and tooltip.
pub fn render_metric(id_prefix: &str, label: &str, value: &str, theme: &Theme) -> AnyElement {
    let tip = format!("{label}: {value}");
    div()
        .id(SharedString::from(format!("inline-metric-{id_prefix}")))
        .v_flex()
        .gap_1()
        .min_w(px(110.0))
        .max_w_full()
        .p_3()
        .rounded(px(8.0))
        .border_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .truncate()
                .child(label.to_string()),
        )
        .child(
            div()
                .text_lg()
                .font_weight(FontWeight::BOLD)
                .text_color(theme.foreground)
                .truncate()
                .child(value.to_string()),
        )
        .into_any_element()
}

/// Renders a linear `Progress` bar (0.0..=1.0) with WCAG AA contrast and percentage label.
pub fn render_progress(id_prefix: &str, label: &str, value: f64, theme: &Theme) -> AnyElement {
    let frac = if value.is_finite() {
        value.clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let pct = (frac * 100.0).round() as u32;
    let fill_color = tone_graphic_color(UiTone::Accent, theme);
    let track_color = theme.border;
    let tip = format!("{label}: {pct}%");

    div()
        .id(SharedString::from(format!("inline-progress-{id_prefix}")))
        .v_flex()
        .gap_1()
        .w_full()
        .min_w_0()
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .child(
            div()
                .h_flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .truncate()
                        .child(label.to_string()),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(tone_color_aa(UiTone::Accent, theme))
                        .child(format!("{pct}%")),
                ),
        )
        .child(
            div()
                .w_full()
                .h(px(8.0))
                .rounded_full()
                .bg(track_color)
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .rounded_full()
                        .bg(fill_color)
                        .w(gpui::relative(frac)),
                ),
        )
        .into_any_element()
}

/// Computes normalized 0..=1 ratio for a gauge value in `[min, max]`.
pub fn gauge_ratio(value: f64, min: f64, max: f64) -> f32 {
    if !value.is_finite() || !min.is_finite() || !max.is_finite() || max <= min {
        return 0.0;
    }
    ((value - min) / (max - min)).clamp(0.0, 1.0) as f32
}

/// Renders a semicircular `Gauge` natively with GPUI `canvas` + `PathBuilder`.
pub fn render_gauge(
    id_prefix: &str,
    label: &str,
    value: f64,
    min: f64,
    max: f64,
    theme: &Theme,
) -> AnyElement {
    let ratio = gauge_ratio(value, min, max);
    let track_color = theme.border;
    let tone = if ratio >= 0.85 {
        UiTone::Danger
    } else if ratio >= 0.65 {
        UiTone::Warning
    } else {
        UiTone::Accent
    };
    let fill_color = tone_graphic_color(tone, theme);
    let val_text = format_compact_number(value);
    let min_text = format_compact_number(min);
    let max_text = format_compact_number(max);
    let tip = format!("{label}: {val_text} ({min_text} – {max_text})");

    let arc_canvas = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let cx = f32::from(bounds.origin.x) + f32::from(bounds.size.width) * 0.5;
            let cy = f32::from(bounds.origin.y) + f32::from(bounds.size.height) - 10.0;
            let r = (f32::from(bounds.size.width) * 0.42)
                .min(f32::from(bounds.size.height) - 18.0)
                .max(16.0);
            paint_semicircle_arc(cx, cy, r, 1.0, 8.0, track_color, window);
            if ratio > 0.001 {
                paint_semicircle_arc(cx, cy, r, ratio, 8.0, fill_color, window);
            }
        },
    )
    .w(px(148.0))
    .h(px(84.0));

    div()
        .id(SharedString::from(format!("inline-gauge-{id_prefix}")))
        .v_flex()
        .items_center()
        .gap_1()
        .p_3()
        .rounded(px(8.0))
        .border_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .child(
            div()
                .relative()
                .w(px(148.0))
                .h(px(84.0))
                .child(arc_canvas)
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom(px(8.0))
                        .flex()
                        .justify_center()
                        .text_base()
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.foreground)
                        .child(val_text),
                ),
        )
        .child(
            div()
                .h_flex()
                .w(px(148.0))
                .justify_between()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(min_text)
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .truncate()
                        .child(label.to_string()),
                )
                .child(max_text),
        )
        .into_any_element()
}

fn paint_semicircle_arc(
    cx: f32,
    cy: f32,
    radius: f32,
    fraction: f32,
    stroke_w: f32,
    color: Hsla,
    window: &mut gpui::Window,
) {
    let steps = ((fraction * 36.0).ceil() as usize).max(2);
    let mut pb = PathBuilder::stroke(px(stroke_w));
    for i in 0..=steps {
        let t = (i as f32 / steps as f32) * fraction;
        let angle = PI - t * PI; // PI (left) -> 0 (right)
        let x = cx + radius * angle.cos();
        let y = cy - radius * angle.sin();
        if i == 0 {
            pb.move_to(point(px(x), px(y)));
        } else {
            pb.line_to(point(px(x), px(y)));
        }
    }
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
}

pub struct ChartView<'a> {
    pub id_prefix: &'a str,
    pub kind: ChartKind,
    pub overridden: bool,
    pub hidden_series: &'a HashSet<usize>,
    pub available_width: f32,
    pub theme: &'a Theme,
    pub lang: Language,
}

/// Renders any of the 6 chart types (`Bar`, `Line`, `Area`, `Pie`, `Donut`, `Scatter`)
/// natively using GPUI `canvas` + `PathBuilder`, with interactive legend toggles,
/// chart-type switcher, hover tooltips, and data-point upper-bound protection.
pub fn render_chart(
    view: ChartView<'_>,
    labels: &[String],
    series: &[UiSeries],
    on_select_kind: impl Fn(ChartKind, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
    on_toggle_series: impl Fn(usize, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let ChartView {
        id_prefix,
        kind,
        overridden,
        hidden_series,
        available_width,
        theme,
        lang,
    } = view;
    let prepared = prepare_chart_data(labels, series);
    let palette = chart_series_palette(theme);
    let chart_w = available_width.clamp(240.0, 680.0);
    let chart_h = 200.0f32;

    // Header: chart kind switcher + optional downsampling badge
    let mut kind_bar = div().h_flex().flex_wrap().items_center().gap_1();
    for k in ChartKind::ALL {
        let active = k == kind;
        let cb = on_select_kind.clone();
        kind_bar = kind_bar.child(
            Button::new(SharedString::from(format!(
                "chart-kind-{id_prefix}-{:?}",
                k
            )))
            .xsmall()
            .toggled(active)
            .when(active, |b| b.primary())
            .when(!active, |b| b.ghost())
            .label(k.label(lang))
            .on_click(move |_, window, cx| cb(k, window, cx)),
        );
    }

    let mut header = div()
        .h_flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .child(kind_bar);
    if prepared.clamped {
        header = header.child(
            div()
                .px_1p5()
                .py(px(1.0))
                .rounded(px(4.0))
                .bg(tone_graphic_color(UiTone::Warning, theme).opacity(0.14))
                .text_xs()
                .text_color(tone_color_aa(UiTone::Warning, theme))
                .child(match lang {
                    Language::Ja => format!(
                        "上限保護: {}→{} 点",
                        prepared.original_points,
                        prepared.labels.len()
                    ),
                    Language::En => format!(
                        "Sampled: {}→{} pts",
                        prepared.original_points,
                        prepared.labels.len()
                    ),
                }),
        );
    }

    // Legend with clickable series visibility toggles
    let mut legend = div().h_flex().flex_wrap().items_center().gap_1p5();
    for (s_idx, s) in prepared.series.iter().enumerate() {
        let hidden = hidden_series.contains(&s_idx);
        let swatch = palette[s_idx % palette.len()];
        let text_col = if hidden {
            theme.muted_foreground
        } else {
            chart_label_color(swatch, theme)
        };
        let cb = on_toggle_series.clone();
        let tip = if hidden {
            format!(
                "{} ({})",
                s.label,
                t(lang, "クリックで表示", "Click to show")
            )
        } else {
            format!(
                "{} ({})",
                s.label,
                t(lang, "クリックで非表示", "Click to hide")
            )
        };
        legend = legend.child(
            div()
                .id(SharedString::from(format!(
                    "chart-legend-{id_prefix}-{s_idx}"
                )))
                .h_flex()
                .items_center()
                .gap_1()
                .px_2()
                .py(px(2.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(if hidden {
                    theme.border
                } else {
                    swatch.opacity(0.5)
                })
                .bg(if hidden {
                    theme.background
                } else {
                    swatch.opacity(0.10)
                })
                .cursor_pointer()
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_click(move |_, window, cx| cb(s_idx, window, cx))
                .child(div().size(px(8.0)).rounded_full().bg(if hidden {
                    theme.border
                } else {
                    swatch
                }))
                .child(div().text_xs().text_color(text_col).child(s.label.clone())),
        );
    }

    let visible_series: Vec<(usize, &UiSeries, Hsla)> = prepared
        .series
        .iter()
        .enumerate()
        .filter(|(i, _)| !hidden_series.contains(i))
        .map(|(i, s)| (i, s, palette[i % palette.len()]))
        .collect();

    let combo = uses_combined_plot(&prepared.series, overridden);
    let plot_el = if visible_series.is_empty() || prepared.labels.is_empty() {
        div()
            .h(px(120.0))
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(t(
                lang,
                "表示するデータ系列がありません",
                "No visible data series",
            ))
            .into_any_element()
    } else {
        match if combo { ChartKind::Bar } else { kind } {
            ChartKind::Bar => render_bar_plot(
                id_prefix,
                &prepared.labels,
                &visible_series,
                chart_w,
                chart_h,
                theme,
                combo,
            ),
            ChartKind::Line => render_line_or_area_plot(
                id_prefix,
                &prepared.labels,
                &visible_series,
                chart_w,
                chart_h,
                false,
                theme,
            ),
            ChartKind::Area => render_line_or_area_plot(
                id_prefix,
                &prepared.labels,
                &visible_series,
                chart_w,
                chart_h,
                true,
                theme,
            ),
            ChartKind::Scatter => render_scatter_plot(
                id_prefix,
                &prepared.labels,
                &visible_series,
                chart_w,
                chart_h,
                theme,
            ),
            ChartKind::Pie => render_pie_or_donut_plot(
                id_prefix,
                &prepared.labels,
                &visible_series,
                chart_h,
                false,
                theme,
                lang,
            ),
            ChartKind::Donut => render_pie_or_donut_plot(
                id_prefix,
                &prepared.labels,
                &visible_series,
                chart_h,
                true,
                theme,
                lang,
            ),
        }
    };

    div()
        .v_flex()
        .gap_2()
        .w_full()
        .min_w_0()
        .p_3()
        .rounded(px(8.0))
        .border_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
        .child(header)
        .child(legend)
        .child(plot_el)
        .into_any_element()
}

fn value_bounds(visible_series: &[(usize, &UiSeries, Hsla)], include_zero: bool) -> (f64, f64) {
    let mut min_v = if include_zero { 0.0 } else { f64::INFINITY };
    let mut max_v = if include_zero { 0.0 } else { f64::NEG_INFINITY };
    for (_, s, _) in visible_series {
        for &v in &s.values {
            if v.is_finite() {
                min_v = min_v.min(v);
                max_v = max_v.max(v);
            }
        }
    }
    if !min_v.is_finite() || !max_v.is_finite() {
        return (0.0, 1.0);
    }
    if (max_v - min_v).abs() < 1e-9 {
        return (min_v - 1.0, max_v + 1.0);
    }
    (min_v, max_v)
}

type BarRect = (f32, f32, f32, f32, Hsla, String);
type ColoredLine = (Vec<(f32, f32)>, Hsla);

struct BarPlotGeometry {
    rects: Vec<BarRect>,
    lines: Vec<ColoredLine>,
    pad_l: f32,
    pad_t: f32,
    plot_w: f32,
    plot_h: f32,
    min_v: f64,
    max_v: f64,
}

fn bar_plot_geometry(
    labels: &[String],
    visible_series: &[(usize, &UiSeries, Hsla)],
    width: f32,
    height: f32,
    combo: bool,
) -> BarPlotGeometry {
    let pad_l = 44.0f32;
    let pad_r = 12.0f32;
    let pad_t = 10.0f32;
    let pad_b = 26.0f32;
    let plot_w = (width - pad_l - pad_r).max(60.0);
    let plot_h = (height - pad_t - pad_b).max(60.0);
    let (min_v, max_v) = value_bounds(visible_series, true);
    let range = (max_v - min_v).max(1e-9);
    let n_cat = labels.len().max(1);
    let (lines, bars): (Vec<_>, Vec<_>) = visible_series
        .iter()
        .copied()
        .partition(|(_, s, _)| combo && s.chart_type == Some(UiChartKind::Line));
    let n_ser = bars.len().max(1);
    let cat_w = plot_w / n_cat as f32;
    let group_w = (cat_w * 0.78).max(4.0);
    let bar_w = (group_w / n_ser as f32).clamp(2.0, 36.0);
    let zero_y = pad_t + plot_h * (1.0 - ((0.0 - min_v) / range) as f32);

    let mut rects = Vec::new();
    for (c_idx, cat_label) in labels.iter().enumerate() {
        let gx = pad_l + c_idx as f32 * cat_w + (cat_w - bar_w * n_ser as f32) * 0.5;
        for (s_pos, (_, s, color)) in bars.iter().enumerate() {
            let v = s.values.get(c_idx).copied().unwrap_or(0.0);
            let y_val = pad_t + plot_h * (1.0 - ((v - min_v) / range) as f32);
            let top = y_val.min(zero_y);
            let h = (y_val - zero_y).abs().max(2.0);
            let x = gx + s_pos as f32 * bar_w;
            let tip = format!("{} — {}: {}", cat_label, s.label, format_compact_number(v));
            rects.push((x, top, (bar_w - 1.5).max(2.0), h, *color, tip));
        }
    }

    let lines: Vec<_> = lines
        .into_iter()
        .map(|(_, series, color)| {
            let points: Vec<_> = series
                .values
                .iter()
                .take(n_cat)
                .enumerate()
                .map(|(i, value)| {
                    (
                        pad_l + (i as f32 + 0.5) * cat_w,
                        pad_t + plot_h * (1.0 - ((value - min_v) / range) as f32),
                    )
                })
                .collect();
            (points, color)
        })
        .collect();
    BarPlotGeometry {
        rects,
        lines,
        pad_l,
        pad_t,
        plot_w,
        plot_h,
        min_v,
        max_v,
    }
}

fn render_bar_plot(
    id_prefix: &str,
    labels: &[String],
    visible_series: &[(usize, &UiSeries, Hsla)],
    width: f32,
    height: f32,
    theme: &Theme,
    combo: bool,
) -> AnyElement {
    let BarPlotGeometry {
        rects,
        lines,
        pad_l,
        pad_t,
        plot_w,
        plot_h,
        min_v,
        max_v,
    } = bar_plot_geometry(labels, visible_series, width, height, combo);
    let paint_rects: Vec<(f32, f32, f32, f32, Hsla)> = rects
        .iter()
        .map(|(x, y, w, h, c, _)| (*x, *y, *w, *h, *c))
        .collect();
    let grid_color = theme.border;

    let chart_canvas = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            // Horizontal gridlines
            for step in 0..=4 {
                let y = oy + pad_t + plot_h * (step as f32 / 4.0);
                let mut pb = PathBuilder::stroke(px(1.0));
                pb.move_to(point(px(ox + pad_l), px(y)));
                pb.line_to(point(px(ox + pad_l + plot_w), px(y)));
                if let Ok(p) = pb.build() {
                    window.paint_path(p, grid_color.opacity(0.6));
                }
            }
            for (x, y, w, h, color) in &paint_rects {
                let mut pb = PathBuilder::fill();
                pb.move_to(point(px(ox + *x), px(oy + *y)));
                pb.line_to(point(px(ox + *x + *w), px(oy + *y)));
                pb.line_to(point(px(ox + *x + *w), px(oy + *y + *h)));
                pb.line_to(point(px(ox + *x), px(oy + *y + *h)));
                pb.close();
                if let Ok(p) = pb.build() {
                    window.paint_path(p, *color);
                }
            }
            for (points, color) in &lines {
                paint_line(points, *color, (ox, oy), window);
            }
        },
    )
    .w(px(width))
    .h(px(height));

    let mut container = div()
        .relative()
        .w(px(width))
        .h(px(height))
        .child(chart_canvas);

    // Y-axis ticks
    container = add_y_axis_labels(container, min_v, max_v, pad_t, plot_h, pad_l, theme);
    // X-axis ticks (sparse if many labels)
    container = add_x_axis_labels(container, labels, pad_l, plot_w, height - 18.0, theme);

    // Interactive hover targets for tooltips (cap at 96 targets for lightness)
    let target_step = (rects.len() / 96).max(1);
    for (idx, (x, y, w, h, color, tip)) in rects.into_iter().enumerate().step_by(target_step) {
        container = container.child(
            div()
                .id(SharedString::from(format!("bar-hit-{id_prefix}-{idx}")))
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(w.max(6.0)))
                .h(px(h.max(8.0)))
                .hover(move |s| s.bg(color.opacity(0.25)))
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)),
        );
    }

    container.into_any_element()
}

fn render_line_or_area_plot(
    id_prefix: &str,
    labels: &[String],
    visible_series: &[(usize, &UiSeries, Hsla)],
    width: f32,
    height: f32,
    filled_area: bool,
    theme: &Theme,
) -> AnyElement {
    let pad_l = 44.0f32;
    let pad_r = 14.0f32;
    let pad_t = 12.0f32;
    let pad_b = 26.0f32;
    let plot_w = (width - pad_l - pad_r).max(60.0);
    let plot_h = (height - pad_t - pad_b).max(60.0);
    let (min_v, max_v) = value_bounds(visible_series, filled_area);
    let range = (max_v - min_v).max(1e-9);
    let n_pts = labels.len().max(1);
    let base_y = pad_t + plot_h;

    let mut series_paths: Vec<(Vec<(f32, f32)>, Hsla)> = Vec::new();
    let mut hit_points: Vec<(f32, f32, Hsla, String)> = Vec::new();

    for (_, s, color) in visible_series {
        let mut pts = Vec::with_capacity(n_pts);
        for (i, lbl) in labels.iter().enumerate() {
            let v = s.values.get(i).copied().unwrap_or(0.0);
            let x = if n_pts == 1 {
                pad_l + plot_w * 0.5
            } else {
                pad_l + (i as f32 / (n_pts - 1) as f32) * plot_w
            };
            let y = pad_t + plot_h * (1.0 - ((v - min_v) / range) as f32);
            pts.push((x, y));
            hit_points.push((
                x,
                y,
                *color,
                format!("{} — {}: {}", lbl, s.label, format_compact_number(v)),
            ));
        }
        series_paths.push((pts, *color));
    }

    let grid_color = theme.border;
    let chart_canvas = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            for step in 0..=4 {
                let y = oy + pad_t + plot_h * (step as f32 / 4.0);
                let mut pb = PathBuilder::stroke(px(1.0));
                pb.move_to(point(px(ox + pad_l), px(y)));
                pb.line_to(point(px(ox + pad_l + plot_w), px(y)));
                if let Ok(p) = pb.build() {
                    window.paint_path(p, grid_color.opacity(0.6));
                }
            }
            for (pts, color) in &series_paths {
                if pts.is_empty() {
                    continue;
                }
                if filled_area && pts.len() >= 2 {
                    let mut area = PathBuilder::fill();
                    area.move_to(point(px(ox + pts[0].0), px(oy + base_y)));
                    for (x, y) in pts {
                        area.line_to(point(px(ox + *x), px(oy + *y)));
                    }
                    area.line_to(point(px(ox + pts[pts.len() - 1].0), px(oy + base_y)));
                    area.close();
                    if let Ok(path) = area.build() {
                        let grad = linear_gradient(
                            180.0,
                            linear_color_stop(color.opacity(0.35), 0.0),
                            linear_color_stop(color.opacity(0.03), 1.0),
                        );
                        window.paint_path(path, grad);
                    }
                }
                paint_line(pts, *color, (ox, oy), window);
            }
        },
    )
    .w(px(width))
    .h(px(height));

    let mut container = div()
        .relative()
        .w(px(width))
        .h(px(height))
        .child(chart_canvas);
    container = add_y_axis_labels(container, min_v, max_v, pad_t, plot_h, pad_l, theme);
    container = add_x_axis_labels(container, labels, pad_l, plot_w, height - 18.0, theme);

    let step = (hit_points.len() / 96).max(1);
    for (idx, (x, y, color, tip)) in hit_points.into_iter().enumerate().step_by(step) {
        container = container.child(
            div()
                .id(SharedString::from(format!("line-hit-{id_prefix}-{idx}")))
                .absolute()
                .left(px(x - 6.0))
                .top(px(y - 6.0))
                .size(px(12.0))
                .rounded_full()
                .hover(move |s| s.bg(color.opacity(0.35)))
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)),
        );
    }

    container.into_any_element()
}

fn render_scatter_plot(
    id_prefix: &str,
    labels: &[String],
    visible_series: &[(usize, &UiSeries, Hsla)],
    width: f32,
    height: f32,
    theme: &Theme,
) -> AnyElement {
    let pad_l = 44.0f32;
    let pad_r = 14.0f32;
    let pad_t = 12.0f32;
    let pad_b = 26.0f32;
    let plot_w = (width - pad_l - pad_r).max(60.0);
    let plot_h = (height - pad_t - pad_b).max(60.0);
    let (min_v, max_v) = value_bounds(visible_series, false);
    let range = (max_v - min_v).max(1e-9);
    let n_pts = labels.len().max(1);

    let mut dots: Vec<(f32, f32, Hsla, String)> = Vec::new();
    for (s_pos, (_, s, color)) in visible_series.iter().enumerate() {
        let jitter = (s_pos as f32 - (visible_series.len() as f32 - 1.0) * 0.5) * 3.0;
        for (i, lbl) in labels.iter().enumerate() {
            let v = s.values.get(i).copied().unwrap_or(0.0);
            let x = if n_pts == 1 {
                pad_l + plot_w * 0.5 + jitter
            } else {
                (pad_l + (i as f32 / (n_pts - 1) as f32) * plot_w + jitter)
                    .clamp(pad_l + 4.0, pad_l + plot_w - 4.0)
            };
            let y = pad_t + plot_h * (1.0 - ((v - min_v) / range) as f32);
            dots.push((
                x,
                y,
                *color,
                format!("{} — {}: {}", lbl, s.label, format_compact_number(v)),
            ));
        }
    }

    let paint_dots: Vec<(f32, f32, Hsla)> = dots.iter().map(|(x, y, c, _)| (*x, *y, *c)).collect();
    let grid_color = theme.border;
    let chart_canvas = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            for step in 0..=4 {
                let y = oy + pad_t + plot_h * (step as f32 / 4.0);
                let mut pb = PathBuilder::stroke(px(1.0));
                pb.move_to(point(px(ox + pad_l), px(y)));
                pb.line_to(point(px(ox + pad_l + plot_w), px(y)));
                if let Ok(p) = pb.build() {
                    window.paint_path(p, grid_color.opacity(0.6));
                }
            }
            for (x, y, color) in &paint_dots {
                paint_filled_circle(ox + *x, oy + *y, 4.5, *color, window);
            }
        },
    )
    .w(px(width))
    .h(px(height));

    let mut container = div()
        .relative()
        .w(px(width))
        .h(px(height))
        .child(chart_canvas);
    container = add_y_axis_labels(container, min_v, max_v, pad_t, plot_h, pad_l, theme);
    container = add_x_axis_labels(container, labels, pad_l, plot_w, height - 18.0, theme);

    let step = (dots.len() / 96).max(1);
    for (idx, (x, y, color, tip)) in dots.into_iter().enumerate().step_by(step) {
        container = container.child(
            div()
                .id(SharedString::from(format!("scatter-hit-{id_prefix}-{idx}")))
                .absolute()
                .left(px(x - 6.0))
                .top(px(y - 6.0))
                .size(px(12.0))
                .rounded_full()
                .hover(move |s| s.bg(color.opacity(0.35)))
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)),
        );
    }

    container.into_any_element()
}

/// Computes normalized pie slice angles `(start_rad, end_rad, value, fraction)`
/// for positive finite values.
pub fn compute_pie_slices(values: &[f64]) -> Vec<(f32, f32, f64, f64)> {
    let total: f64 = values
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v > 0.0)
        .sum();
    if total <= 0.0 {
        return Vec::new();
    }
    let mut angle = -PI / 2.0;
    let mut out = Vec::with_capacity(values.len());
    for &v in values {
        let clamped = if v.is_finite() && v > 0.0 { v } else { 0.0 };
        let frac = clamped / total;
        let sweep = (frac as f32) * 2.0 * PI;
        out.push((angle, angle + sweep, clamped, frac));
        angle += sweep;
    }
    out
}

fn render_pie_or_donut_plot(
    id_prefix: &str,
    labels: &[String],
    visible_series: &[(usize, &UiSeries, Hsla)],
    height: f32,
    donut: bool,
    theme: &Theme,
    lang: Language,
) -> AnyElement {
    // Use the first visible series for slice proportions.
    let (_, primary, _) = visible_series[0];
    let slices = compute_pie_slices(&primary.values);
    let palette = chart_series_palette(theme);
    let total: f64 = primary
        .values
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v > 0.0)
        .sum();
    let dia = (height - 16.0).clamp(120.0, 180.0);
    let outer_r = dia * 0.46;
    let inner_r = if donut { outer_r * 0.56 } else { 0.0 };

    let paint_slices: Vec<(f32, f32, Hsla)> = slices
        .iter()
        .enumerate()
        .filter(|(_, (a, b, _, _))| (b - a) > 0.002)
        .map(|(i, (a, b, _, _))| (*a, *b, palette[i % palette.len()]))
        .collect();
    let bg_hole = theme.sidebar;

    let pie_canvas = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let cx = f32::from(bounds.origin.x) + f32::from(bounds.size.width) * 0.5;
            let cy = f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.5;
            for (start, end, color) in &paint_slices {
                let sweep = end - start;
                let steps = ((sweep / (PI / 18.0)).ceil() as usize).max(3);
                let mut pb = PathBuilder::fill();
                pb.move_to(point(px(cx), px(cy)));
                for step in 0..=steps {
                    let a = start + sweep * (step as f32 / steps as f32);
                    pb.line_to(point(
                        px(cx + outer_r * a.cos()),
                        px(cy + outer_r * a.sin()),
                    ));
                }
                pb.close();
                if let Ok(path) = pb.build() {
                    window.paint_path(path, *color);
                }
            }
            if inner_r > 1.0 {
                paint_filled_circle(cx, cy, inner_r, bg_hole, window);
            }
        },
    )
    .w(px(dia))
    .h(px(dia));

    let mut wheel = div()
        .relative()
        .flex_shrink_0()
        .w(px(dia))
        .h(px(dia))
        .child(pie_canvas);
    if donut {
        wheel = wheel.child(
            div()
                .absolute()
                .inset_0()
                .v_flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(t(lang, "合計", "Total")),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.foreground)
                        .child(format_compact_number(total)),
                ),
        );
    }

    // Breakdown list with hover tooltips
    let mut breakdown = div().v_flex().flex_1().min_w(px(140.0)).gap_1();
    for (idx, (_, _, val, frac)) in slices.iter().enumerate() {
        let lbl = labels
            .get(idx)
            .cloned()
            .unwrap_or_else(|| format!("#{}", idx + 1));
        let col = palette[idx % palette.len()];
        let pct = (frac * 100.0).round() as u32;
        let tip = format!("{lbl}: {} ({pct}%)", format_compact_number(*val));
        breakdown = breakdown.child(
            div()
                .id(SharedString::from(format!("pie-row-{id_prefix}-{idx}")))
                .h_flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_1p5()
                .py(px(2.0))
                .rounded(px(4.0))
                .hover(|s| s.bg(theme.list_hover))
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1p5()
                        .min_w_0()
                        .child(div().size(px(8.0)).rounded_full().bg(col).flex_shrink_0())
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.foreground)
                                .truncate()
                                .child(lbl),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .flex_shrink_0()
                        .child(format!("{} ({pct}%)", format_compact_number(*val))),
                ),
        );
    }

    div()
        .h_flex()
        .flex_wrap()
        .items_center()
        .gap_4()
        .child(wheel)
        .child(breakdown)
        .into_any_element()
}

fn paint_line(points: &[(f32, f32)], color: Hsla, (ox, oy): (f32, f32), window: &mut gpui::Window) {
    if let Some(((x, y), rest)) = points.split_first().filter(|(_, rest)| !rest.is_empty()) {
        let mut line = PathBuilder::stroke(px(2.0));
        line.move_to(point(px(ox + *x), px(oy + *y)));
        for (x, y) in rest {
            line.line_to(point(px(ox + *x), px(oy + *y)));
        }
        if let Ok(path) = line.build() {
            window.paint_path(path, color);
        }
    }
    for (x, y) in points {
        paint_filled_circle(ox + *x, oy + *y, 3.0, color, window);
    }
}

fn paint_filled_circle(cx: f32, cy: f32, radius: f32, color: Hsla, window: &mut gpui::Window) {
    let steps = 20;
    let mut pb = PathBuilder::fill();
    for i in 0..=steps {
        let a = (i as f32 / steps as f32) * 2.0 * PI;
        let x = cx + radius * a.cos();
        let y = cy + radius * a.sin();
        if i == 0 {
            pb.move_to(point(px(x), px(y)));
        } else {
            pb.line_to(point(px(x), px(y)));
        }
    }
    pb.close();
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
}

fn add_y_axis_labels(
    mut container: gpui::Div,
    min_v: f64,
    max_v: f64,
    pad_t: f32,
    plot_h: f32,
    pad_l: f32,
    theme: &Theme,
) -> gpui::Div {
    for step in 0..=4 {
        let frac = step as f32 / 4.0;
        let val = max_v - (max_v - min_v) * frac as f64;
        let y = pad_t + plot_h * frac - 6.0;
        container = container.child(
            div()
                .absolute()
                .left_0()
                .top(px(y))
                .w(px(pad_l - 6.0))
                .flex()
                .justify_end()
                .text_xs()
                .text_color(theme.muted_foreground)
                .truncate()
                .child(format_compact_number(val)),
        );
    }
    container
}

fn add_x_axis_labels(
    mut container: gpui::Div,
    labels: &[String],
    pad_l: f32,
    plot_w: f32,
    top_y: f32,
    theme: &Theme,
) -> gpui::Div {
    if labels.is_empty() {
        return container;
    }
    let max_ticks = (plot_w / 56.0).floor().max(2.0) as usize;
    let step = (labels.len() / max_ticks).max(1);
    let slot_w = plot_w / labels.len() as f32;
    for (i, lbl) in labels.iter().enumerate().step_by(step) {
        let x = pad_l + i as f32 * slot_w;
        container = container.child(
            div()
                .absolute()
                .left(px(x))
                .top(px(top_y))
                .w(px((slot_w * step as f32).clamp(32.0, 96.0)))
                .text_xs()
                .text_color(theme.muted_foreground)
                .truncate()
                .child(lbl.clone()),
        );
    }
    container
}

/// Renders a responsive `Table` with horizontal scroll fallback, numeric
/// right-alignment detection, and row-limit protection.
pub fn render_table(
    id_prefix: &str,
    headers: &[String],
    rows: &[Vec<String>],
    theme: &Theme,
    lang: Language,
) -> AnyElement {
    let truncated = rows.len() > MAX_TABLE_ROWS;
    let visible_rows = &rows[..rows.len().min(MAX_TABLE_ROWS)];
    let col_count = headers.len().max(1);
    let min_table_w = (col_count as f32 * 96.0).min(960.0);

    let mut header_row = div()
        .h_flex()
        .w_full()
        .min_w(px(min_table_w))
        .px_2()
        .py_1p5()
        .bg(theme.sidebar)
        .border_b_1()
        .border_color(theme.border);
    for h in headers {
        header_row = header_row.child(
            div()
                .flex_1()
                .min_w(px(72.0))
                .px_1p5()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .truncate()
                .child(h.clone()),
        );
    }

    let mut body = div().v_flex().w_full().min_w(px(min_table_w));
    for (r_idx, row) in visible_rows.iter().enumerate() {
        let mut r = div()
            .id(SharedString::from(format!("tbl-row-{id_prefix}-{r_idx}")))
            .h_flex()
            .w_full()
            .px_2()
            .py_1p5()
            .border_b_1()
            .border_color(theme.border.opacity(0.6))
            .bg(if r_idx % 2 == 1 {
                theme.muted.opacity(0.25)
            } else {
                theme.background
            })
            .hover(|s| s.bg(theme.list_hover));
        for (c_idx, cell) in row.iter().enumerate() {
            let is_numeric = cell
                .trim()
                .trim_start_matches(['+', '-', '$', '¥', '€'])
                .trim_end_matches('%')
                .replace(',', "")
                .parse::<f64>()
                .is_ok();
            let full_cell = cell.clone();
            r = r.child(
                div()
                    .id(SharedString::from(format!(
                        "tbl-cell-{id_prefix}-{r_idx}-{c_idx}"
                    )))
                    .flex_1()
                    .min_w(px(72.0))
                    .px_1p5()
                    .flex()
                    .when(is_numeric, |d| d.justify_end())
                    .text_xs()
                    .text_color(theme.foreground)
                    .truncate()
                    .tooltip(move |window, cx| Tooltip::new(full_cell.clone()).build(window, cx))
                    .child(cell.clone()),
            );
        }
        body = body.child(r);
    }

    let mut wrapper = div()
        .v_flex()
        .w_full()
        .min_w_0()
        .rounded(px(8.0))
        .border_1()
        .border_color(theme.border)
        .overflow_hidden()
        .child(
            div()
                .id(SharedString::from(format!("tbl-scroll-{id_prefix}")))
                .w_full()
                .overflow_x_scroll()
                .child(div().v_flex().w_full().child(header_row).child(body)),
        );

    if truncated {
        wrapper = wrapper.child(
            div()
                .px_2p5()
                .py_1()
                .bg(theme.sidebar)
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(match lang {
                    Language::Ja => {
                        format!("先頭 {MAX_TABLE_ROWS} 行を表示中（全 {} 行）", rows.len())
                    }
                    Language::En => {
                        format!("Showing first {MAX_TABLE_ROWS} of {} rows", rows.len())
                    }
                }),
        );
    }

    wrapper.into_any_element()
}

/// Renders a vertical `Timeline` with status-colored markers and optional click actions.
pub fn render_timeline(
    id_prefix: &str,
    items: &[UiListItem],
    theme: &Theme,
    on_action: impl Fn(String, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let mut col = div().v_flex().w_full().min_w_0();
    let total = items.len();
    for (idx, item) in items.iter().enumerate() {
        let dot_color = tone_graphic_color(item.tone, theme);
        let badge_text_col = tone_color_aa(item.tone, theme);
        let is_last = idx + 1 == total;
        let action_id = item.action_id.clone();
        let cb = on_action.clone();

        let mut content = div()
            .id(SharedString::from(format!("tl-item-{id_prefix}-{idx}")))
            .v_flex()
            .flex_1()
            .min_w_0()
            .gap_0p5()
            .px_2p5()
            .py_1p5()
            .mb_2()
            .rounded(px(6.0))
            .border_1()
            .border_color(if item.selected {
                dot_color
            } else {
                theme.border
            })
            .bg(if item.selected {
                dot_color.opacity(0.10)
            } else {
                theme.sidebar
            })
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .truncate()
                            .child(item.title.clone()),
                    )
                    .when_some(item.badge.clone(), |d, b| {
                        d.child(
                            div()
                                .px_1p5()
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(dot_color.opacity(0.14))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(badge_text_col)
                                .flex_shrink_0()
                                .child(b),
                        )
                    }),
            )
            .when_some(item.subtitle.clone(), |d, sub| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(sub),
                )
            });

        if let Some(aid) = action_id {
            content = content
                .cursor_pointer()
                .hover(|s| s.bg(theme.list_hover))
                .on_click(move |_, window, cx| cb(aid.clone(), window, cx));
        }

        let rail = div()
            .v_flex()
            .items_center()
            .w(px(18.0))
            .flex_shrink_0()
            .child(
                div()
                    .mt(px(6.0))
                    .size(px(9.0))
                    .rounded_full()
                    .bg(dot_color)
                    .border_2()
                    .border_color(theme.background),
            )
            .when(!is_last, |d| {
                d.child(div().w(px(2.0)).flex_1().bg(theme.border))
            });

        col = col.child(
            div()
                .h_flex()
                .items_stretch()
                .gap_2()
                .child(rail)
                .child(content),
        );
    }
    col.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepares_all_chart_kinds_and_detects_mixed_sales_series() {
        let labels = ["Jan".into(), "Feb".into()];
        let series = [
            UiSeries {
                chart_type: Some(UiChartKind::Bar),
                label: "Revenue".into(),
                values: vec![12.0, 15.0],
            },
            UiSeries {
                chart_type: Some(UiChartKind::Line),
                label: "Forecast".into(),
                values: vec![13.0, 16.0],
            },
        ];
        let kinds = [
            UiChartKind::Bar,
            UiChartKind::Line,
            UiChartKind::Area,
            UiChartKind::Pie,
            UiChartKind::Donut,
            UiChartKind::Scatter,
        ];
        let theme = Theme::default();
        let hidden = HashSet::new();
        let render = |kind, overridden, series: &[UiSeries]| {
            render_chart(
                ChartView {
                    id_prefix: "sales",
                    kind,
                    overridden,
                    hidden_series: &hidden,
                    available_width: 640.0,
                    theme: &theme,
                    lang: Language::En,
                },
                &labels,
                series,
                |_, _, _| {},
                |_, _, _| {},
            )
        };
        for (declared, expected) in kinds.into_iter().zip(ChartKind::ALL) {
            let mut single = series[0].clone();
            single.chart_type = Some(declared);
            let prepared = prepare_chart_data(&labels, &[single]);
            assert_eq!(prepared.labels, labels);
            assert_eq!(prepared.series[0].values, [12.0, 15.0]);
            assert_eq!(
                ChartKind::from(prepared.series[0].chart_type.unwrap()),
                expected
            );
            assert!(!uses_combined_plot(&prepared.series, false));
            drop(render(expected, false, &prepared.series));
        }
        let prepared = prepare_chart_data(&labels, &series);
        assert!(uses_combined_plot(&prepared.series, false));
        assert!(!uses_combined_plot(&prepared.series, true));
        let palette = chart_series_palette(&theme);
        let visible = [
            (0, &prepared.series[0], palette[0]),
            (1, &prepared.series[1], palette[1]),
        ];
        let combo = uses_combined_plot(&prepared.series, false);
        let geometry = bar_plot_geometry(&labels, &visible, 640.0, 200.0, combo);
        assert_eq!(geometry.rects.len(), 2);
        assert_eq!(geometry.lines.len(), 1);
        assert_eq!(geometry.lines[0].0.len(), 2);
        assert_eq!(geometry.max_v, 16.0);
        for (bar, line) in geometry.rects.iter().zip(&geometry.lines[0].0) {
            assert!((bar.0 + (bar.2 + 1.5) / 2.0 - line.0).abs() < 0.01);
            assert!(line.1 < bar.1, "forecast is higher than revenue");
        }

        let line_only = bar_plot_geometry(&labels, &visible[1..], 640.0, 200.0, combo);
        assert!(line_only.rects.is_empty());
        assert_eq!(line_only.lines[0].0, geometry.lines[0].0);

        let overridden = bar_plot_geometry(&labels, &visible, 640.0, 200.0, false);
        assert_eq!(overridden.rects.len(), 4);
        assert!(overridden.lines.is_empty());
        drop(render(ChartKind::Bar, false, &prepared.series));
        drop(render(ChartKind::Line, true, &prepared.series));
    }

    #[test]
    fn prepare_chart_data_clamps_points_and_series() {
        let labels: Vec<String> = (0..600).map(|i| format!("P{i}")).collect();
        let series: Vec<UiSeries> = (0..15)
            .map(|s| UiSeries {
                chart_type: None,
                label: format!("S{s}"),
                values: (0..600).map(|i| (i + s) as f64).collect(),
            })
            .collect();
        let prep = prepare_chart_data(&labels, &series);
        assert!(prep.clamped);
        assert_eq!(prep.original_points, 600);
        assert_eq!(prep.labels.len(), MAX_CHART_POINTS_PER_SERIES);
        assert_eq!(prep.series.len(), MAX_CHART_SERIES);
        assert_eq!(prep.series[0].values.len(), MAX_CHART_POINTS_PER_SERIES);
    }

    #[test]
    fn compute_pie_slices_normalizes_to_full_circle() {
        let slices = compute_pie_slices(&[25.0, 25.0, 50.0]);
        assert_eq!(slices.len(), 3);
        let total_sweep: f32 = slices.iter().map(|(a, b, _, _)| b - a).sum();
        assert!((total_sweep - 2.0 * PI).abs() < 1e-4);
        assert!((slices[2].3 - 0.5).abs() < 1e-6);
    }

    #[test]
    fn gauge_ratio_clamps_out_of_range_and_invalid_bounds() {
        assert_eq!(gauge_ratio(50.0, 0.0, 100.0), 0.5);
        assert_eq!(gauge_ratio(150.0, 0.0, 100.0), 1.0);
        assert_eq!(gauge_ratio(-10.0, 0.0, 100.0), 0.0);
        assert_eq!(gauge_ratio(5.0, 10.0, 10.0), 0.0);
    }

    #[test]
    fn format_compact_number_handles_large_values() {
        assert_eq!(format_compact_number(42.0), "42");
        assert_eq!(format_compact_number(12_500.0), "12.5K");
        assert_eq!(format_compact_number(3_450_000.0), "3.45M");
        assert_eq!(format_compact_number(9_870_000_000.0), "9.87B");
        assert_eq!(format_compact_number(f64::NAN), "—");
    }
}
