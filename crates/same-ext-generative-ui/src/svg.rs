//! Allowlist SVG sanitizer. The output is re-serialised from the parsed model,
//! so anything not explicitly copied (processing instructions, comments,
//! foreign namespaces, scripts, links, images) cannot survive.

use anyhow::{bail, Result};
use same_ext_api::ChatInlineTheme;
use std::collections::HashSet;
use std::fmt::Write;

pub const MAX_SVG_BYTES: usize = 32 * 1024;
pub const MAX_SVG_ELEMENTS: usize = 256;
pub const MAX_SVG_DEPTH: usize = 16;
pub const MAX_SVG_PATH_SEGMENTS: usize = 2000;
pub const MAX_SVG_DIMENSION: f64 = 2048.0;
const MAX_COORDINATE: f64 = 10_000.0;
const MAX_MARKER_ELEMENTS: usize = 8;
/// Upper bound on the dashes a rasteriser may be asked to generate.
const MAX_DASHES: f64 = 100_000.0;
const SVG_NS: &str = "http://www.w3.org/2000/svg";

/// Colours substituted for theme tokens, as 0xRRGGBB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SvgPalette {
    pub fg: u32,
    pub bg: u32,
    pub surface: u32,
    pub muted: u32,
    pub border: u32,
    /// Accent used for shapes.
    pub accent: u32,
    /// Accent adjusted to stay legible as text.
    pub accent_text: u32,
    /// Text placed on an accent fill.
    pub on_accent: u32,
    pub success: u32,
    pub warning: u32,
    pub danger: u32,
}

impl SvgPalette {
    /// Defaults mirroring the app's themes; hosts may pass their own instead.
    pub fn for_theme(theme: ChatInlineTheme) -> Self {
        use ChatInlineTheme::*;
        let (bg, surface, fg, accent, on_accent, accent_text, muted, border) = match theme {
            OceanDark => (
                0x142D49, 0x10253D, 0xE8FAFF, 0x69C8E8, 0x142D49, 0x69C8E8, 0xA9BFCC, 0x32506A,
            ),
            OceanLight => (
                0xF7FDFF, 0xE8FAFF, 0x142D49, 0x69C8E8, 0x142D49, 0x0B617D, 0x4A6076, 0xC9DCE6,
            ),
            ClassicDark => (
                0x0A0A0A, 0x171717, 0xFAFAFA, 0x2BA6CB, 0x0B0F14, 0x2BA6CB, 0xA3A3A3, 0x2E2E2E,
            ),
            ClassicLight => (
                0xFFFFFF, 0xFAFAFA, 0x0A0A0A, 0x2BA6CB, 0x0B0F14, 0x15697F, 0x525252, 0xDCDCDC,
            ),
            TwilightDark => (
                0x17142B, 0x1E1A37, 0xECEBFF, 0x9B8CFA, 0x17142B, 0x9B8CFA, 0xAFAACB, 0x35314D,
            ),
            TwilightLight => (
                0xFBFAFF, 0xF1EFFF, 0x1E1A3D, 0x5B4FD6, 0xFFFFFF, 0x4C40C4, 0x55516F, 0xDAD8E8,
            ),
            SakuraDark => (
                0x251820, 0x2E1E29, 0xFFEEF5, 0xF28AB8, 0x251820, 0xF28AB8, 0xC4A9B7, 0x44333D,
            ),
            SakuraLight => (
                0xFFFAFC, 0xFFEEF5, 0x3A1D2C, 0xC2367A, 0xFFFFFF, 0xA92866, 0x6E5260, 0xE8D8E0,
            ),
        };
        let light = matches!(
            theme,
            OceanLight | ClassicLight | TwilightLight | SakuraLight
        );
        let (success, warning, danger) = if light {
            (0x116329, 0x7D4E00, 0xB42318)
        } else {
            (0x56D364, 0xE3B341, 0xFF938A)
        };
        Self {
            fg,
            bg,
            surface,
            muted,
            border,
            accent,
            accent_text,
            on_accent,
            success,
            warning,
            danger,
        }
    }

