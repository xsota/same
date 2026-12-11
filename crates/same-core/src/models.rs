use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub description: String,
    pub workdir: String,
    pub instructions: String,
    pub pinned: bool,
    pub archived: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// The built-in "No project" project: sessions that belong to no folder
    /// run in a SAME-managed scratch directory. It cannot be deleted.
    #[serde(default)]
    pub scratch: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Idle,
    Running,
    WaitingForApproval,
    WaitingForUserInput,
    WaitingForSubagent,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl SessionStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::WaitingForApproval => "waiting_for_approval",
            Self::WaitingForUserInput => "waiting_for_user_input",
            Self::WaitingForSubagent => "waiting_for_subagent",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "running" => Self::Running,
            "waiting_for_approval" => Self::WaitingForApproval,
            "waiting_for_user_input" => Self::WaitingForUserInput,
            "waiting_for_subagent" => Self::WaitingForSubagent,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            "interrupted" => Self::Interrupted,
            _ => Self::Idle,
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Running
                | Self::WaitingForApproval
                | Self::WaitingForUserInput
                | Self::WaitingForSubagent
        )
    }
}

/// How much an agent may do without asking, chosen per session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    /// Read and plan only; the agent proposes a plan to approve.
    Plan,
    /// Ask before edits and commands (each agent's own default).
    #[default]
    Ask,
    /// Edits in the workspace go through; other actions still ask.
    AcceptEdits,
    /// Nothing asks, and sandboxes are off.
    FullAccess,
}

impl ApprovalMode {
    pub const ALL: [ApprovalMode; 4] = [
        ApprovalMode::Plan,
        ApprovalMode::Ask,
        ApprovalMode::AcceptEdits,
        ApprovalMode::FullAccess,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Ask => "ask",
            Self::AcceptEdits => "accept_edits",
            Self::FullAccess => "full_access",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.as_str() == s)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub project_id: String,
    pub quest_id: Option<String>,
    pub title: String,
    pub provider_id: String,
    pub model: Option<String>,
    /// Reasoning effort (e.g. "high"); `None` leaves it to the agent.
    pub effort: Option<String>,
    /// `None` uses the configured default.
    #[serde(default)]
    pub approval_mode: Option<ApprovalMode>,
    /// Pending or per-session handoff strategy persisted across restarts.
    #[serde(default)]
    pub handoff_mode: Option<HandoffMode>,
    /// Message ID boundary set by an explicit Fresh handoff; messages up to
    /// and including this ID are never sent in subsequent handoffs or fallbacks.
    #[serde(default)]
    pub handoff_cutoff_message_id: Option<String>,
    pub external_session_id: Option<String>,
    pub status: SessionStatus,
    pub pinned: bool,
    pub archived: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    User,
    Assistant,
    System,
}

impl MessageRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::System => "system",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "user" => Self::User,
            "system" => Self::System,
            _ => Self::Assistant,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
    Denied,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallRecord {
    pub id: String,
    pub title: String,
    pub kind: Option<String>,
    pub status: ToolCallStatus,
    pub input: Option<String>,
    pub output: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub session_id: String,
    pub role: MessageRole,
    pub content: String,
    pub thinking: Option<String>,
    pub tool_calls: Vec<ToolCallRecord>,
    pub provider_id: Option<String>,
    pub model: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Acp,
    ClaudeCli,
    CodexCli,
}

impl ProviderKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Acp => "ACP",
            Self::ClaudeCli => "Claude CLI",
            Self::CodexCli => "Codex CLI",
        }
    }
}

/// Execution environment scope for provider connection settings.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ProviderEnvScope {
    #[default]
    Host,
    Wsl,
}

impl ProviderEnvScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Wsl => "wsl",
        }
    }
}

/// Optional per-environment overrides for a provider's connection settings
/// (currently used for WSL on Windows).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProviderEnvOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<String, String>>,
}

impl ProviderEnvOverride {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.command.is_none()
            && self.args.is_none()
            && self.env.is_none()
    }
}

fn provider_wsl_is_empty(wsl: &Option<ProviderEnvOverride>) -> bool {
    wsl.as_ref().is_none_or(ProviderEnvOverride::is_empty)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "provider_wsl_is_empty")]
    pub wsl: Option<ProviderEnvOverride>,
    #[serde(default)]
    pub default_model: Option<String>,
    /// Reasoning effort used when a session leaves it on "Default".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub description: String,
}

