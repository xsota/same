//! Turns a parsed spec plus block state into a `DeclarativeUiTree`, and
//! resolves user actions locally. Untrusted input is converted node by node:
//! a bad node is dropped, and only block-wide limits reject the whole block.

use crate::expr::{self, Budget};
use crate::spec::{parse_spec, Parsed, Spec, SpecAdapter};
use crate::state::{valid_name, BlockState};
use crate::svg::{sanitize_svg, SvgPalette};
use anyhow::{anyhow, bail, Result};
use same_ext_api::ui::{card, muted, text, vstack, MAX_UI_TREE_DEPTH};
use same_ext_api::{
    ChatInlineActionContext, ChatInlineLanguage, ChatInlineRenderContext, DeclarativeUiTree,
    UiActionResponse, UiNode, MAX_UI_NODES,
};
use serde_json::{json, Map, Value};

const MAX_ACTION_TEXT: usize = 8 * 1024;
const MAX_FALLBACK_SOURCE: usize = 4000;
const MAX_DIAGNOSTICS: usize = 16;

#[derive(Debug, Clone, PartialEq)]
pub struct Rendered {
    pub tree: DeclarativeUiTree,
    /// Problems that caused parts of the block to be dropped or replaced.
    pub diagnostics: Vec<String>,
    /// The block could not be shown and `tree` is an explanatory fallback.
    pub fallback: bool,
}

/// A live block. Hosts may keep it (for example in an LRU) while the body is
/// unchanged, so derived values are only re-evaluated when their inputs change.
pub struct Block {
    context: ChatInlineRenderContext,
    spec: Result<Spec, String>,
    state: BlockState,
}

struct Renderer<'a> {
    spec: &'a Spec,
    state: &'a mut BlockState,
    palette: SvgPalette,
    streaming: bool,
    budget: Budget,
    nodes: usize,
    overflow: bool,
    diagnostics: Vec<String>,
}

fn escape_xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Removes the Markdown constructs that would make the renderer fetch a
/// resource or interpret HTML.
fn inert_markdown(source: &str) -> String {
    let source = source.replace("![", "! [");
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '<'
            && chars
                .peek()
                .is_some_and(|n| n.is_ascii_alphabetic() || matches!(n, '/' | '!' | '?'))
        {
            out.push_str("&lt;");
        } else {
            out.push(c);
        }
    }
    out
}

fn stringify(value: &mut Value) {
    if matches!(value, Value::Number(_) | Value::Bool(_)) {
        *value = expr::display(value).into();
    }
}

fn items<'a>(node: &'a mut Map<String, Value>, key: &str) -> Option<&'a mut Vec<Value>> {
    node.get_mut(key)?.as_array_mut()
}

