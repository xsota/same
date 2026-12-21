use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum EventTopic {
    #[serde(rename = "session.started")]
    SessionStarted,
    #[serde(rename = "session.finished")]
    SessionFinished,
    #[serde(rename = "agent.state_changed")]
    AgentStateChanged,
    #[serde(rename = "tool.completed")]
    ToolCompleted,
    #[serde(rename = "project.switched")]
    ProjectSwitched,
    #[serde(rename = "extension.state_changed")]
    ExtensionStateChanged,
}

impl EventTopic {
    pub const ALL: [EventTopic; 6] = [
        Self::SessionStarted,
        Self::SessionFinished,
        Self::AgentStateChanged,
        Self::ToolCompleted,
        Self::ProjectSwitched,
        Self::ExtensionStateChanged,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionStarted => "session.started",
            Self::SessionFinished => "session.finished",
            Self::AgentStateChanged => "agent.state_changed",
            Self::ToolCompleted => "tool.completed",
            Self::ProjectSwitched => "project.switched",
            Self::ExtensionStateChanged => "extension.state_changed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "session.started" => Some(Self::SessionStarted),
            "session.finished" => Some(Self::SessionFinished),
            "agent.state_changed" => Some(Self::AgentStateChanged),
            "tool.completed" => Some(Self::ToolCompleted),
            "project.switched" => Some(Self::ProjectSwitched),
            "extension.state_changed" => Some(Self::ExtensionStateChanged),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionOutcome {
    Completed,
    Cancelled,
    Failed,
}

/// Sanitized public event delivered to sandboxed extensions through the Event Gateway.
/// Never carries conversation text, thinking chunks, raw tool arguments/output, or credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PublicExtensionEvent {
    SessionStarted {
        session_id: String,
        project_id: Option<String>,
        provider_id: String,
        timestamp: String,
    },
    SessionFinished {
        session_id: String,
        outcome: SessionOutcome,
        stop_reason: Option<String>,
        timestamp: String,
    },
    AgentStateChanged {
        session_id: String,
        status: String,
        timestamp: String,
    },
    ToolCompleted {
        session_id: String,
        tool_name: String,
        status: String,
        timestamp: String,
    },
    ProjectSwitched {
        project_id: String,
        timestamp: String,
    },
    ExtensionStateChanged {
        extension_id: String,
        enabled: bool,
        timestamp: String,
    },
}

impl PublicExtensionEvent {
    pub fn topic(&self) -> EventTopic {
        match self {
            Self::SessionStarted { .. } => EventTopic::SessionStarted,
            Self::SessionFinished { .. } => EventTopic::SessionFinished,
            Self::AgentStateChanged { .. } => EventTopic::AgentStateChanged,
            Self::ToolCompleted { .. } => EventTopic::ToolCompleted,
            Self::ProjectSwitched { .. } => EventTopic::ProjectSwitched,
            Self::ExtensionStateChanged { .. } => EventTopic::ExtensionStateChanged,
        }
    }

    pub fn requires_session_metadata(&self) -> bool {
        matches!(
            self,
            Self::SessionStarted { .. }
                | Self::SessionFinished { .. }
                | Self::AgentStateChanged { .. }
                | Self::ToolCompleted { .. }
        )
    }
}