impl ProviderConfig {
    fn builtin_default_unix_command(id: &str) -> Option<&'static str> {
        match id {
            "opencode" => Some("opencode"),
            "claude" => Some("claude"),
            "codex" => Some("codex"),
            "antigravity" => Some("agy"),
            "grok" => Some("grok"),
            _ => None,
        }
    }

    fn looks_like_windows_host_path(cmd: &str) -> bool {
        let trimmed = cmd.trim();
        let b = trimmed.as_bytes();
        let drive_path = b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'\\' | b'/');
        let unc_path = trimmed.starts_with(r"\\");
        drive_path || unc_path
    }

    fn fallback_wsl_command(&self) -> String {
        if Self::looks_like_windows_host_path(&self.command) {
            Self::builtin_default_unix_command(&self.id)
                .map(str::to_string)
                .unwrap_or_else(|| self.command.clone())
        } else {
            self.command.clone()
        }
    }

    /// Returns a view of this provider resolved for `scope`.
    pub fn for_scope(&self, scope: ProviderEnvScope) -> ProviderConfig {
        match scope {
            ProviderEnvScope::Host => self.clone(),
            ProviderEnvScope::Wsl => {
                let wsl = self.wsl.as_ref();
                let enabled = wsl.and_then(|w| w.enabled).unwrap_or(self.enabled);
                let command = wsl
                    .and_then(|w| w.command.clone())
                    .unwrap_or_else(|| self.fallback_wsl_command());
                let args = wsl
                    .and_then(|w| w.args.clone())
                    .unwrap_or_else(|| self.args.clone());
                let env = wsl
                    .and_then(|w| w.env.clone())
                    .unwrap_or_else(|| self.env.clone());
                ProviderConfig {
                    id: self.id.clone(),
                    name: self.name.clone(),
                    kind: self.kind,
                    enabled,
                    command: command.clone(),
                    args: args.clone(),
                    env: env.clone(),
                    wsl: Some(ProviderEnvOverride {
                        enabled: Some(enabled),
                        command: Some(command),
                        args: Some(args),
                        env: Some(env),
                    }),
                    default_model: self.default_model.clone(),
                    default_effort: self.default_effort.clone(),
                    models: self.models.clone(),
                    description: self.description.clone(),
                }
            }
        }
    }

    /// Whether this provider is enabled in Host or (when `has_wsl`) WSL.
    pub fn is_enabled_in_any_scope(&self, has_wsl: bool) -> bool {
        self.enabled || (has_wsl && self.for_scope(ProviderEnvScope::Wsl).enabled)
    }

    /// Updates `enabled` only for `scope`, pinning WSL's prior value if needed.
    pub fn set_enabled_for_scope(&mut self, scope: ProviderEnvScope, enabled: bool, has_wsl: bool) {
        match scope {
            ProviderEnvScope::Host => {
                if has_wsl {
                    let wsl = self.wsl.get_or_insert_with(Default::default);
                    wsl.enabled.get_or_insert(self.enabled);
                }
                self.enabled = enabled;
            }
            ProviderEnvScope::Wsl => {
                self.wsl.get_or_insert_with(Default::default).enabled = Some(enabled);
            }
        }
    }

    /// Updates `command` only for `scope`, pinning WSL's prior value if needed.
    pub fn set_command_for_scope(
        &mut self,
        scope: ProviderEnvScope,
        command: String,
        has_wsl: bool,
    ) {
        match scope {
            ProviderEnvScope::Host => {
                if has_wsl {
                    let prev_wsl = self.fallback_wsl_command();
                    let wsl = self.wsl.get_or_insert_with(Default::default);
                    wsl.command.get_or_insert(prev_wsl);
                }
                self.command = command;
            }
            ProviderEnvScope::Wsl => {
                self.wsl.get_or_insert_with(Default::default).command = Some(command);
            }
        }
    }

    /// Updates `command`, `args`, and `env` only for `scope`.
    pub fn set_connection_for_scope(
        &mut self,
        scope: ProviderEnvScope,
        command: Option<String>,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        has_wsl: bool,
    ) {
        let command = command.filter(|c| !c.is_empty());
        match scope {
            ProviderEnvScope::Host => {
                if has_wsl {
                    let prev_wsl_cmd = self.fallback_wsl_command();
                    let wsl = self.wsl.get_or_insert_with(Default::default);
                    if command.is_some() {
                        wsl.command.get_or_insert(prev_wsl_cmd);
                    }
                    wsl.args.get_or_insert_with(|| self.args.clone());
                    wsl.env.get_or_insert_with(|| self.env.clone());
                }
                if let Some(cmd) = command {
                    self.command = cmd;
                }
                self.args = args;
                self.env = env;
            }
            ProviderEnvScope::Wsl => {
                let fallback_cmd = self.fallback_wsl_command();
                let wsl = self.wsl.get_or_insert_with(Default::default);
                if let Some(cmd) = command {
                    wsl.command = Some(cmd);
                } else if wsl.command.is_none() {
                    wsl.command = Some(fallback_cmd);
                }
                wsl.args = Some(args);
                wsl.env = Some(env);
            }
        }
    }

    /// Creates a new custom ACP provider enabled in `scope` (and disabled in the
    /// opposite scope when `has_wsl` is true).
    #[allow(clippy::too_many_arguments)]
    pub fn new_custom_acp_for_scope(
        id: String,
        name: String,
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        description: String,
        scope: ProviderEnvScope,
        has_wsl: bool,
    ) -> Self {
        if !has_wsl {
            return Self {
                id,
                name,
                kind: ProviderKind::Acp,
                enabled: true,
                command,
                args,
                env,
                wsl: None,
                default_model: None,
                default_effort: None,
                models: vec![],
                description,
            };
        }
        let host_enabled = scope == ProviderEnvScope::Host;
        let wsl_enabled = scope == ProviderEnvScope::Wsl;
        Self {
            id,
            name,
            kind: ProviderKind::Acp,
            enabled: host_enabled,
            command: command.clone(),
            args: args.clone(),
            env: env.clone(),
            wsl: Some(ProviderEnvOverride {
                enabled: Some(wsl_enabled),
                command: Some(command),
                args: Some(args),
                env: Some(env),
            }),
            default_model: None,
            default_effort: None,
            models: vec![],
            description,
        }
    }
}

