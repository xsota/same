//! Native GPUI interactive controls for Declarative UI trees:
//! Button, Slider, Checkbox, Radio, Toggle, Select, TextInput, NumberInput,
//! Checklist, and SegmentedControl.
//!
//! All interactive controls provide keyboard/focus support, tooltips, responsive
//! text wrapping/truncation, and stop key-event propagation so they never conflict
//! with existing chat shortcuts.

use super::charts::format_compact_number;
use super::theme_contrast::{tone_color_aa, tone_graphic_color};
use crate::i18n::t;
use gpui::{
    div, prelude::FluentBuilder as _, px, AnyElement, Entity, FontWeight, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::tooltip::Tooltip;
use gpui_component::{Sizable as _, StyledExt as _, Theme};
use same_core::Language;
use same_ext_api::ui::{UiButtonVariant, UiChoiceControl, UiNumberControl, UiSelectOption, UiTone};

/// Snaps `value` to `step` increments from `min` and clamps to `[min, max]`.
pub fn clamp_and_step(value: f64, min: f64, max: f64, step: f64) -> f64 {
    if !min.is_finite() || !max.is_finite() || min >= max {
        return value;
    }
    let clamped = if value.is_finite() {
        value.clamp(min, max)
    } else {
        min
    };
    if !step.is_finite() || step <= 0.0 {
        return clamped;
    }
    let steps = ((clamped - min) / step).round();
    (min + steps * step).clamp(min, max)
}

fn is_activate_key(ev: &KeyDownEvent) -> bool {
    matches!(ev.keystroke.key.as_str(), "enter" | "space" | " ")
}

/// Renders an interactive `Button` with tooltip and keyboard activation.
pub fn render_button(
    id_prefix: &str,
    id: &str,
    label: &str,
    variant: UiButtonVariant,
    disabled: bool,
    on_click: impl Fn(&mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let tip = label.to_string();
    let btn = Button::new(SharedString::from(format!("inline-btn-{id_prefix}-{id}")))
        .small()
        .label(label.to_string())
        .tooltip(tip);
    let btn = match variant {
        UiButtonVariant::Primary => btn.primary(),
        UiButtonVariant::Outline => btn.outline(),
        UiButtonVariant::Ghost => btn.ghost(),
        UiButtonVariant::Danger => btn.danger(),
    };
    if disabled {
        btn.into_any_element()
    } else {
        btn.on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_click(window, cx);
        })
        .into_any_element()
    }
}

