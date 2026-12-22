//! Safe SVG sanitization, bounded LRU image caching, and native GPUI rendering
//! via `gpui::Image(ImageFormat::Svg)`.
//!
//! Never fetches external resources, never executes scripts, and enforces strict
//! byte, element-count, nesting-depth, and allowlist limits before handing bytes
//! to GPUI's native SVG rasterizer.

use super::theme_contrast::{
    ensure_graphic_contrast, hsla_to_hex_string, hsla_to_rgb_u32, parse_hex_color,
};
use crate::i18n::t;
use gpui::{
    div, img, prelude::FluentBuilder as _, px, AnyElement, Hsla, Image, ImageFormat,
    InteractiveElement as _, IntoElement, ObjectFit, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _,
};
use gpui_component::tooltip::Tooltip;
use gpui_component::{StyledExt as _, Theme};
use same_core::Language;
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

pub const MAX_SVG_BYTES: usize = 32 * 1024;
pub const MAX_SVG_ELEMENTS: usize = 256;
pub const MAX_SVG_DEPTH: usize = 24;
pub const MAX_SVG_CACHE_ENTRIES: usize = 64;
const MAX_SVG_DIM: f32 = 2048.0;

const ALLOWED_TAGS: &[&str] = &[
    "svg",
    "g",
    "defs",
    "lineargradient",
    "radialgradient",
    "stop",
    "path",
    "rect",
    "circle",
    "ellipse",
    "line",
    "polyline",
    "polygon",
    "text",
    "tspan",
    "title",
    "desc",
    "clippath",
    "marker",
];

/// Refused anywhere in the source.
const FORBIDDEN_DECLARATIONS: &[&str] = &["<!doctype", "<!entity"];

/// Refused as element names. Only a whole name counts, so `<set>` is refused
/// without also matching longer names.
const FORBIDDEN_TAGS: &[&str] = &[
    "<script",
    "<foreignobject",
    "<iframe",
    "<object",
    "<embed",
    "<image",
    "<use",
    "<animate",
    "<set",
    "<feimage",
    "<a",
];

/// Refused inside attribute values. Label text may say "data:" freely.
const FORBIDDEN_IN_VALUES: &[&str] = &["javascript:", "vbscript:", "data:", "@import"];