impl Renderer<'_> {
    fn diagnose(&mut self, message: impl Into<String>) {
        if !self.streaming && self.diagnostics.len() < MAX_DIAGNOSTICS {
            self.diagnostics.push(message.into());
        }
    }

    fn eval(&mut self, source: &str) -> Option<Value> {
        match self.state.evaluate(source, &mut self.budget) {
            Ok(value) => Some(value),
            Err(error) => {
                self.diagnose(format!("{source}: {error}"));
                None
            }
        }
    }

    /// Expands `{{ expr }}`. The second value reports whether all succeeded.
    fn interpolate(&mut self, template: &str, xml: bool) -> (String, bool) {
        let mut out = String::new();
        let mut ok = true;
        let mut rest = template;
        while let Some(start) = rest.find("{{") {
            let Some(length) = rest[start + 2..].find("}}") else {
                break;
            };
            out.push_str(&rest[..start]);
            match self.eval(&rest[start + 2..start + 2 + length]) {
                Some(value) if xml => out.push_str(&escape_xml(&expr::display(&value))),
                Some(value) => out.push_str(&expr::display(&value)),
                None => {
                    ok = false;
                    out.push_str(if self.streaming { "…" } else { "—" });
                }
            }
            rest = &rest[start + 2 + length + 2..];
            if out.len() > same_ext_api::MAX_UI_PAYLOAD_BYTES {
                self.overflow = true;
                return (String::new(), false);
            }
        }
        out.push_str(rest);
        (out, ok)
    }

    /// Resolves `{"$expr": ..}` and string templates inside a node property.
    fn resolve(&mut self, value: &Value) -> Value {
        if self.overflow {
            return Value::Null;
        }
        match value {
            Value::String(s) if s.contains("{{") => self.interpolate(s, false).0.into(),
            Value::Array(items) => items.iter().map(|v| self.resolve(v)).collect(),
            Value::Object(object) => match object.get("$expr").and_then(Value::as_str) {
                Some(source) => self.eval(source).unwrap_or(Value::Null),
                None => object
                    .iter()
                    .map(|(k, v)| (k.clone(), self.resolve(v)))
                    .collect::<Map<_, _>>()
                    .into(),
            },
            other => other.clone(),
        }
    }

    fn action_id(&self, value: Option<&Value>) -> Option<String> {
        let name = value?.as_str()?;
        (self.spec.actions.contains_key(name) || name == "reset").then(|| format!("do:{name}"))
    }

    fn children(&mut self, value: Option<&Value>, depth: usize, path: &str) -> Vec<UiNode> {
        let Some(list) = value.and_then(Value::as_array) else {
            return Vec::new();
        };
        list.iter()
            .enumerate()
            .filter_map(|(i, child)| self.node(child, depth + 1, &format!("{path}.{i}")))
            .collect()
    }

    fn node(&mut self, value: &Value, depth: usize, path: &str) -> Option<UiNode> {
        if self.overflow {
            return None;
        }
        let source = value.as_object()?;
        let raw_kind = source.get("kind")?.as_str()?;
        let shorthand = raw_kind.strip_suffix("_chart").and_then(chart_type);
        let kind = match raw_kind {
            "vstack" => "v_stack",
            "hstack" => "h_stack",
            _ if shorthand.is_some() => "chart",
            other => other,
        };
        if let Some(condition) = source.get("visible_if").and_then(Value::as_str) {
            if !self.eval(condition).is_some_and(|v| expr::truthy(&v)) {
                return None;
            }
        }
        self.nodes += 1;
        if self.nodes > MAX_UI_NODES || depth > MAX_UI_TREE_DEPTH {
            self.overflow = true;
            return None;
        }

        let mut node = Map::new();
        for (key, property) in source {
            // IDs that trigger behaviour are only ever assigned by the engine.
            if matches!(
                key.as_str(),
                "kind"
                    | "visible_if"
                    | "bind"
                    | "action"
                    | "action_id"
                    | "submit_action_id"
                    | "children"
                    | "sections"
                    | "tabs"
            ) {
                continue;
            }
            let resolved = if kind == "svg" && key == "source" {
                let template = property.as_str().unwrap_or_default();
                self.interpolate(template, true).0.into()
            } else {
                self.resolve(property)
            };
            node.insert(key.clone(), resolved);
        }
        node.insert("kind".into(), kind.into());
        if kind == "chart" {
            normalize_chart_type(&mut node, shorthand);
        }

        match kind {
            "v_stack" | "h_stack" | "card" | "scroll" | "grid" => {
                let children = self.children(source.get("children"), depth, path);
                node.insert("children".into(), serde_json::to_value(children).ok()?);
            }
            "accordion" | "tabs" => {
                let key = if kind == "tabs" { "tabs" } else { "sections" };
                let sections: Vec<Value> = source
                    .get(key)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .enumerate()
                    .filter_map(|(i, section)| {
                        let label = self.resolve(section.get("label")?);
                        let path = format!("{path}.{i}");
                        let children = self.children(section.get("children"), depth, &path);
                        Some(json!({"label": expr::display(&label), "children": children}))
                    })
                    .collect();
                node.insert(key.into(), sections.into());
            }
            _ => {}
        }
        self.normalize(kind, source, &mut node, path)?;

        let parsed = serde_json::from_value::<UiNode>(node.into()).map_err(anyhow::Error::from);
        let checked = parsed.and_then(|mut parsed| {
            match &mut parsed {
                UiNode::Markdown { text } => *text = inert_markdown(text),
                UiNode::Svg { source, alt } => match sanitize_svg(source, &self.palette) {
                    Ok(clean) => *source = clean,
                    Err(error) => {
                        self.diagnose(format!("svg: {error}"));
                        return Ok(muted(alt.clone()));
                    }
                },
                // Containers are covered by the final whole-tree validation.
                UiNode::VStack { .. }
                | UiNode::HStack { .. }
                | UiNode::Card { .. }
                | UiNode::Scroll { .. }
                | UiNode::Tabs { .. }
                | UiNode::Accordion { .. } => {}
                UiNode::Grid { columns, .. } => *columns = (*columns).clamp(1, 16),
                leaf => DeclarativeUiTree::new(leaf.clone()).validate()?,
            }
            Ok(parsed)
        });
        match checked {
            Ok(node) => Some(node),
            Err(error) => {
                self.diagnose(format!("{kind}: {error}"));
                None
            }
        }
    }

    /// Fills defaults and discards invalid optional data for one node kind.
    fn normalize(
        &mut self,
        kind: &str,
        source: &Map<String, Value>,
        node: &mut Map<String, Value>,
        path: &str,
    ) -> Option<()> {
        for (key, allowed) in [
            (
                "tone",
                &["default", "muted", "accent", "success", "warning", "danger"][..],
            ),
            ("size", &["xs", "sm", "base", "lg"]),
            ("align", &["start", "center", "end", "between"]),
            ("variant", &["outline", "primary", "ghost", "danger"]),
        ] {
            if node
                .get(key)
                .is_some_and(|v| !v.as_str().is_some_and(|s| allowed.contains(&s)))
            {
                node.remove(key);
            }
        }
        for key in ["text", "label", "title", "subtitle", "description", "key"] {
            if let Some(value) = node.get_mut(key) {
                stringify(value);
            }
        }
        if matches!(kind, "metric" | "key_value") {
            if let Some(value) = node.get_mut("value") {
                stringify(value);
            }
        }
        if let Some(options) = items(node, "options") {
            for option in options {
                if !option.is_object() {
                    let value = expr::display(option);
                    *option = json!({"value": value, "label": value});
                }
            }
        }

        match kind {
            "button" => {
                node.insert("id".into(), path.into());
                let action = self.action_id(source.get("action"));
                if action.is_none() || self.streaming {
                    node.insert("disabled".into(), true.into());
                }
                node.insert("action_id".into(), action.unwrap_or_default().into());
            }
            "slider" | "number_input" | "checkbox" | "toggle" | "select" | "radio"
            | "segmented_control" | "checklist" | "text_input" => {
                self.bind(kind, source, node, path)
            }
            "list" | "timeline" => {
                if kind == "list" {
                    node.insert("id".into(), path.into());
                }
                for (i, item) in items(node, "items").into_iter().flatten().enumerate() {
                    let Some(item) = item.as_object_mut() else {
                        continue;
                    };
                    item.insert("id".into(), format!("{path}.{i}").into());
                    item.remove("action_id");
                    let action = self.action_id(item.get("action"));
                    if let Some(action) = action.filter(|_| !self.streaming) {
                        item.insert("action_id".into(), action.into());
                    }
                }
                if let Some(list) = items(node, "items") {
                    list.retain(|item| item.get("title").is_some_and(Value::is_string));
                }
            }
            "progress" | "gauge" => {
                let bound = |key: &str, default: f64| {
                    node.get(key).and_then(Value::as_f64).unwrap_or(default)
                };
                let (min, max) = if kind == "gauge" {
                    (bound("min", 0.0), bound("max", 100.0))
                } else {
                    (0.0, 1.0)
                };
                let value = node.get("value")?.as_f64()?;
                if min < max {
                    node.insert("value".into(), value.clamp(min, max).into());
                }
                if kind == "gauge" {
                    node.insert("min".into(), min.into());
                    node.insert("max".into(), max.into());
                }
            }
            "chart" => {
                for label in items(node, "labels")?.iter_mut() {
                    stringify(label);
                }
                let labels = items(node, "labels")?.len();
                items(node, "series")?.retain_mut(|series| {
                    if let Some(series) = series.as_object_mut() {
                        normalize_chart_type(series, None);
                    }
                    series
                        .get("values")
                        .and_then(Value::as_array)
                        .is_some_and(|v| v.len() == labels && v.iter().all(Value::is_number))
                });
            }
            "table" => {
                for header in items(node, "headers")?.iter_mut() {
                    stringify(header);
                }
                let columns = items(node, "headers")?.len();
                let rows = items(node, "rows")?;
                rows.retain(|row| row.as_array().is_some_and(|r| r.len() == columns));
                for row in rows {
                    for cell in row.as_array_mut().into_iter().flatten() {
                        stringify(cell);
                    }
                }
            }
            "diagram" => {
                let mut ids = std::collections::HashSet::new();
                items(node, "nodes")?.retain(|n| {
                    n.get("label").is_some_and(Value::is_string)
                        && n.get("id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| !id.is_empty() && ids.insert(id.to_owned()))
                });
                if let Some(edges) = items(node, "edges") {
                    edges.retain(|edge| {
                        ["from", "to"].iter().all(|end| {
                            edge.get(*end)
                                .and_then(Value::as_str)
                                .is_some_and(|id| ids.contains(id))
                        })
                    });
                } else {
                    node.insert("edges".into(), json!([]));
                }
            }
            "canvas" => {
                for primitive in items(node, "primitives")?.iter_mut() {
                    if let Some(primitive) = primitive.as_object_mut() {
                        primitive.entry("tone").or_insert_with(|| "default".into());
                    }
                }
            }
            _ => {}
        }
        Some(())
    }

    /// Connects a control to a declared state key. A control whose key is
    /// missing or of the wrong type stays local and reports no changes.
    fn bind(
        &mut self,
        kind: &str,
        source: &Map<String, Value>,
        node: &mut Map<String, Value>,
        path: &str,
    ) {
        let key = source
            .get("bind")
            .or_else(|| source.get("state_key"))
            .and_then(Value::as_str)
            .unwrap_or(path)
            .to_owned();
        node.insert("id".into(), path.into());
        node.insert("state_key".into(), key.clone().into());
        node.entry("label").or_insert_with(|| key.clone().into());
        let value = self.state.get(&key).filter(|value| match kind {
            "slider" | "number_input" => value.is_number(),
            "checkbox" | "toggle" => value.is_boolean(),
            "checklist" => value.is_array(),
            _ => value.is_string(),
        });
        let action =
            (value.is_some() && !self.streaming && valid_name(&key)).then(|| format!("set:{key}"));
        let value = value.cloned();
        let action_key = if kind == "text_input" {
            "submit_action_id"
        } else {
            "action_id"
        };
        if let Some(action) = action {
            node.insert(action_key.into(), action.into());
        }
        match kind {
            "slider" | "number_input" => {
                let bound = |key: &str, default: f64| {
                    node.get(key).and_then(Value::as_f64).unwrap_or(default)
                };
                let (min, max, step) = (bound("min", 0.0), bound("max", 100.0), bound("step", 1.0));
                let current = value
                    .or_else(|| node.get("value").cloned())
                    .and_then(|v| v.as_f64())
                    .unwrap_or(min);
                let current = if min < max {
                    current.clamp(min, max)
                } else {
                    current
                };
                for (key, n) in [
                    ("min", min),
                    ("max", max),
                    ("step", step),
                    ("value", current),
                ] {
                    node.insert(key.into(), n.into());
                }
            }
            "checkbox" | "toggle" => {
                if let Some(value) = value {
                    node.insert("checked".into(), value);
                }
            }
            "text_input" => {
                if let Some(value) = value {
                    node.insert("value".into(), value);
                }
            }
            _ => {
                let options: Vec<String> = items(node, "options")
                    .into_iter()
                    .flatten()
                    .filter_map(|o| Some(o.get("value")?.as_str()?.to_owned()))
                    .collect();
                let known = |v: &Value| v.as_str().is_some_and(|s| options.iter().any(|o| o == s));
                let selected = value.or_else(|| node.get("selected").cloned());
                let selected = if kind == "checklist" {
                    let mut seen = Vec::new();
                    for v in selected
                        .as_ref()
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        if known(v) && !seen.contains(v) {
                            seen.push(v.clone());
                        }
                    }
                    Value::Array(seen)
                } else {
                    selected.filter(known).unwrap_or(Value::Null)
                };
                node.insert("selected".into(), selected);
            }
        }
    }

    fn root(&mut self) -> Option<UiNode> {
        let view = self.spec.view.as_ref()?;
        let root = match view {
            Value::Array(_) => vstack(self.children(Some(view), 0, "n")),
            _ => self.node(view, 0, "n")?,
        };
        Some(match &self.spec.title {
            Some(title) => card(Some(self.interpolate(title, false).0), vec![root]),
            None => root,
        })
    }
}

