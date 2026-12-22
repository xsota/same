use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

pub const MAX_UI_NODES: usize = 512;
pub const MAX_UI_PAYLOAD_BYTES: usize = 65_536;
pub const MAX_UI_TREE_DEPTH: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiTone {
    #[default]
    Default,
    Muted,
    Accent,
    Success,
    Warning,
    Danger,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiTextSize {
    Xs,
    #[default]
    Sm,
    Base,
    Lg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiAlign {
    #[default]
    Start,
    Center,
    End,
    Between,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiButtonVariant {
    #[default]
    Outline,
    Primary,
    Ghost,
    Danger,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiSelectOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiListItem {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub badge: Option<String>,
    #[serde(default)]
    pub tone: UiTone,
    #[serde(default)]
    pub action_id: Option<String>,
    #[serde(default)]
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiSection {
    pub label: String,
    pub children: Vec<UiNode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiChartKind {
    Bar,
    Line,
    Area,
    Pie,
    Donut,
    Scatter,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiSeries {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chart_type: Option<UiChartKind>,
    pub label: String,
    pub values: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiDiagramNode {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiDiagramEdge {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiCanvasPrimitive {
    Line {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        tone: UiTone,
    },
    Rect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        tone: UiTone,
    },
    Circle {
        x: f64,
        y: f64,
        radius: f64,
        tone: UiTone,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiNumberControl {
    pub id: String,
    pub state_key: String,
    pub label: String,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub value: f64,
    #[serde(default)]
    pub action_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiChoiceControl {
    pub id: String,
    pub state_key: String,
    pub label: String,
    pub options: Vec<UiSelectOption>,
    #[serde(default)]
    pub action_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiNode {
    VStack {
        #[serde(default = "default_gap")]
        gap: u16,
        #[serde(default)]
        padding: u16,
        #[serde(default)]
        children: Vec<UiNode>,
    },
    HStack {
        #[serde(default = "default_gap")]
        gap: u16,
        #[serde(default)]
        padding: u16,
        #[serde(default)]
        align: UiAlign,
        #[serde(default)]
        wrap: bool,
        #[serde(default)]
        children: Vec<UiNode>,
    },
    Card {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        subtitle: Option<String>,
        #[serde(default)]
        children: Vec<UiNode>,
    },
    Scroll {
        #[serde(default)]
        max_height: Option<u16>,
        #[serde(default)]
        children: Vec<UiNode>,
    },
    Text {
        text: String,
        #[serde(default)]
        size: UiTextSize,
        #[serde(default)]
        tone: UiTone,
        #[serde(default)]
        bold: bool,
    },
    Badge {
        text: String,
        #[serde(default)]
        tone: UiTone,
    },
    Markdown {
        text: String,
    },
    KeyValue {
        key: String,
        value: String,
        #[serde(default)]
        tone: UiTone,
    },
    EmptyState {
        title: String,
        #[serde(default)]
        description: Option<String>,
    },
    Divider,
    Spacer,
    Button {
        id: String,
        label: String,
        action_id: String,
        #[serde(default)]
        variant: UiButtonVariant,
        #[serde(default)]
        disabled: bool,
    },
    TextInput {
        id: String,
        state_key: String,
        #[serde(default)]
        value: String,
        #[serde(default)]
        placeholder: Option<String>,
        #[serde(default)]
        submit_action_id: Option<String>,
    },
    Toggle {
        id: String,
        state_key: String,
        label: String,
        #[serde(default)]
        checked: bool,
        #[serde(default)]
        action_id: Option<String>,
    },
    Select {
        id: String,
        state_key: String,
        options: Vec<UiSelectOption>,
        #[serde(default)]
        selected: Option<String>,
        #[serde(default)]
        action_id: Option<String>,
    },
    Grid {
        columns: u16,
        children: Vec<UiNode>,
    },
    Accordion {
        sections: Vec<UiSection>,
    },
    Tabs {
        tabs: Vec<UiSection>,
    },
    Icon {
        name: String,
        label: String,
    },
    Metric {
        label: String,
        value: String,
    },
    Progress {
        label: String,
        value: f64,
    },
    Gauge {
        label: String,
        value: f64,
        min: f64,
        max: f64,
    },
    Chart {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chart_type: Option<UiChartKind>,
        labels: Vec<String>,
        series: Vec<UiSeries>,
    },
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    Timeline {
        items: Vec<UiListItem>,
    },
    Diagram {
        nodes: Vec<UiDiagramNode>,
        edges: Vec<UiDiagramEdge>,
    },
    Canvas {
        width: u16,
        height: u16,
        primitives: Vec<UiCanvasPrimitive>,
    },
    /// Untrusted source. The renderer must apply its SVG allowlist and
    /// complexity limits before parsing or painting, with no resource resolver.
    Svg {
        source: String,
        alt: String,
    },
    Slider {
        #[serde(flatten)]
        control: UiNumberControl,
    },
    NumberInput {
        #[serde(flatten)]
        control: UiNumberControl,
    },
    Checkbox {
        id: String,
        state_key: String,
        label: String,
        #[serde(default)]
        checked: bool,
        #[serde(default)]
        action_id: Option<String>,
    },
    Radio {
        #[serde(flatten)]
        control: UiChoiceControl,
        #[serde(default)]
        selected: Option<String>,
    },
    SegmentedControl {
        #[serde(flatten)]
        control: UiChoiceControl,
        #[serde(default)]
        selected: Option<String>,
    },
    Checklist {
        #[serde(flatten)]
        control: UiChoiceControl,
        #[serde(default)]
        selected: Vec<String>,
    },
    List {
        id: String,
        #[serde(default)]
        items: Vec<UiListItem>,
    },
}

fn default_gap() -> u16 {
    8
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeclarativeUiTree {
    #[serde(default = "default_tree_version")]
    pub version: u32,
    pub root: UiNode,
}

fn default_tree_version() -> u32 {
    1
}

impl DeclarativeUiTree {
    pub fn new(root: UiNode) -> Self {
        Self { version: 1, root }
    }

    pub fn from_json_str(raw: &str) -> Result<Self> {
        if raw.len() > MAX_UI_PAYLOAD_BYTES {
            bail!(
                "declarative UI payload exceeds limit ({} > {} bytes)",
                raw.len(),
                MAX_UI_PAYLOAD_BYTES
            );
        }
        let tree: Self = serde_json::from_str(raw)?;
        tree.validate_structure()?;
        Ok(tree)
    }

    pub fn validate(&self) -> Result<()> {
        self.validate_structure()?;
        if serde_json::to_vec(self)?.len() > MAX_UI_PAYLOAD_BYTES {
            bail!("declarative UI tree exceeds byte limit");
        }
        Ok(())
    }

    fn validate_structure(&self) -> Result<()> {
        if self.version != 1 {
            bail!("unsupported declarative UI tree version: {}", self.version);
        }
        let mut count = 0;
        validate_node(&self.root, 0, &mut count)
    }
}

fn validate_node(node: &UiNode, depth: usize, count: &mut usize) -> Result<()> {
    if depth > MAX_UI_TREE_DEPTH {
        bail!("declarative UI tree depth exceeds {MAX_UI_TREE_DEPTH}");
    }
    *count += 1;
    if *count > MAX_UI_NODES {
        bail!("declarative UI tree node count exceeds {MAX_UI_NODES}");
    }
    match node {
        UiNode::Grid { columns, .. } if !(1..=16).contains(columns) => {
            bail!("grid column count must be between 1 and 16")
        }
        UiNode::VStack { children, .. }
        | UiNode::HStack { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Grid { children, .. } => {
            for child in children {
                validate_node(child, depth + 1, count)?;
            }
        }
        UiNode::Accordion { sections } | UiNode::Tabs { tabs: sections } => {
            add_items(count, sections.len())?;
            for section in sections {
                for child in &section.children {
                    validate_node(child, depth + 1, count)?;
                }
            }
        }
        UiNode::List { items, .. } | UiNode::Timeline { items } => add_items(count, items.len())?,
        UiNode::Progress { value, .. } => validate_range(*value, 0.0, 1.0)?,
        UiNode::Gauge {
            value, min, max, ..
        } => validate_range(*value, *min, *max)?,
        UiNode::Slider { control } | UiNode::NumberInput { control } => {
            validate_range(control.value, control.min, control.max)?;
            if !control.step.is_finite() || control.step <= 0.0 {
                bail!("numeric control step must be positive and finite");
            }
        }
        UiNode::Chart { labels, series, .. } => {
            add_items(count, labels.len())?;
            add_items(count, series.len())?;
            for series in series {
                add_items(count, series.values.len())?;
                if labels.len() != series.values.len()
                    || series.values.iter().any(|v| !v.is_finite())
                {
                    bail!("chart series must have one finite value per label");
                }
            }
        }
        UiNode::Table { headers, rows } => {
            add_items(count, headers.len())?;
            add_items(count, rows.len())?;
            for row in rows {
                add_items(count, row.len())?;
                if row.len() != headers.len() {
                    bail!("table rows must have one cell per header");
                }
            }
        }
        UiNode::Diagram { nodes, edges } => {
            add_items(count, nodes.len())?;
            add_items(count, edges.len())?;
            let ids: std::collections::HashSet<_> = nodes.iter().map(|n| n.id.as_str()).collect();
            if ids.len() != nodes.len()
                || ids.contains("")
                || edges
                    .iter()
                    .any(|e| !ids.contains(e.from.as_str()) || !ids.contains(e.to.as_str()))
            {
                bail!("diagram edges must reference unique, nonempty node IDs");
            }
        }
        UiNode::Canvas {
            width,
            height,
            primitives,
        } => {
            if !(1..=2048).contains(width) || !(1..=2048).contains(height) {
                bail!("canvas dimensions must be between 1 and 2048");
            }
            add_items(count, primitives.len())?;
            for primitive in primitives {
                let (coords, dimensions) = match primitive {
                    UiCanvasPrimitive::Line { x1, y1, x2, y2, .. } => {
                        (vec![x1, y1, x2, y2], vec![])
                    }
                    UiCanvasPrimitive::Rect {
                        x,
                        y,
                        width,
                        height,
                        ..
                    } => (vec![x, y], vec![width, height]),
                    UiCanvasPrimitive::Circle { x, y, radius, .. } => (vec![x, y], vec![radius]),
                };
                if coords.into_iter().any(|v| !(-4096.0..=4096.0).contains(v))
                    || dimensions.into_iter().any(|v| !(0.0..=4096.0).contains(v))
                {
                    bail!("canvas primitive geometry exceeds limits");
                }
            }
        }
        UiNode::Radio { control, selected } | UiNode::SegmentedControl { control, selected } => {
            validate_choices(count, control, selected.iter().map(String::as_str))?;
        }
        UiNode::Checklist { control, selected } => {
            add_items(count, selected.len())?;
            validate_choices(count, control, selected.iter().map(String::as_str))?;
        }
        UiNode::Svg { source, .. } if source.len() > 32 * 1024 => bail!("SVG exceeds byte limit"),
        _ => {}
    }
    Ok(())
}

fn add_items(count: &mut usize, items: usize) -> Result<()> {
    if items > MAX_UI_NODES - *count {
        bail!("declarative UI tree item count exceeds {MAX_UI_NODES}");
    }
    *count += items;
    Ok(())
}

fn validate_range(value: f64, min: f64, max: f64) -> Result<()> {
    if !min.is_finite() || !max.is_finite() || min >= max || !(min..=max).contains(&value) {
        bail!("invalid numeric UI range or value");
    }
    Ok(())
}

fn validate_choices<'a>(
    count: &mut usize,
    control: &UiChoiceControl,
    selected: impl Iterator<Item = &'a str>,
) -> Result<()> {
    add_items(count, control.options.len())?;
    let values: std::collections::HashSet<_> = control
        .options
        .iter()
        .map(|option| option.value.as_str())
        .collect();
    if values.len() != control.options.len() || values.contains("") {
        bail!("choice values must be unique and nonempty");
    }
    let mut seen = std::collections::HashSet::new();
    for value in selected {
        if !values.contains(value) || !seen.insert(value) {
            bail!("invalid selected choice");
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UiActionResponse {
    #[serde(default)]
    pub tree: Option<DeclarativeUiTree>,
    #[serde(default)]
    pub notify: Option<String>,
    #[serde(default)]
    pub open_view: Option<String>,
    #[serde(default)]
    pub close_view: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_prompt: Option<String>,
    /// A proposed prompt. Hosts must obtain explicit user confirmation before sending it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submit: Option<String>,
    /// Shallow update of the current block state. Null values remove keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_patch: Option<serde_json::Map<String, serde_json::Value>>,
    /// Clear the local state before applying any patch.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reset: bool,
}

impl UiActionResponse {
    pub fn from_json_str(raw: &str) -> Result<Self> {
        if raw.len() > MAX_UI_PAYLOAD_BYTES {
            bail!(
                "UI action response exceeds limit ({} > {} bytes)",
                raw.len(),
                MAX_UI_PAYLOAD_BYTES
            );
        }
        if raw.trim().is_empty() {
            return Ok(Self::default());
        }
        let resp: Self = serde_json::from_str(raw)?;
        resp.validate_structure()?;
        Ok(resp)
    }

    pub fn validate(&self) -> Result<()> {
        self.validate_structure()?;
        if serde_json::to_vec(self)?.len() > MAX_UI_PAYLOAD_BYTES {
            bail!("UI action response exceeds byte limit");
        }
        Ok(())
    }

    fn validate_structure(&self) -> Result<()> {
        if let Some(tree) = &self.tree {
            tree.validate_structure()?;
        }
        if let Some(patch) = &self.state_patch {
            if serde_json::to_vec(patch)?.len() > crate::MAX_CHAT_INLINE_STATE_BYTES {
                bail!("chat inline state patch exceeds byte limit");
            }
        }
        Ok(())
    }
}

// Ergonomic constructors for SDK and tests.
pub fn vstack(children: Vec<UiNode>) -> UiNode {
    UiNode::VStack {
        gap: 8,
        padding: 0,
        children,
    }
}

pub fn hstack(children: Vec<UiNode>) -> UiNode {
    UiNode::HStack {
        gap: 8,
        padding: 0,
        align: UiAlign::Center,
        wrap: false,
        children,
    }
}

pub fn card(title: Option<String>, children: Vec<UiNode>) -> UiNode {
    UiNode::Card {
        title,
        subtitle: None,
        children,
    }
}

pub fn text(content: impl Into<String>) -> UiNode {
    UiNode::Text {
        text: content.into(),
        size: UiTextSize::Sm,
        tone: UiTone::Default,
        bold: false,
    }
}

pub fn heading(content: impl Into<String>) -> UiNode {
    UiNode::Text {
        text: content.into(),
        size: UiTextSize::Base,
        tone: UiTone::Default,
        bold: true,
    }
}

pub fn muted(content: impl Into<String>) -> UiNode {
    UiNode::Text {
        text: content.into(),
        size: UiTextSize::Xs,
        tone: UiTone::Muted,
        bold: false,
    }
}

pub fn badge(content: impl Into<String>, tone: UiTone) -> UiNode {
    UiNode::Badge {
        text: content.into(),
        tone,
    }
}

pub fn button(
    id: impl Into<String>,
    label: impl Into<String>,
    action_id: impl Into<String>,
    variant: UiButtonVariant,
) -> UiNode {
    UiNode::Button {
        id: id.into(),
        label: label.into(),
        action_id: action_id.into(),
        variant,
        disabled: false,
    }
}

pub fn text_input(
    id: impl Into<String>,
    state_key: impl Into<String>,
    value: impl Into<String>,
    placeholder: Option<String>,
    submit_action_id: Option<String>,
) -> UiNode {
    UiNode::TextInput {
        id: id.into(),
        state_key: state_key.into(),
        value: value.into(),
        placeholder,
        submit_action_id,
    }
}

pub fn toggle(
    id: impl Into<String>,
    state_key: impl Into<String>,
    label: impl Into<String>,
    checked: bool,
    action_id: Option<String>,
) -> UiNode {
    UiNode::Toggle {
        id: id.into(),
        state_key: state_key.into(),
        label: label.into(),
        checked,
        action_id,
    }
}

pub fn select(
    id: impl Into<String>,
    state_key: impl Into<String>,
    options: Vec<UiSelectOption>,
    selected: Option<String>,
    action_id: Option<String>,
) -> UiNode {
    UiNode::Select {
        id: id.into(),
        state_key: state_key.into(),
        options,
        selected,
        action_id,
    }
}

pub fn key_value(key: impl Into<String>, value: impl Into<String>, tone: UiTone) -> UiNode {
    UiNode::KeyValue {
        key: key.into(),
        value: value.into(),
        tone,
    }
}

pub fn markdown(content: impl Into<String>) -> UiNode {
    UiNode::Markdown {
        text: content.into(),
    }
}

pub fn empty_state(title: impl Into<String>, description: Option<String>) -> UiNode {
    UiNode::EmptyState {
        title: title.into(),
        description,
    }
}

pub fn list(id: impl Into<String>, items: Vec<UiListItem>) -> UiNode {
    UiNode::List {
        id: id.into(),
        items,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_json_and_inline_extensions() -> Result<()> {
        let legacy = UiActionResponse::from_json_str(
            r#"{"tree":{"root":{"kind":"text","text":"old"}},"close_view":false}"#,
        )?;
        assert_eq!(legacy.tree.unwrap().version, 1);
        assert_eq!(legacy.copy, None);

        let inline = UiActionResponse::from_json_str(
            r#"{"tree":{"root":{"kind":"tabs","tabs":[{"label":"Inputs","children":[
                {"kind":"slider","id":"speed","state_key":"speed","label":"Speed","min":0,"max":10,"value":2,"step":1}
            ]}]}},"copy":"value","submit":"proposed","state_patch":{"speed":2},"reset":true}"#,
        )?;
        let serialized = serde_json::to_string(&inline)?;
        assert_eq!(UiActionResponse::from_json_str(&serialized)?, inline);
        Ok(())
    }

    #[test]
    fn nested_sections_and_leaf_data_consume_resource_budget() {
        let root = UiNode::Tabs {
            tabs: vec![UiSection {
                label: "Many".into(),
                children: vec![UiNode::Spacer; MAX_UI_NODES],
            }],
        };
        assert!(DeclarativeUiTree::new(root).validate().is_err());
        let root = UiNode::Chart {
            chart_type: None,
            labels: vec!["label".into(); MAX_UI_NODES],
            series: vec![],
        };
        assert!(DeclarativeUiTree::new(root).validate().is_err());
        assert!(
            DeclarativeUiTree::new(text("x".repeat(MAX_UI_PAYLOAD_BYTES)))
                .validate()
                .is_err()
        );
    }
}