fn has_tag(lower: &str, tag: &str) -> bool {
    lower.match_indices(tag).any(|(at, _)| {
        lower[at + tag.len()..]
            .chars()
            .next()
            .is_none_or(|c| c.is_ascii_whitespace() || c == '>' || c == '/')
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SvgSanitizeError {
    Empty,
    TooLarge(usize),
    ForbiddenContent(&'static str),
    MissingRootSvg,
    DisallowedTag(String),
    TooManyElements(usize),
    TooDeep(usize),
    ExternalReference,
    MalformedTag,
}

impl SvgSanitizeError {
    pub fn localized_message(&self, lang: Language) -> String {
        match self {
            Self::Empty => t(lang, "SVG データが空です", "SVG source is empty").to_string(),
            Self::TooLarge(n) => match lang {
                Language::Ja => format!("SVG サイズが上限を超えています ({n} bytes)"),
                Language::En => format!("SVG exceeds size limit ({n} bytes)"),
            },
            Self::ForbiddenContent(_) => t(
                lang,
                "安全のため禁止された要素または参照を含む SVG をブロックしました",
                "Blocked SVG containing disallowed elements or references",
            )
            .to_string(),
            Self::MissingRootSvg => t(
                lang,
                "ルート <svg> 要素が見つかりません",
                "Missing root <svg> element",
            )
            .to_string(),
            Self::DisallowedTag(tag) => match lang {
                Language::Ja => format!("許可されていない SVG 要素です: <{tag}>"),
                Language::En => format!("Disallowed SVG element: <{tag}>"),
            },
            Self::TooManyElements(n) => match lang {
                Language::Ja => format!("SVG 要素数が上限を超えています ({n})"),
                Language::En => format!("SVG element count exceeds limit ({n})"),
            },
            Self::TooDeep(d) => match lang {
                Language::Ja => format!("SVG ネスト深度が上限を超えています ({d})"),
                Language::En => format!("SVG nesting depth exceeds limit ({d})"),
            },
            Self::ExternalReference => t(
                lang,
                "外部リソース参照を含む SVG は表示できません",
                "External resource references are not allowed in SVG",
            )
            .to_string(),
            Self::MalformedTag => {
                t(lang, "SVG の構文が不正です", "Malformed SVG markup").to_string()
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct SanitizedSvg {
    pub bytes: Vec<u8>,
    pub width: f32,
    pub height: f32,
}

/// Validates and sanitizes untrusted SVG markup against our strict allowlist,
/// complexity caps, and active theme contrast rules.
pub fn sanitize_svg(source: &str, bg: Hsla, fg: Hsla) -> Result<SanitizedSvg, SvgSanitizeError> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return Err(SvgSanitizeError::Empty);
    }
    if trimmed.len() > MAX_SVG_BYTES {
        return Err(SvgSanitizeError::TooLarge(trimmed.len()));
    }

    let lower = trimmed.to_ascii_lowercase();
    for forbidden in FORBIDDEN_DECLARATIONS {
        if lower.contains(forbidden) {
            return Err(SvgSanitizeError::ForbiddenContent(forbidden));
        }
    }
    for forbidden in FORBIDDEN_TAGS {
        if has_tag(&lower, forbidden) {
            return Err(SvgSanitizeError::ForbiddenContent(forbidden));
        }
    }
    if lower.contains("<style") && (lower.contains("url(") || lower.contains("expression(")) {
        return Err(SvgSanitizeError::ForbiddenContent("<style"));
    }

    let mut out = String::with_capacity(trimmed.len() + 64);
    let mut chars = trimmed.char_indices().peekable();
    let mut element_count = 0usize;
    let mut depth = 0usize;
    let mut saw_root_svg = false;
    let mut width = 320.0f32;
    let mut height = 180.0f32;
    let fg_hex = hsla_to_hex_string(fg);

    while let Some((idx, ch)) = chars.next() {
        if ch != '<' {
            out.push(ch);
            continue;
        }
        // Skip XML comments <!-- ... --> and processing instructions <? ... ?>
        let rest = &trimmed[idx..];
        if rest.starts_with("<!--") {
            let Some(end_rel) = rest.find("-->") else {
                return Err(SvgSanitizeError::MalformedTag);
            };
            let target = idx + end_rel + 3;
            while chars.peek().is_some_and(|(i, _)| *i < target) {
                chars.next();
            }
            continue;
        }
        if rest.starts_with("<?") {
            let Some(end_rel) = rest.find("?>") else {
                return Err(SvgSanitizeError::MalformedTag);
            };
            let target = idx + end_rel + 2;
            while chars.peek().is_some_and(|(i, _)| *i < target) {
                chars.next();
            }
            continue;
        }

        // Find end of tag `>` respecting quotes.
        let mut tag_end = None;
        let mut quote: Option<char> = None;
        for (i, c) in chars.by_ref() {
            match quote {
                Some(q) if c == q => quote = None,
                Some(_) => {}
                None if c == '"' || c == '\'' => quote = Some(c),
                None if c == '>' => {
                    tag_end = Some(i);
                    break;
                }
                None => {}
            }
        }
        let Some(end_idx) = tag_end else {
            return Err(SvgSanitizeError::MalformedTag);
        };
        let raw_inner = trimmed[idx + 1..end_idx].trim();
        if raw_inner.is_empty() {
            return Err(SvgSanitizeError::MalformedTag);
        }

        let is_closing = raw_inner.starts_with('/');
        let is_self_closing = !is_closing && raw_inner.ends_with('/');
        let inner = raw_inner
            .trim_start_matches('/')
            .trim_end_matches('/')
            .trim();

        let tag_name_end = inner
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(inner.len());
        let tag_name = &inner[..tag_name_end];
        let tag_lower = tag_name.to_ascii_lowercase();
        if !ALLOWED_TAGS.contains(&tag_lower.as_str()) {
            return Err(SvgSanitizeError::DisallowedTag(tag_name.to_string()));
        }

        if is_closing {
            depth = depth.saturating_sub(1);
            out.push_str("</");
            out.push_str(tag_name);
            out.push('>');
            continue;
        }

        element_count += 1;
        if element_count > MAX_SVG_ELEMENTS {
            return Err(SvgSanitizeError::TooManyElements(element_count));
        }
        if !is_self_closing {
            depth += 1;
            if depth > MAX_SVG_DEPTH {
                return Err(SvgSanitizeError::TooDeep(depth));
            }
        }
        if tag_lower == "svg" && !saw_root_svg {
            saw_root_svg = true;
        }

        let attr_str = inner[tag_name_end..].trim();
        let attrs = parse_and_sanitize_attrs(attr_str, &tag_lower, bg, &fg_hex)?;

        if tag_lower == "svg" {
            if let Some((w, h)) = extract_svg_dimensions(&attrs) {
                width = w;
                height = h;
            }
        }

        out.push('<');
        out.push_str(tag_name);
        if tag_lower == "svg" && !attrs.iter().any(|(k, _)| k.eq_ignore_ascii_case("xmlns")) {
            out.push_str(r#" xmlns="http://www.w3.org/2000/svg""#);
        }
        for (k, v) in attrs {
            out.push(' ');
            out.push_str(&k);
            out.push_str("=\"");
            out.push_str(&escape_xml_attr(&v));
            out.push('"');
        }
        if is_self_closing {
            out.push_str("/>");
        } else {
            out.push('>');
        }
    }

    if !saw_root_svg {
        return Err(SvgSanitizeError::MissingRootSvg);
    }

    Ok(SanitizedSvg {
        bytes: out.into_bytes(),
        width,
        height,
    })
}

fn parse_and_sanitize_attrs(
    raw: &str,
    _tag_lower: &str,
    bg: Hsla,
    fg_hex: &str,
) -> Result<Vec<(String, String)>, SvgSanitizeError> {
    let mut attrs = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = raw[name_start..i].trim();
        if name.is_empty() {
            break;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1; // skip '='
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let value = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != q {
                i += 1;
            }
            let v = &raw[val_start..i];
            if i < bytes.len() {
                i += 1;
            }
            v
        } else {
            let val_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            &raw[val_start..i]
        };

        let name_lower = name.to_ascii_lowercase();
        // Drop all event handlers (onload, onclick, etc.)
        if name_lower.starts_with("on") {
            continue;
        }
        let val_trimmed = value.trim();
        let val_lower = val_trimmed.to_ascii_lowercase();
        if let Some(forbidden) = FORBIDDEN_IN_VALUES.iter().find(|f| val_lower.contains(*f)) {
            return Err(SvgSanitizeError::ForbiddenContent(forbidden));
        }
        // Block external references in href/xlink:href or url(...)
        if name_lower == "href" || name_lower == "xlink:href" {
            if !val_trimmed.starts_with('#') {
                return Err(SvgSanitizeError::ExternalReference);
            }
        }
        if val_lower.contains("url(") {
            // Only permit internal fragment references like url(#grad1)
            let is_safe_fragment = val_trimmed.split("url(").skip(1).all(|seg| {
                let inner = seg.split(')').next().unwrap_or("").trim();
                let unquoted = inner.trim_matches(|c| c == '\'' || c == '"');
                unquoted.starts_with('#')
            });
            if !is_safe_fragment {
                return Err(SvgSanitizeError::ExternalReference);
            }
        }
        if val_lower.contains("http://")
            || val_lower.contains("https://")
            || val_lower.contains("file://")
        {
            // Allow standard SVG XML namespace declarations only.
            if name_lower != "xmlns" && !name_lower.starts_with("xmlns:") {
                return Err(SvgSanitizeError::ExternalReference);
            }
        }

        // Theme contrast protection for color attributes
        let sanitized_val = if matches!(
            name_lower.as_str(),
            "fill" | "stroke" | "stop-color" | "color"
        ) {
            sanitize_svg_color(val_trimmed, bg, fg_hex)
        } else {
            val_trimmed.to_string()
        };

        attrs.push((name.to_string(), sanitized_val));
    }
    Ok(attrs)
}

fn sanitize_svg_color(val: &str, bg: Hsla, fg_hex: &str) -> String {
    if val.eq_ignore_ascii_case("currentcolor") {
        return fg_hex.to_string();
    }
    if val.eq_ignore_ascii_case("none")
        || val.eq_ignore_ascii_case("transparent")
        || val.starts_with("url(")
    {
        return val.to_string();
    }
    if let Some(parsed) = parse_hex_color(val) {
        let protected = ensure_graphic_contrast(parsed, bg);
        return hsla_to_hex_string(protected);
    }
    val.to_string()
}

fn extract_svg_dimensions(attrs: &[(String, String)]) -> Option<(f32, f32)> {
    let parse_len = |s: &str| -> Option<f32> {
        let cleaned = s.trim().trim_end_matches("px");
        cleaned
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
    };
    let explicit_w = attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("width"))
        .and_then(|(_, v)| parse_len(v));
    let explicit_h = attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("height"))
        .and_then(|(_, v)| parse_len(v));
    if let (Some(w), Some(h)) = (explicit_w, explicit_h) {
        return Some((w.clamp(24.0, MAX_SVG_DIM), h.clamp(24.0, MAX_SVG_DIM)));
    }
    let vb = attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("viewbox"))
        .map(|(_, v)| v.as_str())?;
    let nums: Vec<f32> = vb
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<f32>().ok())
        .collect();
    if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
        return Some((
            nums[2].clamp(24.0, MAX_SVG_DIM),
            nums[3].clamp(24.0, MAX_SVG_DIM),
        ));
    }
    None
}

fn escape_xml_attr(s: &str) -> String {
    s.replace('"', "&quot;")
}

struct CachedSvgEntry {
    key: u64,
    image: Arc<Image>,
    width: f32,
    height: f32,
}

/// Wraps engine output, whose root always carries numeric `width` and `height`.
fn engine_svg(source: &str) -> SanitizedSvg {
    let root = source.split('>').next().unwrap_or_default();
    let size = |name: &str, default: f32| {
        root.split_once(&format!(" {name}=\""))
            .and_then(|(_, rest)| rest.split('"').next()?.parse::<f32>().ok())
            .map_or(default, |v| v.clamp(24.0, MAX_SVG_DIM))
    };
    SanitizedSvg {
        width: size("width", 320.0),
        height: size("height", 180.0),
        bytes: source.as_bytes().to_vec(),
    }
}

/// Bounded LRU cache of sanitized GPUI SVG `Image` objects.
pub struct SvgImageCache {
    /// The sources were re-serialised by the native engine's sanitizer with
    /// theme colours already applied: sanitizing them again here would recolour
    /// its backgrounds and reject harmless text such as "Data:". Never set for
    /// trees that come from sandboxed extensions.
    pub engine_output: bool,
    capacity: usize,
    entries: RefCell<VecDeque<CachedSvgEntry>>,
}

impl Default for SvgImageCache {
    fn default() -> Self {
        Self::new(MAX_SVG_CACHE_ENTRIES)
    }
}

impl SvgImageCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            engine_output: false,
            capacity: capacity.max(1),
            entries: RefCell::new(VecDeque::new()),
        }
    }

    fn cache_key(source: &str, bg: Hsla, fg: Hsla) -> u64 {
        let mut h = DefaultHasher::new();
        source.hash(&mut h);
        hsla_to_rgb_u32(bg).hash(&mut h);
        hsla_to_rgb_u32(fg).hash(&mut h);
        h.finish()
    }

    pub fn get_or_sanitize(
        &self,
        source: &str,
        bg: Hsla,
        fg: Hsla,
    ) -> Result<(Arc<Image>, f32, f32), SvgSanitizeError> {
        let key = Self::cache_key(source, bg, fg);
        {
            let mut entries = self.entries.borrow_mut();
            if let Some(pos) = entries.iter().position(|e| e.key == key) {
                if let Some(entry) = entries.remove(pos) {
                    let out = (Arc::clone(&entry.image), entry.width, entry.height);
                    entries.push_back(entry);
                    return Ok(out);
                }
            }
        }
        let sanitized = if self.engine_output {
            engine_svg(source)
        } else {
            sanitize_svg(source, bg, fg)?
        };
        let image = Arc::new(Image::from_bytes(ImageFormat::Svg, sanitized.bytes));
        let out = (Arc::clone(&image), sanitized.width, sanitized.height);
        let mut entries = self.entries.borrow_mut();
        while entries.len() >= self.capacity {
            entries.pop_front();
        }
        entries.push_back(CachedSvgEntry {
            key,
            image,
            width: sanitized.width,
            height: sanitized.height,
        });
        Ok(out)
    }

    #[allow(dead_code)]
    pub fn clear(&self) {
        self.entries.borrow_mut().clear();
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.borrow().len()
    }
}