    fn token(&self, value: &str, text: bool) -> Option<u32> {
        let name = value
            .strip_prefix('$')
            .or_else(|| value.strip_prefix("var(--")?.strip_suffix(')'))
            .unwrap_or(value);
        let prefixed = name.len() != value.len();
        Some(match name {
            "currentColor" => self.fg,
            _ if !prefixed => return None,
            "fg" => self.fg,
            "bg" => self.bg,
            "surface" => self.surface,
            "muted" => self.muted,
            "border" => self.border,
            "accent" if text => self.accent_text,
            "accent" => self.accent,
            "on-accent" => self.on_accent,
            "success" => self.success,
            "warning" => self.warning,
            "danger" => self.danger,
            _ => return None,
        })
    }

    /// Resolves a paint value. Text is limited to tokens so it stays legible
    /// in every theme.
    fn paint(&self, value: &str, text: bool, protect: bool) -> Option<String> {
        let value = value.trim();
        if let Some(color) = self.token(value, text) {
            // Surface-like tokens would vanish as text on the chat background.
            let color = if text
                && matches!(
                    value,
                    "$bg"
                        | "$surface"
                        | "$border"
                        | "var(--bg)"
                        | "var(--surface)"
                        | "var(--border)"
                ) {
                self.fg
            } else {
                color
            };
            let color = if protect && !text {
                self.correct_graphic(color, 255).unwrap_or(color)
            } else {
                color
            };
            return Some(format!("#{color:06X}"));
        }
        if value == "none" || value == "transparent" {
            return (!text).then(|| value.to_owned());
        }
        if text {
            return None;
        }
        let color: svgtypes::Color = value.parse().ok()?;
        if color.alpha == 0 {
            return Some("transparent".into());
        }
        let rgb = u32::from_be_bytes([0, color.red, color.green, color.blue]);
        if let Some(adjusted) = protect
            .then(|| self.correct_graphic(rgb, color.alpha))
            .flatten()
        {
            return Some(format!("#{adjusted:06X}"));
        }
        Some(if color.alpha == 255 {
            format!("#{rgb:06X}")
        } else {
            format!("#{rgb:06X}{:02X}", color.alpha)
        })
    }

    fn correct_graphic(&self, rgb: u32, alpha: u8) -> Option<u32> {
        let composite = mix_rgb(self.bg, rgb, f64::from(alpha) / 255.0);
        if contrast(composite, self.bg) >= 3.0 {
            return None;
        }
        let target = if contrast(0, self.bg) > contrast(0xFFFFFF, self.bg) {
            0
        } else {
            0xFFFFFF
        };
        let (mut low, mut high) = (0.0, 1.0);
        for _ in 0..12 {
            let weight = (low + high) * 0.5;
            if contrast(mix_rgb(rgb, target, weight), self.bg) >= 3.0 {
                high = weight;
            } else {
                low = weight;
            }
        }
        Some(mix_rgb(rgb, target, high))
    }
}

