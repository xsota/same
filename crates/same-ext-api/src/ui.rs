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
        tree.validate()?;
        Ok(tree)
    }

    pub fn validate(&self) -> Result<()> {
        if self.version != 1 {
            bail!("unsupported declarative UI tree version: {}", self.version);
        }
        let mut count = 0usize;
        validate_node(&self.root, 0, &mut count)?;
        Ok(())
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
        UiNode::VStack { children, .. }
        | UiNode::HStack { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Scroll { children, .. } => {
            for child in children {
                validate_node(child, depth + 1, count)?;
            }
        }
        UiNode::List { items, .. } => {
            *count += items.len();
            if *count > MAX_UI_NODES {
                bail!("declarative UI tree node count exceeds {MAX_UI_NODES}");
            }
        }
        _ => {}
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
        if let Some(tree) = &resp.tree {
            tree.validate()?;
        }
        Ok(resp)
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