/// Renders an interactive `Slider` with `-` / `+` steppers, clickable quantized
/// track segments, keyboard Left/Right/Home/End support, and tooltip.
pub fn render_slider(
    id_prefix: &str,
    control: &UiNumberControl,
    current_value: f64,
    theme: &Theme,
    lang: Language,
    on_change: impl Fn(f64, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let val = clamp_and_step(current_value, control.min, control.max, control.step);
    let range = (control.max - control.min).max(1e-9);
    let ratio = ((val - control.min) / range).clamp(0.0, 1.0) as f32;
    let accent = tone_graphic_color(UiTone::Accent, theme);
    let accent_txt = tone_color_aa(UiTone::Accent, theme);
    let min = control.min;
    let max = control.max;
    let step = control.step;

    let dec_val = clamp_and_step(val - step, min, max, step);
    let inc_val = clamp_and_step(val + step, min, max, step);
    let cb_dec = on_change.clone();
    let cb_inc = on_change.clone();
    let cb_key = on_change.clone();

    let tip = format!(
        "{}: {} ({} – {}, {})",
        control.label,
        format_compact_number(val),
        format_compact_number(min),
        format_compact_number(max),
        t(lang, "←/→キーで調整", "Use ←/→ keys to adjust")
    );

    // 10 clickable track segments for direct mouse seek without needing window drag state
    let mut track_segments = div().absolute().inset_0().h_flex().items_stretch();
    let seg_count = 10usize;
    for seg in 0..=seg_count {
        let frac = seg as f64 / seg_count as f64;
        let target = clamp_and_step(min + range * frac, min, max, step);
        let cb_seg = on_change.clone();
        track_segments = track_segments.child(
            div()
                .id(SharedString::from(format!(
                    "slider-seg-{id_prefix}-{}-{seg}",
                    control.id
                )))
                .flex_1()
                .h_full()
                .cursor_pointer()
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    cb_seg(target, window, cx);
                }),
        );
    }

    div()
        .id(SharedString::from(format!(
            "inline-slider-{id_prefix}-{}",
            control.id
        )))
        .v_flex()
        .gap_1()
        .w_full()
        .min_w_0()
        .p_2()
        .rounded(px(6.0))
        .border_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .on_key_down(move |ev, window, cx| {
            let next = match ev.keystroke.key.as_str() {
                "left" | "arrowleft" | "down" | "arrowdown" => {
                    Some(clamp_and_step(val - step, min, max, step))
                }
                "right" | "arrowright" | "up" | "arrowup" => {
                    Some(clamp_and_step(val + step, min, max, step))
                }
                "home" => Some(min),
                "end" => Some(max),
                _ => None,
            };
            if let Some(n) = next {
                window.prevent_default();
                cx.stop_propagation();
                cb_key(n, window, cx);
            }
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
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .truncate()
                        .child(control.label.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(accent_txt)
                        .flex_shrink_0()
                        .child(format_compact_number(val)),
                ),
        )
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .child(
                    Button::new(SharedString::from(format!(
                        "slider-dec-{id_prefix}-{}",
                        control.id
                    )))
                    .xsmall()
                    .outline()
                    .label("−")
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        cb_dec(dec_val, window, cx);
                    }),
                )
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .h(px(16.0))
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .w_full()
                                .h(px(6.0))
                                .rounded_full()
                                .bg(theme.border)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .rounded_full()
                                        .bg(accent)
                                        .w(gpui::relative(ratio)),
                                ),
                        )
                        .child(track_segments),
                )
                .child(
                    Button::new(SharedString::from(format!(
                        "slider-inc-{id_prefix}-{}",
                        control.id
                    )))
                    .xsmall()
                    .outline()
                    .label("+")
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        cb_inc(inc_val, window, cx);
                    }),
                ),
        )
        .child(
            div()
                .h_flex()
                .justify_between()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(format_compact_number(min))
                .child(format_compact_number(max)),
        )
        .into_any_element()
}

/// Renders an interactive `NumberInput` stepper respecting `min`, `max`, `step`,
/// keyboard Up/Down/Home/End, and tooltip.
pub fn render_number_input(
    id_prefix: &str,
    control: &UiNumberControl,
    current_value: f64,
    theme: &Theme,
    lang: Language,
    on_change: impl Fn(f64, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let val = clamp_and_step(current_value, control.min, control.max, control.step);
    let min = control.min;
    let max = control.max;
    let step = control.step;
    let dec_val = clamp_and_step(val - step, min, max, step);
    let inc_val = clamp_and_step(val + step, min, max, step);
    let cb_dec = on_change.clone();
    let cb_inc = on_change.clone();
    let cb_key = on_change;

    let tip = format!(
        "{}: {} ({}: {} – {}, {}: {})",
        control.label,
        format_compact_number(val),
        t(lang, "範囲", "Range"),
        format_compact_number(min),
        format_compact_number(max),
        t(lang, "刻み", "Step"),
        format_compact_number(step),
    );

    div()
        .id(SharedString::from(format!(
            "inline-num-{id_prefix}-{}",
            control.id
        )))
        .h_flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .w_full()
        .min_w_0()
        .px_2p5()
        .py_1p5()
        .rounded(px(6.0))
        .border_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .on_key_down(move |ev, window, cx| {
            let next = match ev.keystroke.key.as_str() {
                "up" | "arrowup" | "right" | "arrowright" => {
                    Some(clamp_and_step(val + step, min, max, step))
                }
                "down" | "arrowdown" | "left" | "arrowleft" => {
                    Some(clamp_and_step(val - step, min, max, step))
                }
                "home" => Some(min),
                "end" => Some(max),
                _ => None,
            };
            if let Some(n) = next {
                window.prevent_default();
                cx.stop_propagation();
                cb_key(n, window, cx);
            }
        })
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .truncate()
                .child(control.label.clone()),
        )
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_1()
                .flex_shrink_0()
                .child(
                    Button::new(SharedString::from(format!(
                        "num-dec-{id_prefix}-{}",
                        control.id
                    )))
                    .xsmall()
                    .outline()
                    .label("−")
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        cb_dec(dec_val, window, cx);
                    }),
                )
                .child(
                    div()
                        .min_w(px(56.0))
                        .px_2()
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.background)
                        .flex()
                        .justify_center()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(format_compact_number(val)),
                )
                .child(
                    Button::new(SharedString::from(format!(
                        "num-inc-{id_prefix}-{}",
                        control.id
                    )))
                    .xsmall()
                    .outline()
                    .label("+")
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        cb_inc(inc_val, window, cx);
                    }),
                ),
        )
        .into_any_element()
}