/// Formats environment variable pairs into a single-line `KEY=VALUE` string.
pub fn format_env_pairs(env: &BTreeMap<String, String>) -> String {
    env.iter()
        .map(|(k, v)| {
            let needs_quotes = v.is_empty()
                || v.chars()
                    .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\'));
            if !needs_quotes {
                format!("{k}={v}")
            } else {
                let escaped = v.replace('\\', r"\\").replace('"', r#"\""#);
                format!("{k}=\"{escaped}\"")
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parses `KEY=VALUE` pairs separated by whitespace or newlines, supporting
/// single- and double-quoted values.
pub fn parse_env_pairs(input: &str) -> BTreeMap<String, String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        match quote {
            Some('"') => {
                if c == '"' {
                    quote = None;
                } else if c == '\\' {
                    if let Some(&next) = chars.peek() {
                        if matches!(next, '"' | '\\') {
                            current.push(chars.next().unwrap());
                        } else {
                            current.push(c);
                        }
                    } else {
                        current.push(c);
                    }
                } else {
                    current.push(c);
                }
            }
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    current.push(c);
                }
            }
            Some(_) => unreachable!(),
            None => {
                if c.is_whitespace() {
                    if has_token {
                        tokens.push(std::mem::take(&mut current));
                        has_token = false;
                    }
                } else if c == '"' || c == '\'' {
                    quote = Some(c);
                    has_token = true;
                } else {
                    current.push(c);
                    has_token = true;
                }
            }
        }
    }
    if has_token {
        tokens.push(current);
    }

    let mut env = BTreeMap::new();
    for tok in tokens {
        if let Some((k, v)) = tok.split_once('=') {
            let key = k.trim();
            if !key.is_empty() {
                env.insert(key.to_string(), v.to_string());
            }
        }
    }
    env
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProviderCapabilities {
    pub supports_acp: bool,
    pub supports_streaming: bool,
    pub supports_thinking: bool,
    pub supports_tool_calls: bool,
    pub supports_permissions: bool,
    pub supports_cancel: bool,
    pub supports_session_resume: bool,
    pub supports_model_select: bool,
    pub supports_slash_commands: bool,
    #[serde(default)]
    pub supports_read_only: bool,
    #[serde(default)]
    pub supports_mcp: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionOption {
    pub id: String,
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionRequest {
    pub request_id: String,
    pub session_id: String,
    pub tool_call_id: Option<String>,
    pub title: String,
    pub description: String,
    pub options: Vec<PermissionOption>,
    /// Requires a human decision even when a Quest Leader can triage tool requests.
    #[serde(default)]
    pub requires_user_confirmation: bool,
    /// A unified diff of the change, when the tool edits files.
    #[serde(default)]
    pub diff: Option<String>,
}

/// An agent asking the user questions (Claude Code's AskUserQuestion, Codex
/// `request_user_input`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserInputRequest {
    pub request_id: String,
    pub session_id: String,
    pub questions: Vec<UserQuestion>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserQuestion {
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<UserQuestionOption>,
    pub multi_select: bool,
    /// A free-text answer is accepted besides the options.
    pub allow_other: bool,
    /// The free-text answer should be masked.
    #[serde(default)]
    pub secret: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserQuestionOption {
    pub label: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlashCommandInfo {
    pub name: String,
    pub description: String,
    /// What the command takes after its name (e.g. "[instructions]").
    #[serde(default)]
    pub argument_hint: Option<String>,
}

/// A model an agent reported it can use (e.g. from an ACP session).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Reasoning effort levels this model accepts (e.g. "low", "high");
    /// empty when the agent reports none.
    #[serde(default)]
    pub efforts: Vec<String>,
    /// The effort the agent uses for this model when none is chosen.
    #[serde(default)]
    pub default_effort: Option<String>,
}

/// Which limit a [`QuotaWindow`] reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum QuotaWindowKind {
    /// A rolling limit over the given number of minutes (e.g. 300 = 5 hours,
    /// 10080 = 7 days).
    Rolling { minutes: u32 },
    /// A rolling limit that applies to one model family only (e.g. "Opus").
    Model { minutes: u32, model: String },
}

/// One usage limit of a provider's plan, as the provider reported it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaWindow {
    pub kind: QuotaWindowKind,
    /// Share of the limit already used, 0–100.
    pub used_percent: f64,
    /// When the window resets, if the provider said.
    pub resets_at: Option<DateTime<Utc>>,
}

/// A provider's usage and limits at one point in time. Only what the
/// provider reported; nothing is estimated.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaSnapshot {
    /// The plan of the logged-in account (e.g. "pro", "plus").
    pub plan: Option<String>,
    pub windows: Vec<QuotaWindow>,
    pub fetched_at: DateTime<Utc>,
}

/// Outcome of asking a provider for its quota.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum QuotaReport {
    Available(QuotaSnapshot),
    /// The provider cannot report its quota here (e.g. an ACP agent, API-key
    /// auth, or a CLI too old to answer). The text says why.
    Unavailable(String),
}

/// Token counts, split as the providers bill them. `output` includes
/// reasoning / thinking tokens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenCounts {
    /// Input tokens not read from the prompt cache.
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl TokenCounts {
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }

    pub fn add(&mut self, other: &TokenCounts) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
    }

    pub fn saturating_sub(&self, other: &TokenCounts) -> TokenCounts {
        TokenCounts {
            input: self.input.saturating_sub(other.input),
            output: self.output.saturating_sub(other.output),
            cache_read: self.cache_read.saturating_sub(other.cache_read),
            cache_write: self.cache_write.saturating_sub(other.cache_write),
        }
    }

    pub fn is_zero(&self) -> bool {
        self.total() == 0
    }
}

