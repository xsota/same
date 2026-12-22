//! WCAG AA contrast protection and theme-aware color utilities for inline UI.
//!
//! Ensures all text, status tones, chart palettes, and AI-specified colors
//! maintain WCAG AA (>= 4.5:1 for text, >= 3.0:1 for graphical elements) across
//! all 8 SAME themes (`Ocean`, `Classic`, `Twilight`, `Sakura` × `Dark`, `Light`).

use crate::theme::{accent_text, status_amber, status_green, status_red};
use gpui::{Hsla, Rgba};
use gpui_component::Theme;
use same_ext_api::UiTone;

/// Minimum WCAG AA contrast ratio for normal text.
pub const WCAG_AA_TEXT: f32 = 4.5;
/// Minimum WCAG AA contrast ratio for graphical objects / UI components.
pub const WCAG_AA_GRAPHIC: f32 = 3.0;

/// Converts an `Hsla` color to opaque 0xRRGGBB sRGB.
pub fn hsla_to_rgb_u32(color: Hsla) -> u32 {
    let rgba: Rgba = color.into();
    let r = (rgba.r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (rgba.g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (rgba.b.clamp(0.0, 1.0) * 255.0).round() as u32;
    (r << 16) | (g << 8) | b
}

/// Converts 0xRRGGBB sRGB to `Hsla` with full alpha.
pub fn rgb_u32_to_hsla(hex: u32) -> Hsla {
    gpui::rgb(hex & 0x00FF_FFFF).into()
}

/// WCAG 2.1 relative luminance for a 0xRRGGBB sRGB color.
pub fn relative_luminance_u32(hex: u32) -> f32 {
    let linear = |shift: u32| {
        let c = ((hex >> shift) & 0xFF) as f32 / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0)
}

/// WCAG 2.1 contrast ratio between two 0xRRGGBB sRGB colors.
pub fn contrast_ratio_u32(a: u32, b: u32) -> f32 {
    let la = relative_luminance_u32(a);
    let lb = relative_luminance_u32(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// WCAG 2.1 contrast ratio between two `Hsla` colors (evaluated as opaque sRGB).
#[allow(dead_code)]
pub fn contrast_ratio_hsla(a: Hsla, b: Hsla) -> f32 {
    contrast_ratio_u32(hsla_to_rgb_u32(a), hsla_to_rgb_u32(b))
}

/// Mixes `amount` (0..=1) of `to` into `from` (both 0xRRGGBB).
fn mix_u32(from: u32, to: u32, amount: f32) -> u32 {
    let t = amount.clamp(0.0, 1.0);
    let channel = |shift: u32| {
        let a = ((from >> shift) & 0xFF) as f32;
        let b = ((to >> shift) & 0xFF) as f32;
        ((a + (b - a) * t).round() as u32).min(0xFF) << shift
    };
    channel(16) | channel(8) | channel(0)
}

/// Adjusts `color` so it reaches at least `min_ratio` contrast against `bg`,
/// preserving hue as much as possible before blending toward white or black.
pub fn ensure_contrast_hsla(color: Hsla, bg: Hsla, min_ratio: f32) -> Hsla {
    let fg_hex = hsla_to_rgb_u32(color);
    let bg_hex = hsla_to_rgb_u32(bg);
    if contrast_ratio_u32(fg_hex, bg_hex) >= min_ratio {
        return color;
    }

    let bg_lum = relative_luminance_u32(bg_hex);
    let target_light = bg_lum < 0.18;
    let fallback_hex = if target_light { 0xFFFFFF } else { 0x000000 };

    // First try adjusting lightness in HSL space to preserve chromatic character.
    let mut best = None;
    for step in 1..=24 {
        let frac = step as f32 / 24.0;
        let candidate_l = if target_light {
            color.l + (0.97 - color.l) * frac
        } else {
            color.l * (1.0 - frac)
        };
        let candidate = Hsla {
            h: color.h,
            s: color.s,
            l: candidate_l.clamp(0.0, 1.0),
            a: color.a,
        };
        if contrast_ratio_u32(hsla_to_rgb_u32(candidate), bg_hex) >= min_ratio {
            best = Some(candidate);
            break;
        }
    }
    if let Some(c) = best {
        return c;
    }

    // Fallback: blend directly toward pure white/black.
    for step in 1..=24 {
        let mixed = mix_u32(fg_hex, fallback_hex, step as f32 / 24.0);
        if contrast_ratio_u32(mixed, bg_hex) >= min_ratio {
            let mut out = rgb_u32_to_hsla(mixed);
            out.a = color.a;
            return out;
        }
    }

    let mut out = rgb_u32_to_hsla(fallback_hex);
    out.a = color.a;
    out
}

/// Ensures WCAG AA (>= 4.5:1) contrast for text against `bg`.
pub fn ensure_wcag_aa(color: Hsla, bg: Hsla) -> Hsla {
    ensure_contrast_hsla(color, bg, WCAG_AA_TEXT)
}

/// Ensures WCAG AA (>= 3.0:1) contrast for non-text graphics against `bg`.
pub fn ensure_graphic_contrast(color: Hsla, bg: Hsla) -> Hsla {
    ensure_contrast_hsla(color, bg, WCAG_AA_GRAPHIC)
}

/// Parses a hex color string (`#RGB`, `#RRGGBB`, `#RRGGBBAA`) into `Hsla`.
pub fn parse_hex_color(raw: &str) -> Option<Hsla> {
    let hex = raw.trim().strip_prefix('#')?;
    match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            Some(rgb_u32_to_hsla(
                ((r as u32) << 16) | ((g as u32) << 8) | (b as u32),
            ))
        }
        6 => {
            let val = u32::from_str_radix(hex, 16).ok()?;
            Some(rgb_u32_to_hsla(val))
        }
        8 => {
            let val = u32::from_str_radix(&hex[0..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()? as f32 / 255.0;
            let mut c = rgb_u32_to_hsla(val);
            c.a = a;
            Some(c)
        }
        _ => None,
    }
}

/// Resolves an AI-specified color string (hex or semantic tone name) and
/// automatically corrects extreme contrast loss against `bg`.
#[allow(dead_code)]
pub fn resolve_ai_color(spec: &str, bg: Hsla, is_text: bool, theme: &Theme) -> Option<Hsla> {
    let trimmed = spec.trim();
    let base = match trimmed.to_ascii_lowercase().as_str() {
        "default" | "fg" | "foreground" => theme.foreground,
        "muted" => theme.muted_foreground,
        "accent" | "primary" => accent_text().into(),
        "success" | "green" => status_green().into(),
        "warning" | "amber" | "yellow" => status_amber().into(),
        "danger" | "error" | "red" => status_red().into(),
        _ => parse_hex_color(trimmed)?,
    };
    let min_ratio = if is_text {
        WCAG_AA_TEXT
    } else {
        WCAG_AA_GRAPHIC
    };
    Some(ensure_contrast_hsla(base, bg, min_ratio))
}

/// Returns a WCAG-AA-protected color for `UiTone` on the active theme surfaces.
pub fn tone_color_aa(tone: UiTone, theme: &Theme) -> Hsla {
    let raw: Hsla = match tone {
        UiTone::Default => theme.foreground,
        UiTone::Muted => theme.muted_foreground,
        UiTone::Accent => accent_text().into(),
        UiTone::Success => status_green().into(),
        UiTone::Warning => status_amber().into(),
        UiTone::Danger => status_red().into(),
    };
    let on_bg = ensure_wcag_aa(raw, theme.background);
    ensure_wcag_aa(on_bg, theme.sidebar)
}

/// Returns a WCAG-AA-protected color for `UiTone` used as a non-text graphic
/// (bars, strokes, dots) against the background and card surface.
pub fn tone_graphic_color(tone: UiTone, theme: &Theme) -> Hsla {
    let raw: Hsla = match tone {
        UiTone::Default => theme.foreground,
        UiTone::Muted => theme.muted_foreground,
        UiTone::Accent => accent_text().into(),
        UiTone::Success => status_green().into(),
        UiTone::Warning => status_amber().into(),
        UiTone::Danger => status_red().into(),
    };
    let on_bg = ensure_graphic_contrast(raw, theme.background);
    ensure_graphic_contrast(on_bg, theme.sidebar)
}

/// Formats an `Hsla` color as `#rrggbb` for SVG attribute substitution.
pub fn hsla_to_hex_string(color: Hsla) -> String {
    format!("#{:06x}", hsla_to_rgb_u32(color))
}

/// 8 distinct categorical series colors, each verified for >= 3.0:1 graphical
/// contrast against both `theme.background` and `theme.sidebar`.
pub fn chart_series_palette(theme: &Theme) -> Vec<Hsla> {
    let seeds: [u32; 8] = [
        0x3B82F6, // Blue
        0x10B981, // Emerald
        0xF59E0B, // Amber
        0xEF4444, // Red
        0x8B5CF6, // Violet
        0x06B6D4, // Cyan
        0xEC4899, // Pink
        0x84CC16, // Lime
    ];
    seeds
        .into_iter()
        .map(|hex| {
            let c = rgb_u32_to_hsla(hex);
            let c = ensure_graphic_contrast(c, theme.background);
            ensure_graphic_contrast(c, theme.sidebar)
        })
        .collect()
}

/// Returns a text-legible (>= 4.5:1) version of a chart series color for labels.
pub fn chart_label_color(series_color: Hsla, theme: &Theme) -> Hsla {
    let c = ensure_wcag_aa(series_color, theme.background);
    ensure_wcag_aa(c, theme.sidebar)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::palette;
    use same_core::{ColorTheme, ThemeMode};

    fn all_themes() -> Vec<(ColorTheme, ThemeMode, Hsla, Hsla, Hsla)> {
        ColorTheme::ALL
            .into_iter()
            .flat_map(|ct| {
                [ThemeMode::Dark, ThemeMode::Light]
                    .into_iter()
                    .map(move |m| {
                        let p = palette(ct, m);
                        (
                            ct,
                            m,
                            rgb_u32_to_hsla(p.background),
                            rgb_u32_to_hsla(p.surface),
                            rgb_u32_to_hsla(p.foreground),
                        )
                    })
            })
            .collect()
    }

    #[test]
    fn ai_extreme_colors_corrected_to_wcag_aa_across_all_8_themes() {
        let extreme_colors = [
            "#000000", "#111111", "#ffffff", "#eeeeee", "#ffff00", "#00ffff", "#808080", "#142d49",
            "#fffaec",
        ];
        for (ct, mode, bg, surface, _) in all_themes() {
            for hex in extreme_colors {
                let raw = parse_hex_color(hex).unwrap();
                let fixed_bg = ensure_wcag_aa(raw, bg);
                let ratio_bg = contrast_ratio_hsla(fixed_bg, bg);
                assert!(
                    ratio_bg >= WCAG_AA_TEXT - 0.01,
                    "{ct:?} {mode:?} {hex} on bg: ratio {ratio_bg:.2} < 4.5"
                );
                let fixed_surf = ensure_wcag_aa(raw, surface);
                let ratio_surf = contrast_ratio_hsla(fixed_surf, surface);
                assert!(
                    ratio_surf >= WCAG_AA_TEXT - 0.01,
                    "{ct:?} {mode:?} {hex} on surface: ratio {ratio_surf:.2} < 4.5"
                );
            }
        }
    }

    #[test]
    fn status_and_chart_palette_meet_contrast_across_all_8_themes() {
        for (ct, mode, bg, surface, fg) in all_themes() {
            let mut theme = Theme::default();
            theme.colors.background = bg;
            theme.colors.sidebar = surface;
            theme.colors.foreground = fg;
            for tone in [
                UiTone::Default,
                UiTone::Muted,
                UiTone::Accent,
                UiTone::Success,
                UiTone::Warning,
                UiTone::Danger,
            ] {
                let text = tone_color_aa(tone, &theme);
                for backdrop in [bg, surface] {
                    assert!(
                        contrast_ratio_hsla(text, backdrop) >= WCAG_AA_TEXT,
                        "{ct:?} {mode:?} {tone:?}"
                    );
                }
                let graphic = tone_graphic_color(tone, &theme);
                for backdrop in [bg, surface] {
                    assert!(
                        contrast_ratio_hsla(graphic, backdrop) >= WCAG_AA_GRAPHIC,
                        "{ct:?} {mode:?} {tone:?}"
                    );
                }
            }
            for series in chart_series_palette(&theme) {
                let label = chart_label_color(series, &theme);
                for backdrop in [bg, surface] {
                    assert!(
                        contrast_ratio_hsla(series, backdrop) >= WCAG_AA_GRAPHIC,
                        "{ct:?} {mode:?} series"
                    );
                    assert!(
                        contrast_ratio_hsla(label, backdrop) >= WCAG_AA_TEXT,
                        "{ct:?} {mode:?} label"
                    );
                }
            }
        }
    }

    #[test]
    fn parse_hex_supports_3_6_8_digit_forms() {
        assert!(parse_hex_color("#f0a").is_some());
        assert!(parse_hex_color("#69C8E8").is_some());
        let with_alpha = parse_hex_color("#69C8E880").unwrap();
        assert!((with_alpha.a - (128.0 / 255.0)).abs() < 0.01);
        assert!(parse_hex_color("not-a-color").is_none());
    }
}