impl Block {
    pub fn new(context: ChatInlineRenderContext) -> Self {
        Self::with_adapters(context, &[])
    }

    pub fn with_adapters(
        context: ChatInlineRenderContext,
        adapters: &[Box<dyn SpecAdapter>],
    ) -> Self {
        let parsed = context
            .validate()
            .and_then(|()| parse_spec(&context.block_body, context.streaming, adapters));
        let t = |ja: &str, en: &str| match context.language {
            ChatInlineLanguage::Ja => ja.to_owned(),
            ChatInlineLanguage::En => en.to_owned(),
        };
        let spec = match parsed {
            Ok(Parsed::Spec(spec)) => Ok(*spec),
            Ok(Parsed::UnsupportedVersion(version)) => Err(t(
                &format!("未対応の same-ui バージョンです: {version}"),
                &format!("Unsupported same-ui version: {version}"),
            )),
            Err(error) => Err(t(
                &format!("same-ui を解析できません: {error}"),
                &format!("Invalid same-ui block: {error}"),
            )),
        };
        let state = match &spec {
            Ok(spec) => BlockState::new(&spec.state, &spec.computed, &context.local_state),
            Err(_) => BlockState::default(),
        };
        Self {
            context,
            spec,
            state,
        }
    }

    pub fn state(&self) -> &BlockState {
        &self.state
    }

