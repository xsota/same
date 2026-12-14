use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestStatus {
    /// Clarifying objective, constraints, and success criteria with the Party Leader.
    Clarifying,
    /// Drafting execution plan and party roster.
    Planning,
    /// Execution plan proposed and awaiting explicit user approval.
    AwaitingApproval,
    /// Execution plan approved by user and ready to start (Phase 3 target state).
    Approved,
    /// Active multi-agent execution (Phase 4/5).
    Running,
    /// Party Leader reported completion; awaiting explicit user Quest Clear (Phase 6).
    AwaitingCompletion,
    /// Legacy active status preserved for backward compatibility with pre-Phase 3 quests.
    Active,
    Paused,
    Completed,
    Archived,
}

impl QuestStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Clarifying => "clarifying",
            Self::Planning => "planning",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Approved => "approved",
            Self::Running => "running",
            Self::AwaitingCompletion => "awaiting_completion",
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Archived => "archived",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "clarifying" => Self::Clarifying,
            "planning" => Self::Planning,
            "awaiting_approval" => Self::AwaitingApproval,
            "approved" => Self::Approved,
            "running" => Self::Running,
            "awaiting_completion" => Self::AwaitingCompletion,
            "paused" => Self::Paused,
            "completed" => Self::Completed,
            "archived" => Self::Archived,
            _ => Self::Active,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Quest {
    pub id: String,
    pub project_id: String,
    pub title: String,
    /// Clarified objective / goal.
    pub goal: String,
    pub instructions: String,
    /// Original natural-language request from the user.
    #[serde(default)]
    pub initial_request: String,
    #[serde(default)]
    pub background: String,
    #[serde(default)]
    pub success_criteria: Vec<String>,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub context_summary: String,
    #[serde(default)]
    pub context_sources: Vec<String>,
    /// Current authorized Party Leader session ID (independent of provider/model).
    #[serde(default)]
    pub leader_session_id: Option<String>,
    /// Immutable approved plan ID in `quest_plans` (cleared if objective/criteria/constraints change).
    #[serde(default)]
    pub approved_plan_id: Option<String>,
    /// Parent quest ID when this quest was created via selective inheritance.
    #[serde(default)]
    pub parent_quest_id: Option<String>,
    /// Inherited categories carried over from `parent_quest_id`.
    #[serde(default)]
    pub inherited_fields: Vec<String>,
    pub status: QuestStatus,
    pub pinned: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}
