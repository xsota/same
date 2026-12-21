use crate::events::EventTopic;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionRuntimeStatus {
    Disabled,
    Enabled,
    Faulted,
}

impl ExtensionRuntimeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Enabled => "enabled",
            Self::Faulted => "faulted",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "enabled" => Self::Enabled,
            "faulted" => Self::Faulted,
            _ => Self::Disabled,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityKey {
    Ui,
    Storage,
    Events,
    McpTools,
    SessionMetadata,
    Notifications,
    Settings,
}

impl CapabilityKey {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ui => "ui",
            Self::Storage => "storage",
            Self::Events => "events",
            Self::McpTools => "mcp_tools",
            Self::SessionMetadata => "session_metadata",
            Self::Notifications => "notifications",
            Self::Settings => "settings",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ui" => Some(Self::Ui),
            "storage" => Some(Self::Storage),
            "events" => Some(Self::Events),
            "mcp_tools" => Some(Self::McpTools),
            "session_metadata" => Some(Self::SessionMetadata),
            "notifications" => Some(Self::Notifications),
            "settings" => Some(Self::Settings),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityRequest {
    pub key: CapabilityKey,
    pub scope: String,
    pub label_ja: String,
    pub label_en: String,
    pub description_ja: String,
    pub description_en: String,
}

impl CapabilityRequest {
    pub fn simple(key: CapabilityKey) -> Self {
        let (label_ja, label_en, description_ja, description_en) = match key {
            CapabilityKey::Ui => (
                "UI の追加",
                "UI Extensions",
                "メインビュー、サイドバー、パネル、コマンドパレットへの UI 追加",
                "Contribute views, sidebar items, panels, and command palette entries",
            ),
            CapabilityKey::Storage => (
                "専用ストレージ",
                "Extension Storage",
                "拡張機能専用の分離された Key-Value データの読み書き",
                "Read and write isolated key-value data scoped to this extension",
            ),
            CapabilityKey::Events => (
                "イベント購読",
                "Event Subscriptions",
                "Kernel からサニタイズされた状態変化イベントを受信",
                "Receive sanitized lifecycle and tool-completion events from Kernel",
            ),
            CapabilityKey::McpTools => (
                "MCP ツールの提供",
                "MCP Tools",
                "AI エージェントが利用できる独自 MCP ツールを登録",
                "Expose custom MCP tools to AI agents via SAME MCP Gateway",
            ),
            CapabilityKey::SessionMetadata => (
                "セッションメタデータ参照",
                "Session Metadata",
                "セッションの ID・タイトル・ステータス参照（会話本文は不可）",
                "Read session IDs, titles, and statuses (never conversation messages)",
            ),
            CapabilityKey::Notifications => (
                "通知・Inbox 登録",
                "Notifications & Inbox",
                "通知の表示および Global Inbox への項目追加",
                "Show notifications and register items in the Global Inbox",
            ),
            CapabilityKey::Settings => (
                "拡張設定管理",
                "Extension Settings",
                "この拡張機能専用の設定値の読み書き",
                "Read and write settings scoped to this extension",
            ),
        };
        Self {
            key,
            scope: String::new(),
            label_ja: label_ja.to_string(),
            label_en: label_en.to_string(),
            description_ja: description_ja.to_string(),
            description_en: description_en.to_string(),
        }
    }

    pub fn event_topic(topic: EventTopic) -> Self {
        Self {
            key: CapabilityKey::Events,
            scope: topic.as_str().to_string(),
            label_ja: format!("イベント購読 ({})", topic.as_str()),
            label_en: format!("Event: {}", topic.as_str()),
            description_ja: format!(
                "サニタイズ済みイベント「{}」の購読を許可します",
                topic.as_str()
            ),
            description_en: format!("Subscribe to sanitized '{}' events", topic.as_str()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityGrant {
    pub capability: String,
    pub scope: String,
    pub granted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionLogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

impl ExtensionLogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.to_ascii_lowercase().as_str() {
            "debug" => Self::Debug,
            "warn" | "warning" => Self::Warn,
            "error" => Self::Error,
            _ => Self::Info,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionLogEntry {
    pub id: i64,
    pub extension_id: String,
    pub level: ExtensionLogLevel,
    pub message: String,
    pub created_at: String,
}