/// Renders an interactive `Checkbox` with keyboard Space/Enter toggle and tooltip.
pub fn render_checkbox(
    id_prefix: &str,
    id: &str,
    label: &str,
    checked: bool,
    theme: &Theme,
    lang: Language,
    on_toggle: impl Fn(bool, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let accent = tone_graphic_color(UiTone::Accent, theme);
    let cb_click = on_toggle.clone();
    let cb_key = on_toggle;
    let tip = format!(
        "{} ({})",
        label,
        if checked {
            t(lang, "オン", "Checked")
        } else {
            t(lang, "オフ", "Unchecked")
        }
    );

    div()
        .id(SharedString::from(format!("inline-chk-{id_prefix}-{id}")))
        .h_flex()
        .items_center()
        .gap_2()
        .px_2()
        .py_1()
        .rounded(px(6.0))
        .cursor_pointer()
        .hover(|s| s.bg(theme.list_hover))
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            cb_click(!checked, window, cx);
        })
        .on_key_down(move |ev, window, cx| {
            if is_activate_key(ev) {
                window.prevent_default();
                cx.stop_propagation();
                cb_key(!checked, window, cx);
            }
        })
        .child(
            div()
                .size(px(16.0))
                .flex_shrink_0()
                .rounded(px(4.0))
                .border_1()
                .border_color(if checked { accent } else { theme.border })
                .bg(if checked { accent } else { theme.background })
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .font_weight(FontWeight::BOLD)
                .text_color(theme.primary_foreground)
                .child(if checked { "✓" } else { "" }),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme.foreground)
                .truncate()
                .child(label.to_string()),
        )
        .into_any_element()
}

/// Renders a switch-style `Toggle` with sliding knob, keyboard support, and tooltip.
pub fn render_toggle(
    id_prefix: &str,
    id: &str,
    label: &str,
    checked: bool,
    theme: &Theme,
    lang: Language,
    on_toggle: impl Fn(bool, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let accent = tone_graphic_color(UiTone::Accent, theme);
    let cb_click = on_toggle.clone();
    let cb_key = on_toggle;
    let tip = format!(
        "{}: {}",
        label,
        if checked {
            t(lang, "有効", "On")
        } else {
            t(lang, "無効", "Off")
        }
    );

    div()
        .id(SharedString::from(format!("inline-tgl-{id_prefix}-{id}")))
        .h_flex()
        .items_center()
        .justify_between()
        .gap_2()
        .px_2()
        .py_1()
        .rounded(px(6.0))
        .cursor_pointer()
        .hover(|s| s.bg(theme.list_hover))
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            cb_click(!checked, window, cx);
        })
        .on_key_down(move |ev, window, cx| {
            if is_activate_key(ev) {
                window.prevent_default();
                cx.stop_propagation();
                cb_key(!checked, window, cx);
            }
        })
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
                .w(px(32.0))
                .h(px(18.0))
                .flex_shrink_0()
                .p(px(2.0))
                .rounded_full()
                .bg(if checked { accent } else { theme.border })
                .flex()
                .items_center()
                .when(checked, |d| d.justify_end())
                .when(!checked, |d| d.justify_start())
                .child(div().size(px(14.0)).rounded_full().bg(theme.background)),
        )
        .into_any_element()
}