fn luminance(hex: u32) -> f64 {
    let channel = |shift: u32| {
        let c = f64::from((hex >> shift) & 0xFF) / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

fn contrast(fg: u32, bg: u32) -> f64 {
    let (a, b) = (luminance(fg), luminance(bg));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn mix_rgb(from: u32, to: u32, weight: f64) -> u32 {
    [16, 8, 0].into_iter().fold(0, |rgb, shift| {
        let a = f64::from((from >> shift) & 255);
        let b = f64::from((to >> shift) & 255);
        rgb | (((a + (b - a) * weight).round() as u32) << shift)
    })
}

const ELEMENTS: [&str; 17] = [
    "svg",
    "g",
    "path",
    "rect",
    "circle",
    "ellipse",
    "line",
    "polyline",
    "polygon",
    "text",
    "tspan",
    "defs",
    "linearGradient",
    "radialGradient",
    "stop",
    "marker",
    "clipPath",
];

const NUMERIC: [&str; 24] = [
    "x",
    "y",
    "x1",
    "y1",
    "x2",
    "y2",
    "cx",
    "cy",
    "r",
    "rx",
    "ry",
    "dx",
    "dy",
    "fx",
    "fy",
    "offset",
    "refX",
    "refY",
    "markerWidth",
    "markerHeight",
    "stroke-width",
    "font-size",
    "stroke-miterlimit",
    "stroke-dashoffset",
];

const OPACITY: [&str; 4] = ["opacity", "fill-opacity", "stroke-opacity", "stop-opacity"];

const KEYWORDS: [&str; 13] = [
    "stroke-linecap",
    "stroke-linejoin",
    "fill-rule",
    "clip-rule",
    "text-anchor",
    "dominant-baseline",
    "font-weight",
    "font-style",
    "font-family",
    "orient",
    "markerUnits",
    "gradientUnits",
    "preserveAspectRatio",
];

/// Parses every number in a geometry list, rejecting huge or non-finite values.
fn numbers(value: &str) -> Option<Vec<f64>> {
    let mut out = Vec::new();
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        if matches!(bytes[i], b'+' | b'-') {
            i += 1;
        }
        let mut dot = false;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || (bytes[i] == b'.' && !dot)) {
            dot |= bytes[i] == b'.';
            i += 1;
        }
        if i < bytes.len() && matches!(bytes[i], b'e' | b'E') && i > start {
            let mut j = i + 1;
            if j < bytes.len() && matches!(bytes[j], b'+' | b'-') {
                j += 1;
            }
            if j < bytes.len() && bytes[j].is_ascii_digit() {
                i = j;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
        }
        if i == start {
            i += 1;
            continue;
        }
        let n: f64 = value[start..i].parse().ok()?;
        if !n.is_finite() || n.abs() > MAX_COORDINATE {
            return None;
        }
        out.push(n);
    }
    Some(out)
}

fn within(value: &str, alphabet: &str) -> bool {
    value
        .chars()
        .all(|c| c.is_ascii_digit() || " \t\r\n,.+-".contains(c) || alphabet.contains(c))
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

struct Sanitizer<'a> {
    palette: &'a SvgPalette,
    /// IDs of gradients, markers and clip paths that local references may name.
    targets: HashSet<String>,
    elements: usize,
    segments: usize,
    /// Sum of geometry magnitudes, bounding the total stroked length.
    extent: f64,
    min_dash: Option<f64>,
    allow_dashes: bool,
    out: String,
}

impl Sanitizer<'_> {
    fn local_ref(&self, value: &str) -> Option<String> {
        let id = value.trim().strip_prefix("url(#")?.strip_suffix(')')?;
        self.targets.contains(id).then(|| format!("url(#{id})"))
    }

    fn attribute(
        &mut self,
        element: &str,
        name: &str,
        value: &str,
        inside_resource: bool,
        protect_fill: bool,
    ) -> Result<Option<String>> {
        let text = matches!(element, "text" | "tspan");
        if value.len() > 8 * 1024 {
            bail!("SVG attribute is too long");
        }
        Ok(match name {
            "fill" | "stroke" | "stop-color" => {
                if value.trim().starts_with("url(") {
                    if text {
                        None
                    } else {
                        self.local_ref(value)
                    }
                } else {
                    let value = value.trim();
                    let on_accent = matches!(value, "$on-accent" | "var(--on-accent)");
                    let protect = match name {
                        "fill" => {
                            protect_fill
                                && !on_accent
                                && !matches!(
                                    value,
                                    "$bg"
                                        | "$surface"
                                        | "$border"
                                        | "var(--bg)"
                                        | "var(--surface)"
                                        | "var(--border)"
                                )
                        }
                        "stroke" => !on_accent,
                        _ => true,
                    };
                    self.palette.paint(value, text && name == "fill", protect)
                }
            }
            "marker-start" | "marker-mid" | "marker-end" | "clip-path" => {
                // References from inside a marker or clip path could recurse.
                (!inside_resource).then(|| self.local_ref(value)).flatten()
            }
            "d" => {
                if !within(value, "MmZzLlHhVvCcSsQqTtAaEe") {
                    return Ok(None);
                }
                let Some(values) = numbers(value) else {
                    return Ok(None);
                };
                let commands = value
                    .bytes()
                    .filter(|b| b.is_ascii_alphabetic() && !matches!(b, b'e' | b'E'))
                    .count();
                self.segments += commands.max(values.len() / 2);
                if self.segments > MAX_SVG_PATH_SEGMENTS {
                    bail!("SVG paths are too complex");
                }
                Some(value.to_owned())
            }
            "points" => {
                let Some(values) = numbers(value).filter(|_| within(value, "eE")) else {
                    return Ok(None);
                };
                self.segments += values.len() / 2;
                if self.segments > MAX_SVG_PATH_SEGMENTS {
                    bail!("SVG paths are too complex");
                }
                Some(value.to_owned())
            }
            "transform" | "gradientTransform" => (within(value, "abcdefghijklmnopqrstuvwxyzXY()")
                && numbers(value).is_some())
            .then(|| value.to_owned()),
            "stroke-dasharray" => numbers(value)
                .filter(|v| {
                    self.allow_dashes
                        && within(value, "")
                        && v.iter().all(|n| *n == 0.0 || *n >= 1.0)
                })
                .map(|v| {
                    for n in v.into_iter().filter(|n| *n >= 1.0) {
                        self.min_dash = Some(self.min_dash.map_or(n, |m| m.min(n)));
                    }
                    value.to_owned()
                }),
            "width" | "height" if element != "svg" => numbers(value)
                .filter(|_| within(value, "%px"))
                .map(|_| value.to_owned()),
            "id" => self.targets.contains(value).then(|| value.to_owned()),
            _ if NUMERIC.contains(&name) => numbers(value)
                .filter(|_| within(value, "%pxemEM"))
                .map(|_| value.to_owned()),
            // Faded text could fall below the contrast floor.
            _ if OPACITY.contains(&name) => {
                (!text && within(value, "%") && numbers(value).is_some()).then(|| value.to_owned())
            }
            _ if KEYWORDS.contains(&name) => (value.len() <= 64
                && value
                    .chars()
                    .all(|c| c.is_alphanumeric() || " -,".contains(c)))
            .then(|| value.to_owned()),
            _ => None,
        })
    }

    fn element(
        &mut self,
        node: roxmltree::Node<'_, '_>,
        depth: usize,
        inside_resource: bool,
    ) -> Result<()> {
        let tag = node.tag_name();
        let name = tag.name();
        if tag.namespace().is_some_and(|ns| ns != SVG_NS) || !ELEMENTS.contains(&name) {
            return Ok(());
        }
        if depth > MAX_SVG_DEPTH {
            bail!("SVG is nested too deeply");
        }
        if name == "svg" && depth > 0 {
            return Ok(());
        }
        self.elements += 1;
        if self.elements > MAX_SVG_ELEMENTS {
            bail!("SVG has too many elements");
        }
        let resource = matches!(name, "marker" | "clipPath");
        if resource
            && node.descendants().filter(|n| n.is_element()).count() > MAX_MARKER_ELEMENTS + 1
        {
            bail!("SVG marker or clip path is too complex");
        }

        let mut attributes = std::collections::BTreeMap::new();
        // Inline `style` declarations are folded into presentation attributes.
        let styles = node.attribute("style").unwrap_or_default();
        let plain = node
            .attributes()
            .filter(|a| a.namespace().is_none() && a.name() != "style")
            .map(|a| (a.name(), a.value()));
        let styled = styles.split(';').filter_map(|declaration| {
            let (key, value) = declaration.split_once(':')?;
            let key = key.trim();
            (!matches!(
                key,
                "id" | "d" | "points" | "transform" | "width" | "height"
            ))
            .then_some((key, value.trim()))
        });
        for (key, value) in node.attributes().map(|a| (a.name(), a.value())) {
            if matches!(
                key,
                "d" | "points" | "x1" | "y1" | "x2" | "y2" | "r" | "rx" | "ry" | "width" | "height"
            ) && name != "svg"
            {
                self.extent += if value.contains('%') {
                    MAX_COORDINATE
                } else {
                    numbers(value)
                        .unwrap_or_default()
                        .iter()
                        .map(|n| n.abs())
                        .sum()
                };
            }
        }
        let mut fills = Vec::new();
        for (key, value) in plain.chain(styled) {
            if key == "fill" {
                fills.push(value);
                continue;
            }
            if let Some(clean) =
                self.attribute(name, key, value, inside_resource || resource, false)?
            {
                attributes.insert(key.to_owned(), clean);
            }
        }
        let visible_stroke = attributes
            .get("stroke")
            .is_some_and(|value| !matches!(value.as_str(), "none" | "transparent"))
            && ["stroke-opacity", "stroke-width"].iter().all(|key| {
                attributes
                    .get(*key)
                    .and_then(|value| value.parse::<f64>().ok())
                    != Some(0.0)
            });
        for value in fills {
            if let Some(clean) = self.attribute(
                name,
                "fill",
                value,
                inside_resource || resource,
                !visible_stroke,
            )? {
                attributes.insert("fill".into(), clean);
            }
        }
        match name {
            "text" | "tspan" => {
                // A `tspan` without its own fill inherits from its `text`.
                if name == "text" {
                    attributes
                        .entry("fill".into())
                        .or_insert_with(|| format!("#{:06X}", self.palette.fg));
                }
                // A stroke in an arbitrary colour would obscure the glyphs.
                attributes.remove("stroke");
            }
            "svg" => {
                let view_box = node
                    .attribute("viewBox")
                    .and_then(numbers)
                    .filter(|v| v.len() == 4 && v[2] > 0.0 && v[3] > 0.0);
                let size = |key: &str| {
                    let raw = node.attribute(key)?.trim().trim_end_matches("px");
                    raw.parse::<f64>()
                        .ok()
                        .filter(|n| n.is_finite() && *n >= 1.0)
                };
                let width = size("width")
                    .or(view_box.as_ref().map(|v| v[2]))
                    .unwrap_or(320.0);
                let height = size("height")
                    .or(view_box.as_ref().map(|v| v[3]))
                    .unwrap_or(180.0);
                let scale = (MAX_SVG_DIMENSION / width.max(height)).min(1.0);
                let view_box =
                    view_box.map_or_else(|| vec![0.0, 0.0, width, height], |v| v.to_vec());
                attributes.insert(
                    "viewBox".into(),
                    view_box
                        .iter()
                        .map(f64::to_string)
                        .collect::<Vec<_>>()
                        .join(" "),
                );
                attributes.insert("width".into(), (width * scale).max(1.0).to_string());
                attributes.insert("height".into(), (height * scale).max(1.0).to_string());
                attributes
                    .entry("fill".into())
                    .or_insert_with(|| format!("#{:06X}", self.palette.fg));
            }
            _ => {}
        }

        write!(self.out, "<{name}")?;
        if depth == 0 {
            write!(self.out, " xmlns=\"{SVG_NS}\"")?;
        }
        for (key, value) in &attributes {
            write!(self.out, " {key}=\"{}\"", escape(value))?;
        }
        self.out.push('>');
        for child in node.children() {
            if child.is_element() {
                self.element(child, depth + 1, inside_resource || resource)?;
            } else if child.is_text() && matches!(name, "text" | "tspan") {
                self.out.push_str(&escape(child.text().unwrap_or_default()));
            }
        }
        write!(self.out, "</{name}>")?;
        Ok(())
    }
}

/// Returns a self-contained SVG safe to hand to the rasteriser, or an error if
/// the source declares a DTD, is malformed or exceeds a complexity limit.
pub fn sanitize_svg(source: &str, palette: &SvgPalette) -> Result<String> {
    if source.len() > MAX_SVG_BYTES {
        bail!("SVG exceeds byte limit");
    }
    let upper = source.to_ascii_uppercase();
    if upper.contains("<!DOCTYPE") || upper.contains("<!ENTITY") {
        bail!("SVG must not declare a DTD or entities");
    }
    // Bounds parser recursion before any tree is built.
    if source.bytes().filter(|b| *b == b'<').count() > MAX_SVG_ELEMENTS * 2 + 16 {
        bail!("SVG has too many elements");
    }
    let document = roxmltree::Document::parse(source)?;
    let root = document.root_element();
    if root.tag_name().name() != "svg" {
        bail!("root element must be <svg>");
    }
    let targets = document
        .descendants()
        .filter(|n| {
            matches!(
                n.tag_name().name(),
                "linearGradient" | "radialGradient" | "marker" | "clipPath"
            )
        })
        .filter_map(|n| n.attribute("id"))
        .filter(|id| {
            id.len() <= 64
                && !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
        .map(str::to_owned)
        .collect();
    let run = |targets: HashSet<String>, allow_dashes: bool| -> Result<Sanitizer<'_>> {
        let mut sanitizer = Sanitizer {
            palette,
            targets,
            elements: 0,
            segments: 0,
            extent: 0.0,
            min_dash: None,
            allow_dashes,
            out: String::new(),
        };
        sanitizer.element(root, 0, false)?;
        Ok(sanitizer)
    };
    let mut sanitizer = run(targets, true)?;
    // Dashes may be inherited, so the bound applies to the document as a whole.
    if sanitizer
        .min_dash
        .is_some_and(|dash| sanitizer.extent * 4.0 / dash > MAX_DASHES)
    {
        sanitizer = run(sanitizer.targets, false)?;
    }
    if sanitizer.out.len() > MAX_SVG_BYTES {
        bail!("sanitized SVG exceeds byte limit");
    }
    Ok(sanitizer.out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(source: &str) -> Result<String> {
        sanitize_svg(source, &SvgPalette::for_theme(ChatInlineTheme::OceanDark))
    }

    #[test]
    fn strips_active_and_external_content() -> Result<()> {
        let out = clean(
            r##"<?xml-stylesheet href="https://evil/x.css"?>
<svg xmlns="http://www.w3.org/2000/svg" xmlns:l="http://www.w3.org/1999/xlink" viewBox="0 0 100 50" onload="x()">
<script>alert(1)</script><style>*{fill:url(https://evil)}</style>
<foreignObject><div/></foreignObject><image href="https://evil/a.png"/>
<a href="javascript:alert(1)"><rect width="1" height="1"/></a>
<use l:href="#a"/><animate attributeName="x"/><set attributeName="x"/>
<defs><linearGradient id="g" l:href="https://evil#g"><stop offset="0" stop-color="$accent"/></linearGradient></defs>
<rect x="1" y="1" width="9" height="9" fill="url(#g)" stroke="url(https://evil#p)" onclick="x()" filter="url(#f)"/>
<circle r="3" style="fill:url('data:x'); stroke: var(--danger)"/>
<text x="1" y="9" fill="#123456" opacity="0.1">a &lt; b</text></svg>"##,
        )?;
        for bad in [
            "script",
            "style",
            "foreign",
            "image",
            "href",
            "evil",
            "data:",
            "javascript",
            "onload",
            "onclick",
            "filter",
            "animate",
            "<use",
            "<a",
            "<set",
            "#123456",
            "opacity",
        ] {
            assert!(!out.contains(bad), "{bad} survived: {out}");
        }
        assert!(out.contains(r#"fill="url(#g)""#));
        assert!(out.contains("a &lt; b"));
        assert!(out.contains("#69C8E8") && out.contains("#FF938A"));
        Ok(())
    }

    #[test]
    fn rejects_dtd_and_resource_bombs() {
        let bombs = [
            r#"<!DOCTYPE svg [<!ENTITY a "aaaa">]><svg>&a;</svg>"#.to_owned(),
            format!("<svg>{}</svg>", "<g/>".repeat(MAX_SVG_ELEMENTS + 1)),
            format!("<svg>{}{}</svg>", "<g>".repeat(40), "</g>".repeat(40)),
            format!("<svg>{}", "<g>".repeat(5000)),
            format!(
                r#"<svg><path d="M0 0 {}"/></svg>"#,
                "L1 1 ".repeat(MAX_SVG_PATH_SEGMENTS)
            ),
            format!(
                "<svg><marker id=\"m\">{}</marker></svg>",
                "<rect/>".repeat(MAX_MARKER_ELEMENTS + 1)
            ),
            "<html/>".to_owned(),
        ];
        for bomb in bombs {
            assert!(
                clean(&bomb).is_err(),
                "{}",
                bomb.chars().take(60).collect::<String>()
            );
        }
    }

    #[test]
    fn caps_resolution_and_coordinates() -> Result<()> {
        let out = clean(r#"<svg width="100000" height="50000"><rect x="1e99" y="2"/></svg>"#)?;
        assert!(out.contains(r#"width="2048""#) && out.contains(r#"height="1024""#));
        assert!(!out.contains("1e99"));
        Ok(())
    }

    #[test]
    fn bounds_dash_work_and_keeps_inherited_text_color() -> Result<()> {
        let short = clean(r#"<svg><path d="M0 0L100 0" stroke-dasharray="4 2"/></svg>"#)?;
        assert!(short.contains("stroke-dasharray"));
        let long = format!(
            r#"<svg><g stroke-dasharray="1 1"><path d="M0 0{}"/></g></svg>"#,
            "L9999 9999L0 0".repeat(20)
        );
        assert!(!clean(&long)?.contains("stroke-dasharray"));
        let out = clean(r#"<svg><text fill="$accent"><tspan>a</tspan></text></svg>"#)?;
        assert!(out.contains("<tspan>a</tspan>"));
        Ok(())
    }

    #[test]
    fn shape_paints_are_corrected_without_changing_framed_fills() -> Result<()> {
        for theme in [
            ChatInlineTheme::OceanDark,
            ChatInlineTheme::OceanLight,
            ChatInlineTheme::ClassicDark,
            ChatInlineTheme::ClassicLight,
            ChatInlineTheme::TwilightDark,
            ChatInlineTheme::TwilightLight,
            ChatInlineTheme::SakuraDark,
            ChatInlineTheme::SakuraLight,
        ] {
            let p = SvgPalette::for_theme(theme);
            let bg = format!("#{:06X}", p.bg);
            let border = p.paint("$border", false, true).unwrap();
            let border_rgb = u32::from_str_radix(border.trim_start_matches('#'), 16)?;
            assert!(contrast(border_rgb, p.bg) >= 3.0);
            for paint in [
                &bg,
                "$accent",
                "$muted",
                "#111",
                "#1112",
                "#EEEEEE20",
                "rgb(20,45,73)",
                "rgba(20,45,73,0.2)",
                "hsl(0,0%,95%)",
                "hsla(0,0%,5%,0.1)",
                "navy",
                "white",
            ] {
                let svg = format!(
                    r#"<svg><defs><linearGradient id="g"><stop stop-color="{paint}"/></linearGradient></defs><rect fill="{paint}" stroke="transparent"/><rect x="10" width="100" height="30" fill="{bg}" stroke="{paint}"/><text x="20" y="20" fill="$fg">Label</text></svg>"#
                );
                let sanitized = sanitize_svg(&svg, &p)?;
                let doc = roxmltree::Document::parse(&sanitized)?;
                let elements: Vec<_> = doc
                    .descendants()
                    .filter(|n| n.has_tag_name("rect"))
                    .collect();
                assert_eq!(elements[1].attribute("fill"), Some(bg.as_str()));
                let text = doc.descendants().find(|n| n.has_tag_name("text")).unwrap();
                let text_fill = text.attribute("fill").unwrap().trim_start_matches('#');
                assert!(contrast(u32::from_str_radix(text_fill, 16)?, p.bg) >= 4.5);
                let stop = doc.descendants().find(|n| n.has_tag_name("stop")).unwrap();
                for corrected in [
                    elements[0].attribute("fill"),
                    elements[1].attribute("stroke"),
                    stop.attribute("stop-color"),
                ] {
                    let color: svgtypes::Color = corrected.unwrap().parse()?;
                    let rgb = u32::from_be_bytes([0, color.red, color.green, color.blue]);
                    assert!(
                        contrast(mix_rgb(p.bg, rgb, f64::from(color.alpha) / 255.0), p.bg) >= 3.0
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn text_colors_meet_wcag_aa() {
        use ChatInlineTheme::*;
        for theme in [
            OceanDark,
            OceanLight,
            ClassicDark,
            ClassicLight,
            TwilightDark,
            TwilightLight,
            SakuraDark,
            SakuraLight,
        ] {
            let p = SvgPalette::for_theme(theme);
            for (token, backdrop) in [
                ("$bg", p.bg),
                ("$surface", p.surface),
                ("$border", p.border),
            ] {
                let source = format!(
                    r#"<svg viewBox="0 0 160 40"><rect width="160" height="40" fill="{token}"/><text x="8" y="20" fill="$fg">Backdrop</text></svg>"#
                );
                let sanitized = sanitize_svg(&source, &p).unwrap();
                let doc = roxmltree::Document::parse(&sanitized).unwrap();
                let rect = doc.descendants().find(|n| n.has_tag_name("rect")).unwrap();
                let text = doc.descendants().find(|n| n.has_tag_name("text")).unwrap();
                assert_eq!(
                    rect.attribute("fill"),
                    Some(format!("#{backdrop:06X}").as_str())
                );
                let fg = u32::from_str_radix(
                    text.attribute("fill").unwrap().trim_start_matches('#'),
                    16,
                )
                .unwrap();
                assert!(contrast(fg, backdrop) >= 4.5, "{theme:?} {token}");
            }
            let on_accent = p.paint("$on-accent", true, false).unwrap();
            assert_eq!(on_accent, format!("#{:06X}", p.on_accent));
            assert!(contrast(p.on_accent, p.accent) >= 4.5);
            let accent_box = r#"<svg viewBox="0 0 160 40"><rect width="160" height="40" fill="$accent" stroke="$on-accent"/><circle cx="8" cy="8" r="3" fill="var(--on-accent)"/><text x="8" y="20" fill="$on-accent">Accent</text></svg>"#;
            let sanitized = sanitize_svg(accent_box, &p).unwrap();
            let doc = roxmltree::Document::parse(&sanitized).unwrap();
            let rect = doc.descendants().find(|n| n.has_tag_name("rect")).unwrap();
            let text = doc.descendants().find(|n| n.has_tag_name("text")).unwrap();
            assert_eq!(
                rect.attribute("fill"),
                Some(format!("#{:06X}", p.accent).as_str())
            );
            let icon = doc
                .descendants()
                .find(|n| n.has_tag_name("circle"))
                .unwrap();
            assert_eq!(rect.attribute("stroke"), Some(on_accent.as_str()));
            assert_eq!(icon.attribute("fill"), Some(on_accent.as_str()));
            assert_eq!(text.attribute("fill"), Some(on_accent.as_str()));
            for token in [
                "$fg", "$muted", "$accent", "$success", "$warning", "$danger",
            ] {
                let paint = p.paint(token, true, false).unwrap();
                let fg = u32::from_str_radix(&paint[1..], 16).unwrap();
                for bg in [p.bg, p.surface] {
                    let ratio = contrast(fg, bg);
                    assert!(ratio >= 4.5, "{theme:?} {token} on {bg:06X} = {ratio:.2}");
                }
            }
        }
    }
}