/// Renders an untrusted SVG node natively via `gpui::Image(ImageFormat::Svg)`
/// after strict sanitization and theme contrast protection.
pub fn render_svg_node(
    id_prefix: &str,
    source: &str,
    alt: &str,
    max_width: f32,
    cache: &SvgImageCache,
    theme: &Theme,
    lang: Language,
) -> AnyElement {
    let surface = if cache.engine_output {
        theme.background
    } else {
        theme.sidebar
    };
    match cache.get_or_sanitize(source, surface, theme.foreground) {
        Ok((image, w, h)) => {
            let cap_w = max_width.clamp(120.0, 760.0);
            let scale = if w > cap_w { cap_w / w } else { 1.0 };
            let disp_w = (w * scale).max(32.0);
            let disp_h = (h * scale).clamp(32.0, 520.0);
            let alt_str = if alt.trim().is_empty() {
                t(lang, "SVG 図解", "SVG graphic").to_string()
            } else {
                alt.to_string()
            };
            let tip = alt_str.clone();
            div()
                .id(SharedString::from(format!("inline-svg-{id_prefix}")))
                .v_flex()
                .gap_1()
                .p_2()
                .rounded(px(8.0))
                .border_1()
                .border_color(theme.border)
                .bg(surface)
                .items_center()
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .child(
                    img(image)
                        .w(px(disp_w))
                        .h(px(disp_h))
                        .object_fit(ObjectFit::Contain),
                )
                .when(!alt.trim().is_empty(), |d| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(alt_str),
                    )
                })
                .into_any_element()
        }
        Err(err) => div()
            .v_flex()
            .gap_1()
            .p_3()
            .rounded(px(8.0))
            .border_1()
            .border_color(theme.border)
            .bg(theme.muted.opacity(0.35))
            .child(
                div()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(if alt.trim().is_empty() {
                        t(lang, "SVG を表示できません", "Unable to render SVG").to_string()
                    } else {
                        alt.to_string()
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(err.localized_message(lang)),
            )
            .into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::inline_ui_renderer::theme_contrast::{contrast_ratio_hsla, rgb_u32_to_hsla};

    #[test]
    fn sanitize_accepts_valid_svg_and_replaces_current_color() {
        let bg = rgb_u32_to_hsla(0x142D49);
        let fg = rgb_u32_to_hsla(0xE8FAFF);
        let svg = r##"<svg viewBox="0 0 200 100"><rect x="10" y="10" width="80" height="40" fill="currentColor" stroke="#142d49"/></svg>"##;
        let out = sanitize_svg(svg, bg, fg).expect("valid svg");
        let text = String::from_utf8(out.bytes).unwrap();
        assert!(text.contains("#e8faff"));
        assert!(!text.contains("currentColor"));
        assert_eq!(out.width, 200.0);
        assert_eq!(out.height, 100.0);
        // Low-contrast stroke #142d49 on #142d49 must have been boosted
        assert!(!text.contains(r##"stroke="#142d49""##));
    }

    #[test]
    fn sanitize_blocks_script_foreign_object_and_external_refs() {
        let bg = rgb_u32_to_hsla(0xFFFFFF);
        let fg = rgb_u32_to_hsla(0x0A0A0A);
        assert!(matches!(
            sanitize_svg("<svg><script>alert(1)</script></svg>", bg, fg),
            Err(SvgSanitizeError::ForbiddenContent(_))
        ));
        assert!(matches!(
            sanitize_svg("<svg><foreignObject><div/></foreignObject></svg>", bg, fg),
            Err(SvgSanitizeError::ForbiddenContent(_))
        ));
        assert!(matches!(
            sanitize_svg(
                r#"<svg><rect fill="url(https://evil.test/x)"/></svg>"#,
                bg,
                fg
            ),
            Err(SvgSanitizeError::ExternalReference)
        ));
        // Internal gradient fragment reference is permitted
        let grad = r##"<svg viewBox="0 0 100 100"><defs><linearGradient id="g"><stop offset="0%" stop-color="#3b82f6"/></linearGradient></defs><rect width="100" height="100" fill="url(#g)"/></svg>"##;
        assert!(sanitize_svg(grad, bg, fg).is_ok());
    }

    #[test]
    fn sanitize_strips_event_handlers_and_enforces_limits() {
        let bg = rgb_u32_to_hsla(0xFFFFFF);
        let fg = rgb_u32_to_hsla(0x0A0A0A);
        let with_event = r#"<svg width="100" height="50" onload="evil()"><circle cx="10" cy="10" r="5" onclick="bad()"/></svg>"#;
        let out = sanitize_svg(with_event, bg, fg).unwrap();
        let text = String::from_utf8(out.bytes).unwrap();
        assert!(!text.contains("onload"));
        assert!(!text.contains("onclick"));

        let oversized = format!("<svg>{}</svg>", "a".repeat(MAX_SVG_BYTES + 10));
        assert!(matches!(
            sanitize_svg(&oversized, bg, fg),
            Err(SvgSanitizeError::TooLarge(_))
        ));

        let too_many = format!(
            "<svg>{}</svg>",
            "<rect width=\"1\" height=\"1\"/>".repeat(MAX_SVG_ELEMENTS + 5)
        );
        assert!(matches!(
            sanitize_svg(&too_many, bg, fg),
            Err(SvgSanitizeError::TooManyElements(_))
        ));
    }

    #[test]
    fn lru_cache_respects_capacity() {
        let cache = SvgImageCache::new(2);
        let bg = rgb_u32_to_hsla(0x142D49);
        let fg = rgb_u32_to_hsla(0xE8FAFF);
        for i in 0..4 {
            let s = format!(r#"<svg viewBox="0 0 10 10"><circle cx="{i}" cy="5" r="2"/></svg>"#);
            let _ = cache.get_or_sanitize(&s, bg, fg).unwrap();
        }
        assert_eq!(cache.len(), 2);
        // Sanity check contrast helper linkage
        assert!(contrast_ratio_hsla(fg, bg) >= 4.5);
    }

    #[test]
    fn native_engine_output_is_shown_unchanged_in_every_theme() {
        use same_core::{ColorTheme, ThemeMode};
        use same_ext_api::ChatInlineTheme as T;
        use same_ext_generative_ui::svg::{sanitize_svg as engine_sanitize, SvgPalette};

        let source = r#"<svg viewBox="0 0 120 40"><rect width="120" height="40" fill="$surface" stroke="$border"/><rect width="40" height="20" fill="$accent"/><text x="2" y="12" fill="$on-accent">Data: 42</text></svg>"#;
        for (inline, color, mode) in [
            (T::OceanDark, ColorTheme::Ocean, ThemeMode::Dark),
            (T::OceanLight, ColorTheme::Ocean, ThemeMode::Light),
            (T::ClassicDark, ColorTheme::Classic, ThemeMode::Dark),
            (T::ClassicLight, ColorTheme::Classic, ThemeMode::Light),
            (T::TwilightDark, ColorTheme::Twilight, ThemeMode::Dark),
            (T::TwilightLight, ColorTheme::Twilight, ThemeMode::Light),
            (T::SakuraDark, ColorTheme::Sakura, ThemeMode::Dark),
            (T::SakuraLight, ColorTheme::Sakura, ThemeMode::Light),
        ] {
            let engine = SvgPalette::for_theme(inline);
            let app = crate::theme::palette(color, mode);
            // The engine draws for the background the app paints behind it.
            assert_eq!(engine.bg, app.background);
            let clean = engine_sanitize(source, &engine).unwrap();
            let (bg, fg) = (
                rgb_u32_to_hsla(app.background),
                rgb_u32_to_hsla(app.foreground),
            );
            let cache = SvgImageCache::new(1);
            // The filter for untrusted markup would recolour the shapes.
            let (untrusted, _, _) = cache.get_or_sanitize(&clean, bg, fg).unwrap();
            assert_ne!(untrusted.bytes, clean.as_bytes());
            let mut cache = SvgImageCache::new(1);
            cache.engine_output = true;
            let (image, width, height) = cache.get_or_sanitize(&clean, bg, fg).unwrap();
            assert_eq!(image.bytes, clean.as_bytes());
            assert_eq!((width, height), (120.0, 40.0));
        }
    }

    #[test]
    fn sanitize_reads_schemes_in_attributes_and_tag_names_whole() {
        let bg = rgb_u32_to_hsla(0xFFFFFF);
        let fg = rgb_u32_to_hsla(0x0A0A0A);
        let label = r#"<svg viewBox="0 0 90 20"><title>data: flow</title><text x="1" y="9">data: JSON, javascript: and @import</text></svg>"#;
        let out = sanitize_svg(label, bg, fg).expect("label text is not a reference");
        assert!(String::from_utf8(out.bytes).unwrap().contains("data: JSON"));

        for bad in [
            r#"<svg><rect fill="data:image/png;base64,AA"/></svg>"#,
            r#"<svg><rect style="x: JavaScript:alert(1)"/></svg>"#,
            "<svg><set/></svg>",
            "<svg><set\nattributeName='x'/></svg>",
            "<svg><a>x</a></svg>",
            "<svg><USE/></svg>",
        ] {
            assert!(
                matches!(
                    sanitize_svg(bad, bg, fg),
                    Err(SvgSanitizeError::ForbiddenContent(_))
                ),
                "{bad}"
            );
        }
        // A longer name is not the forbidden one, but the allowlist refuses it.
        assert!(matches!(
            sanitize_svg("<svg><settings/></svg>", bg, fg),
            Err(SvgSanitizeError::DisallowedTag(_))
        ));
    }
}