/// Renders an exclusive `Radio` option group with keyboard & tooltip support.
pub fn render_radio(
    id_prefix: &str,
    control: &UiChoiceControl,
    selected: Option<&str>,
    theme: &Theme,
    on_select: impl Fn(String, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let accent = tone_graphic_color(UiTone::Accent, theme);
    let mut col = div().v_flex().gap_1().w_full().min_w_0().child(
        div()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.muted_foreground)
            .child(control.label.clone()),
    );

    for (idx, opt) in control.options.iter().enumerate() {
        let is_sel = selected == Some(opt.value.as_str());
        let val = opt.value.clone();
        let val_k = opt.value.clone();
        let cb_c = on_select.clone();
        let cb_k = on_select.clone();
        let tip = opt.label.clone();

        col = col.child(
            div()
                .id(SharedString::from(format!(
                    "inline-radio-{id_prefix}-{}-{idx}",
                    control.id
                )))
                .h_flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .rounded(px(6.0))
                .cursor_pointer()
                .hover(|s| s.bg(theme.list_hover))
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    cb_c(val.clone(), window, cx);
                })
                .on_key_down(move |ev, window, cx| {
                    if is_activate_key(ev) {
                        window.prevent_default();
                        cx.stop_propagation();
                        cb_k(val_k.clone(), window, cx);
                    }
                })
                .child(
                    div()
                        .size(px(15.0))
                        .flex_shrink_0()
                        .rounded_full()
                        .border_1()
                        .border_color(if is_sel { accent } else { theme.border })
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(is_sel, |d| {
                            d.child(div().size(px(7.0)).rounded_full().bg(accent))
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.foreground)
                        .truncate()
                        .child(opt.label.clone()),
                ),
        );
    }

    col.into_any_element()
}

/// Renders a responsive `Select` pill bar with active state and tooltips.
pub fn render_select(
    id_prefix: &str,
    id: &str,
    options: &[UiSelectOption],
    selected: Option<&str>,
    on_select: impl Fn(String, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let mut row = div().h_flex().flex_wrap().gap_1().w_full().min_w_0();
    for (idx, opt) in options.iter().enumerate() {
        let is_sel = selected == Some(opt.value.as_str());
        let val = opt.value.clone();
        let cb = on_select.clone();
        let tip = opt.label.clone();
        row = row.child(
            Button::new(SharedString::from(format!(
                "inline-sel-{id_prefix}-{id}-{idx}"
            )))
            .xsmall()
            .toggled(is_sel)
            .when(is_sel, |b| b.primary())
            .when(!is_sel, |b| b.outline())
            .label(opt.label.clone())
            .tooltip(tip)
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                cb(val.clone(), window, cx);
            }),
        );
    }
    row.into_any_element()
}

/// Renders a compact `SegmentedControl` with active highlight and tooltips.
pub fn render_segmented_control(
    id_prefix: &str,
    control: &UiChoiceControl,
    selected: Option<&str>,
    theme: &Theme,
    on_select: impl Fn(String, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let mut bar = div()
        .h_flex()
        .flex_wrap()
        .items_center()
        .gap_0p5()
        .p(px(2.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(theme.border)
        .bg(theme.sidebar);

    for (idx, opt) in control.options.iter().enumerate() {
        let is_sel = selected == Some(opt.value.as_str());
        let val = opt.value.clone();
        let cb = on_select.clone();
        let tip = opt.label.clone();
        bar = bar.child(
            Button::new(SharedString::from(format!(
                "inline-seg-{id_prefix}-{}-{idx}",
                control.id
            )))
            .xsmall()
            .toggled(is_sel)
            .when(is_sel, |b| b.primary())
            .when(!is_sel, |b| b.ghost())
            .label(opt.label.clone())
            .tooltip(tip)
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                cb(val.clone(), window, cx);
            }),
        );
    }

    div()
        .v_flex()
        .gap_1()
        .w_full()
        .min_w_0()
        .when(!control.label.trim().is_empty(), |d| {
            d.child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted_foreground)
                    .child(control.label.clone()),
            )
        })
        .child(bar)
        .into_any_element()
}