/// Tokens a provider used over the last days, from its local history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TokenStats {
    /// Every day of the period (local dates), oldest first.
    pub days: Vec<(chrono::NaiveDate, TokenCounts)>,
    /// Per model, most used first.
    pub models: Vec<(String, TokenCounts)>,
    pub total: TokenCounts,
    /// Some recorded usage could not be counted.
    #[serde(default)]
    pub partial: bool,
    /// Cost in USD, when the provider itself reports one (never estimated).
    pub cost_usd: Option<f64>,
    pub fetched_at: DateTime<Utc>,
}

/// Outcome of reading a provider's token history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum StatsReport {
    Available(TokenStats),
    /// No usable history for this provider. The text says why.
    Unavailable(String),
}

/// Strategy for handing off conversation context when switching providers or
/// recovering from an unavailable native session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffMode {
    /// Structured summary + recent conversation + key tool results + environment.
    #[default]
    Smart,
    /// Conversation history within the model's context budget.
    Full,
    /// Start a fresh provider session without passing prior conversation context
    /// (SAME conversation history is preserved).
    Fresh,
}

impl HandoffMode {
    pub const ALL: [HandoffMode; 3] = [HandoffMode::Smart, HandoffMode::Full, HandoffMode::Fresh];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Smart => "smart",
            Self::Full => "full",
            Self::Fresh => "fresh",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.as_str() == s)
    }
}