    /// Derived values evaluated since the previous call.
    pub fn take_recomputed(&mut self) -> Vec<String> {
        self.state.take_recomputed()
    }

    fn renderer<'a>(
        context: &ChatInlineRenderContext,
        spec: &'a Spec,
        state: &'a mut BlockState,
    ) -> Renderer<'a> {
        Renderer {
            spec,
            state,
            palette: SvgPalette::for_theme(context.theme),
            streaming: context.streaming,
            budget: Budget::default(),
            nodes: 0,
            overflow: false,
            diagnostics: Vec::new(),
        }
    }

    fn localized(&self, ja: &str, en: &str) -> String {
        match self.context.language {
            ChatInlineLanguage::Ja => ja.into(),
            ChatInlineLanguage::En => en.into(),
        }
    }

    fn fallback(&self, reason: String) -> Rendered {
        let title = match self.context.language {
            ChatInlineLanguage::Ja => "生成UIを表示できません",
            ChatInlineLanguage::En => "Can't display generated UI",
        };
        let body = &self.context.block_body;
        let mut end = body.len().min(MAX_FALLBACK_SOURCE);
        while !body.is_char_boundary(end) {
            end -= 1;
        }
        let ellipsis = if end < body.len() { "…" } else { "" };
        let children = vec![
            muted(reason.chars().take(300).collect::<String>()),
            text(format!("{}{ellipsis}", &body[..end])),
        ];
        Rendered {
            tree: DeclarativeUiTree::new(card(Some(title.into()), children)),
            diagnostics: vec![reason],
            fallback: true,
        }
    }

    pub fn render(&mut self) -> Rendered {
        let spec = match &self.spec {
            Ok(spec) => spec,
            Err(reason) => return self.fallback(reason.clone()),
        };
        let mut renderer = Self::renderer(&self.context, spec, &mut self.state);
        let root = renderer.root();
        let (overflow, diagnostics) = (renderer.overflow, renderer.diagnostics);
        let tree = match root {
            Some(root) => DeclarativeUiTree::new(root),
            None if self.context.streaming => DeclarativeUiTree::new(vstack(Vec::new())),
            None => {
                return self
                    .fallback(self.localized("表示できる内容がありません", "Nothing to display"))
            }
        };
        if overflow {
            return self.fallback(self.localized(
                "UI のリソース上限を超えています",
                "Block exceeds UI resource limits",
            ));
        }
        if let Err(error) = tree.validate() {
            return self.fallback(self.localized(
                &format!("UI の検証に失敗しました: {error}"),
                &format!("UI validation failed: {error}"),
            ));
        }
        Rendered {
            tree,
            diagnostics,
            fallback: false,
        }
    }

    /// Resolves `set:<key>` (control changes, value in `input`) and
    /// `do:<action>` (buttons and list items). Nothing happens while the block
    /// is still streaming. `submit` is only a proposal for the host to confirm.
    pub fn dispatch(&mut self, action_id: &str, input: &Value) -> Result<UiActionResponse> {
        let mut response = UiActionResponse::default();
        if self.context.streaming {
            return Ok(response);
        }
        let spec = self.spec.as_ref().map_err(|e| anyhow!(e.clone()))?;
        let before = self.state.values().clone();
        if let Some(key) = action_id.strip_prefix("set:") {
            let input = match input.as_f64() {
                Some(n) => expr::number(n)?,
                None => input.clone(),
            };
            self.state.set(key, input)?;
        } else if let Some(name) = action_id.strip_prefix("do:") {
            let builtin = json!({"type": name});
            let action = match spec.actions.get(name) {
                Some(action) => action,
                None if name == "reset" => &builtin,
                None => bail!("unknown action {name:?}"),
            };
            let kind = action
                .as_str()
                .or_else(|| action.get("type").and_then(Value::as_str))
                .ok_or_else(|| anyhow!("action {name:?} has no type"))?;
            let mut renderer = Self::renderer(&self.context, spec, &mut self.state);
            match kind {
                "reset" => {
                    renderer.state.reset();
                    response.reset = true;
                }
                "toggle" => {
                    let key = action
                        .get("key")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let current = renderer
                        .state
                        .get(key)
                        .and_then(Value::as_bool)
                        .ok_or_else(|| anyhow!("toggle needs a boolean state key"))?;
                    renderer.state.set(key, (!current).into())?;
                }
                "set_state" => {
                    let values = action
                        .get("values")
                        .and_then(Value::as_object)
                        .ok_or_else(|| anyhow!("set_state needs values"))?;
                    // All expressions read the state from before the action.
                    let updates: Vec<_> = values
                        .iter()
                        .map(|(k, v)| (k, renderer.resolve(v)))
                        .collect();
                    if !renderer.diagnostics.is_empty() || renderer.overflow {
                        bail!("action {name:?} could not be evaluated");
                    }
                    let mut next = renderer.state.clone();
                    for (key, value) in updates {
                        next.set(key, value)?;
                    }
                    *renderer.state = next;
                }
                "copy" | "draft_prompt" | "submit" => {
                    let template = action
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let (output, ok) = renderer.interpolate(template, false);
                    if !ok || output.is_empty() || output.len() > MAX_ACTION_TEXT {
                        bail!("action {name:?} has no usable text");
                    }
                    *match kind {
                        "copy" => &mut response.copy,
                        "draft_prompt" => &mut response.draft_prompt,
                        _ => &mut response.submit,
                    } = Some(output);
                }
                other => bail!("unsupported action type {other:?}"),
            }
        } else {
            bail!("unknown action {action_id:?}");
        }
        if !response.reset {
            let patch: Map<_, _> = self
                .state
                .values()
                .iter()
                .filter(|(k, v)| before.get(*k) != Some(v))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            response.state_patch = (!patch.is_empty()).then_some(patch);
        }
        response.tree = Some(self.render().tree);
        response.validate()?;
        Ok(response)
    }
}

/// Stateless rendering of one block.
pub fn render(context: ChatInlineRenderContext) -> Rendered {
    Block::new(context).render()
}

/// Stateless action handling; the host persists the returned state patch.
pub fn handle_action(action: ChatInlineActionContext, action_id: &str) -> Result<UiActionResponse> {
    Block::new(action.context).dispatch(action_id, &action.input)
}

fn chart_type(raw: &str) -> Option<&'static str> {
    Some(match raw.trim().to_ascii_lowercase().as_str() {
        "bar" => "bar",
        "line" => "line",
        "area" => "area",
        "pie" => "pie",
        "donut" | "doughnut" => "donut",
        "scatter" => "scatter",
        _ => return None,
    })
}

fn normalize_chart_type(node: &mut Map<String, Value>, shorthand: Option<&str>) {
    let alias = node.remove("type");
    let explicit = node.remove("chart_type").or(alias);
    if let Some(kind) = shorthand.or_else(|| explicit.as_ref()?.as_str().and_then(chart_type)) {
        node.insert("chart_type".into(), kind.into());
    }
}