/// Renders a multi-select `Checklist` with progress count badge and keyboard toggle.
pub fn render_checklist(
    id_prefix: &str,
    control: &UiChoiceControl,
    selected: &[String],
    theme: &Theme,
    lang: Language,
    on_toggle_item: impl Fn(String, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let accent = tone_graphic_color(UiTone::Accent, theme);
    let accent_txt = tone_color_aa(UiTone::Accent, theme);
    let total = control.options.len();
    let done = control
        .options
        .iter()
        .filter(|o| selected.iter().any(|s| s == &o.value))
        .count();

    let mut col = div()
        .v_flex()
        .gap_1()
        .w_full()
        .min_w_0()
        .p_2p5()
        .rounded(px(8.0))
        .border_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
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
                        .child(control.label.clone()),
                )
                .child(
                    div()
                        .px_1p5()
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .bg(accent.opacity(0.14))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(accent_txt)
                        .flex_shrink_0()
                        .child(format!("{done}/{total}")),
                ),
        );

    for (idx, opt) in control.options.iter().enumerate() {
        let checked = selected.iter().any(|s| s == &opt.value);
        let val_c = opt.value.clone();
        let val_k = opt.value.clone();
        let cb_c = on_toggle_item.clone();
        let cb_k = on_toggle_item.clone();
        let tip = format!(
            "{} ({})",
            opt.label,
            if checked {
                t(lang, "完了", "Done")
            } else {
                t(lang, "未完了", "Pending")
            }
        );

        col = col.child(
            div()
                .id(SharedString::from(format!(
                    "inline-cl-{id_prefix}-{}-{idx}",
                    control.id
                )))
                .h_flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .rounded(px(5.0))
                .cursor_pointer()
                .hover(|s| s.bg(theme.list_hover))
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    cb_c(val_c.clone(), window, cx);
                })
                .on_key_down(move |ev, window, cx| {
                    if is_activate_key(ev) {
                        window.prevent_default();
                        cx.stop_propagation();
                        cb_k(val_k.clone(), window, cx);
                    }
                })
                .child(
                    div()
                        .size(px(15.0))
                        .flex_shrink_0()
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(if checked { accent } else { theme.border })
                        .bg(if checked { accent } else { theme.background })
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.primary_foreground)
                        .child(if checked { "✓" } else { "" }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(if checked {
                            theme.muted_foreground
                        } else {
                            theme.foreground
                        })
                        .truncate()
                        .child(opt.label.clone()),
                ),
        );
    }

    col.into_any_element()
}

pub struct TextInputView<'a> {
    pub id_prefix: &'a str,
    pub state_key: &'a str,
    pub value: &'a str,
    pub placeholder: Option<&'a str>,
    pub entity: Option<&'a Entity<InputState>>,
    pub submit_action_id: Option<&'a str>,
}

/// Renders a `TextInput` backed by `gpui_component::input::InputState` (with
/// fallback read-only box when input state is not yet initialized).
pub fn render_text_input(
    view: TextInputView<'_>,
    theme: &Theme,
    lang: Language,
    on_submit: impl Fn(String, &mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let TextInputView {
        id_prefix,
        state_key,
        value,
        placeholder,
        entity,
        submit_action_id,
    } = view;
    if let Some(entity) = entity {
        let mut row = div()
            .h_flex()
            .items_center()
            .gap_1()
            .w_full()
            .min_w_0()
            .child(div().flex_1().min_w_0().child(Input::new(entity).small()));
        if let Some(aid) = submit_action_id {
            let aid_owned = aid.to_string();
            let tip = t(lang, "送信", "Submit").to_string();
            row = row.child(
                Button::new(SharedString::from(format!(
                    "inline-input-sub-{id_prefix}-{state_key}"
                )))
                .small()
                .outline()
                .label("↵")
                .tooltip(tip)
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_submit(aid_owned.clone(), window, cx);
                }),
            );
        }
        row.into_any_element()
    } else {
        div()
            .w_full()
            .px_2()
            .py_1()
            .rounded(px(6.0))
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .text_xs()
            .text_color(theme.muted_foreground)
            .truncate()
            .child(
                placeholder
                    .filter(|s| !s.is_empty())
                    .unwrap_or(value)
                    .to_string(),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_and_step_snaps_and_clamps_values() {
        assert_eq!(clamp_and_step(2.4, 0.0, 10.0, 0.5), 2.5);
        assert_eq!(clamp_and_step(-5.0, 0.0, 10.0, 1.0), 0.0);
        assert_eq!(clamp_and_step(15.0, 0.0, 10.0, 1.0), 10.0);
        assert_eq!(clamp_and_step(f64::NAN, 2.0, 8.0, 1.0), 2.0);
    }
}