/// Working directory isolation mode for a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkdirMode {
    /// Share the project's working directory.
    #[default]
    #[serde(alias = "read_only")]
    Shared,
    /// Isolate edits in a dedicated Git worktree.
    Isolated,
}

impl WorkdirMode {
    pub const ALL: [WorkdirMode; 2] = [WorkdirMode::Shared, WorkdirMode::Isolated];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Isolated => "isolated",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "shared" | "read_only" => Some(Self::Shared),
            "isolated" => Some(Self::Isolated),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderSessionStatus {
    #[default]
    Active,
    Invalidated,
    Archived,
}

impl ProviderSessionStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Invalidated => "invalidated",
            Self::Archived => "archived",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "invalidated" => Self::Invalidated,
            "archived" => Self::Archived,
            _ => Self::Active,
        }
    }
}

/// A provider-native session associated with a SAME logical session.
/// One SAME session may hold multiple `ProviderSession` records across
/// different providers, execution environments, or working directories.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderSession {
    pub id: String,
    pub session_id: String,
    pub provider_id: String,
    pub external_session_id: String,
    pub model: Option<String>,
    /// Execution environment key (e.g. "auto", "host", "wsl").
    pub exec_mode: String,
    pub workdir: String,
    /// ID of the last SAME `Message` already known to this native session.
    pub last_synced_message_id: Option<String>,
    pub status: ProviderSessionStatus,
    pub created_at: DateTime<Utc>,
    pub last_used_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRunStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl AgentRunStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Running,
        }
    }
}

/// One execution turn of a provider within a SAME session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRun {
    pub id: String,
    pub session_id: String,
    pub provider_session_id: Option<String>,
    pub provider_id: String,
    pub model: Option<String>,
    pub status: AgentRunStatus,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
}

/// Environment snapshot captured in structured handoff context.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextEnvironment {
    pub workdir: String,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub workdir_mode: WorkdirMode,
}

/// Provider-agnostic structured summary of a session's context.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredContext {
    pub objective: String,
    #[serde(default)]
    pub decisions: Vec<String>,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub progress: Vec<String>,
    #[serde(default)]
    pub pending_tasks: Vec<String>,
    #[serde(default)]
    pub artifacts: Vec<String>,
    #[serde(default)]
    pub tool_results: Vec<String>,
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(default)]
    pub environment: ContextEnvironment,
}

/// Persisted checkpoint of compacted/structured context for a session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextCheckpoint {
    pub id: String,
    pub session_id: String,
    pub summary: StructuredContext,
    pub covered_until_message_id: Option<String>,
    pub token_estimate: usize,
    pub created_at: DateTime<Utc>,
}

/// Working directory binding for a session (shared or isolated worktree).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionWorkdir {
    pub session_id: String,
    pub mode: WorkdirMode,
    pub path: String,
    pub base_branch: Option<String>,
    pub branch_name: Option<String>,
    pub is_worktree: bool,
    pub created_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workdir_mode_legacy_read_only_falls_back_to_shared() {
        assert_eq!(WorkdirMode::parse("read_only"), Some(WorkdirMode::Shared));
        assert_eq!(WorkdirMode::parse("shared"), Some(WorkdirMode::Shared));
        assert_eq!(WorkdirMode::parse("isolated"), Some(WorkdirMode::Isolated));
        let parsed: WorkdirMode = serde_json::from_str("\"read_only\"").unwrap();
        assert_eq!(parsed, WorkdirMode::Shared);
    }
}
