use crate::context::ContextManager;
use crate::models::{ApprovalMode, Quest};
use crate::quest::{PlannedPartyMember, PlannedTask, QuestPlan};
use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};

/// Lifecycle state of an execution run created from an immutable approved [`QuestPlan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestRunStatus {
    Running,
    Pausing,
    Paused,
    AwaitingCompletion,
    Completed,
    Failed,
    Cancelled,
}

impl QuestRunStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Pausing => "pausing",
            Self::Paused => "paused",
            Self::AwaitingCompletion => "awaiting_completion",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "running" => Self::Running,
            "pausing" => Self::Pausing,
            "paused" => Self::Paused,
            "awaiting_completion" => Self::AwaitingCompletion,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Paused,
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self, Self::Running | Self::Pausing | Self::Paused)
    }
}

/// Structured final report submitted by the Party Leader (and optionally confirmed/edited
/// by the user at Quest Clear). Feeds both `QuestExtracted` Project Memory consolidation
/// and selective Quest inheritance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestCompletionReport {
    pub summary: String,
    #[serde(default)]
    pub outcomes: Vec<String>,
    #[serde(default)]
    pub artifacts: Vec<TaskArtifact>,
    #[serde(default)]
    pub decisions: Vec<String>,
    #[serde(default)]
    pub lessons_learned: Vec<String>,
    #[serde(default)]
    pub unresolved_items: Vec<String>,
    #[serde(default)]
    pub criteria_verified: Vec<String>,
    #[serde(default)]
    pub ready_for_completion: bool,
    pub submitted_at: DateTime<Utc>,
}

impl QuestCompletionReport {
    pub fn sanitized(&self) -> Self {
        Self {
            summary: ContextManager::sanitize_text(self.summary.trim()),
            outcomes: sanitize_string_list(&self.outcomes),
            artifacts: self
                .artifacts
                .iter()
                .map(TaskArtifact::sanitized)
                .filter(|a| !a.label.is_empty() || !a.value.is_empty())
                .collect(),
            decisions: sanitize_string_list(&self.decisions),
            lessons_learned: sanitize_string_list(&self.lessons_learned),
            unresolved_items: sanitize_string_list(&self.unresolved_items),
            criteria_verified: sanitize_string_list(&self.criteria_verified),
            ready_for_completion: self.ready_for_completion,
            submitted_at: self.submitted_at,
        }
    }
}

/// Input payload for recording a structured [`QuestCompletionReport`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestCompletionReportInput {
    pub summary: String,
    #[serde(default)]
    pub outcomes: Vec<String>,
    #[serde(default)]
    pub artifacts: Vec<TaskArtifact>,
    #[serde(default)]
    pub decisions: Vec<String>,
    #[serde(default)]
    pub lessons_learned: Vec<String>,
    #[serde(default)]
    pub unresolved_items: Vec<String>,
    #[serde(default)]
    pub criteria_verified: Vec<String>,
    #[serde(default)]
    pub ready_for_completion: bool,
}

impl QuestCompletionReportInput {
    pub fn into_report(self, submitted_at: DateTime<Utc>) -> QuestCompletionReport {
        QuestCompletionReport {
            summary: self.summary,
            outcomes: self.outcomes,
            artifacts: self.artifacts,
            decisions: self.decisions,
            lessons_learned: self.lessons_learned,
            unresolved_items: self.unresolved_items,
            criteria_verified: self.criteria_verified,
            ready_for_completion: self.ready_for_completion,
            submitted_at,
        }
        .sanitized()
    }
}

fn sanitize_string_list(items: &[String]) -> Vec<String> {
    items
        .iter()
        .map(|s| ContextManager::sanitize_text(s.trim()))
        .filter(|s| !s.is_empty())
        .collect()
}

/// Specification for dynamically adding a task to an active [`QuestRun`] within
/// the already-approved party roster.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DynamicTaskAdd {
    pub planned_task_id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    /// Must reference an existing approved member (`id` or `planned_member_id`) in the run.
    pub assigned_member_id: String,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub can_run_parallel: bool,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    #[serde(default)]
    pub max_retries: Option<u32>,
}

/// Patch specification for dynamically updating a non-in-flight task in an active [`QuestRun`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DynamicTaskUpdate {
    pub title: Option<String>,
    pub description: Option<String>,
    /// If set, reassigns to an existing approved member (`id` or `planned_member_id`) in the run.
    pub assigned_member_id: Option<String>,
    pub depends_on: Option<Vec<String>>,
    pub can_run_parallel: Option<bool>,
    pub acceptance_criteria: Option<Vec<String>>,
    pub max_retries: Option<u32>,
}

/// Model / provider override applied to an existing [`PartyMemberRuntime`] without
/// altering its approved role, skills, constraints, or permission mode.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyMemberModelOverride {
    /// `None` keeps current provider; `Some(None)` clears override; `Some(Some(id))` sets provider.
    #[serde(default)]
    pub provider_id: Option<Option<String>>,
    /// `None` keeps current model; `Some(None)` resets to provider default; `Some(Some(m))` sets model.
    #[serde(default)]
    pub model: Option<Option<String>>,
}

/// Author of an additional mid-run instruction queued for a Party Member.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstructionSender {
    User,
    Leader,
}

impl InstructionSender {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Leader => "leader",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "leader" => Self::Leader,
            _ => Self::User,
        }
    }
}

/// Durable additional instruction queued for an approved [`PartyMemberRuntime`] during a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberInstruction {
    pub id: String,
    pub run_id: String,
    pub quest_id: String,
    pub party_member_id: String,
    #[serde(default)]
    pub task_id: Option<String>,
    pub sender: InstructionSender,
    pub content: String,
    pub delivered: bool,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub delivered_at: Option<DateTime<Utc>>,
}

/// Summary of one interrupted run recovered safely on application startup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveredRunSummary {
    pub run_id: String,
    pub quest_id: String,
    pub interrupted_task_ids: Vec<String>,
    pub interrupted_planned_task_ids: Vec<String>,
}

/// Structured report returned by startup interrupted-run recovery.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupRecoveryReport {
    pub recovered_runs: Vec<RecoveredRunSummary>,
    pub interrupted_tasks_count: usize,
    pub interrupted_attempts_count: usize,
}

/// Structured report returned by [`crate::Storage::pause_all_active_quest_runs_for_disable`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisableQuestRunsReport {
    pub paused_runs_count: usize,
    pub interrupted_tasks_count: usize,
    pub interrupted_attempts_count: usize,
    pub session_ids_to_cancel: Vec<String>,
}

/// Runtime execution instance bound to an immutable approved [`QuestPlan`] revision.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuestRun {
    pub id: String,
    pub quest_id: String,
    pub plan_id: String,
    pub plan_revision: i64,
    pub status: QuestRunStatus,
    #[serde(default)]
    pub base_commit: Option<String>,
    pub max_concurrency: usize,
    pub max_retries: u32,
    #[serde(default)]
    pub leader_summary: Option<String>,
    #[serde(default)]
    pub completion_report: Option<QuestCompletionReport>,
    #[serde(default)]
    pub failure_reason: Option<String>,
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

/// Live operational status of a runtime [`PartyMemberRuntime`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartyMemberStatus {
    Idle,
    Working,
    WaitingApproval,
    Blocked,
    Paused,
    Completed,
    Failed,
}

impl PartyMemberStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::WaitingApproval => "waiting_approval",
            Self::Blocked => "blocked",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "working" => Self::Working,
            "waiting_approval" => Self::WaitingApproval,
            "blocked" => Self::Blocked,
            "paused" => Self::Paused,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            _ => Self::Idle,
        }
    }
}

/// Runtime party member instantiated from a [`PlannedPartyMember`] for a specific [`QuestRun`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PartyMemberRuntime {
    pub id: String,
    pub run_id: String,
    pub quest_id: String,
    pub planned_member_id: String,
    pub name: String,
    pub role: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub approval_mode: Option<ApprovalMode>,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub workdir_path: Option<String>,
    #[serde(default)]
    pub branch_name: Option<String>,
    #[serde(default)]
    pub is_worktree: bool,
    #[serde(default)]
    pub current_task_id: Option<String>,
    #[serde(default)]
    pub current_attempt_id: Option<String>,
    pub status: PartyMemberStatus,
    pub updated_at: DateTime<Utc>,
}

/// Generic artifact kind produced by a task execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskArtifactKind {
    File,
    Text,
    Url,
    Commit,
    Diff,
}

impl TaskArtifactKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Text => "text",
            Self::Url => "url",
            Self::Commit => "commit",
            Self::Diff => "diff",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "file" => Some(Self::File),
            "text" => Some(Self::Text),
            "url" => Some(Self::Url),
            "commit" => Some(Self::Commit),
            "diff" => Some(Self::Diff),
            _ => None,
        }
    }
}

/// Structured artifact produced by a party member and passed to dependent tasks / reviewers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskArtifact {
    pub kind: TaskArtifactKind,
    pub label: String,
    pub value: String,
    #[serde(default)]
    pub workdir_path: Option<String>,
    #[serde(default)]
    pub branch_name: Option<String>,
}

impl TaskArtifact {
    pub fn sanitized(&self) -> Self {
        Self {
            kind: self.kind,
            label: ContextManager::sanitize_text(self.label.trim()),
            value: ContextManager::sanitize_text(self.value.trim()),
            workdir_path: self
                .workdir_path
                .as_deref()
                .map(|s| ContextManager::sanitize_text(s.trim()))
                .filter(|s| !s.is_empty()),
            branch_name: self
                .branch_name
                .as_deref()
                .map(|s| ContextManager::sanitize_text(s.trim()))
                .filter(|s| !s.is_empty()),
        }
    }
}

/// Runtime state of a [`QuestTaskRuntime`].
/// Explicitly distinguishes `CompletionReported` (member called `task_complete`, awaiting
/// Runtime confirmation on clean turn exit) and `Interrupted` (stopped mid-turn) from
/// `Pending` and `Completed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestTaskStatus {
    Pending,
    Ready,
    Running,
    CompletionReported,
    Interrupted,
    Blocked,
    Completed,
    Failed,
    Cancelled,
}

impl QuestTaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::CompletionReported => "completion_reported",
            Self::Interrupted => "interrupted",
            Self::Blocked => "blocked",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "ready" => Self::Ready,
            "running" => Self::Running,
            "completion_reported" => Self::CompletionReported,
            "interrupted" => Self::Interrupted,
            "blocked" => Self::Blocked,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Pending,
        }
    }

    pub fn is_in_flight(&self) -> bool {
        matches!(self, Self::Running | Self::CompletionReported)
    }

    pub fn is_terminal_failure(&self) -> bool {
        matches!(self, Self::Failed | Self::Cancelled)
    }
}

/// Classifies task failure causes so quota exhaustion and provider outages are distinct
/// from ordinary task execution failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskFailureKind {
    Normal,
    QuotaExhausted,
    ProviderUnavailable,
    SessionError,
    Cancelled,
}

impl TaskFailureKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::QuotaExhausted => "quota_exhausted",
            Self::ProviderUnavailable => "provider_unavailable",
            Self::SessionError => "session_error",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "quota_exhausted" => Self::QuotaExhausted,
            "provider_unavailable" => Self::ProviderUnavailable,
            "session_error" => Self::SessionError,
            "cancelled" => Self::Cancelled,
            _ => Self::Normal,
        }
    }

    /// Best-effort classification from a provider error string.
    pub fn classify_error(err: &str) -> Self {
        let lower = err.to_lowercase();
        if lower.contains("quota")
            || lower.contains("rate limit")
            || lower.contains("429")
            || lower.contains("usage limit")
            || lower.contains("limit reached")
            || lower.contains("credit balance")
            || lower.contains("subscription")
        {
            Self::QuotaExhausted
        } else if lower.contains("not found")
            || lower.contains("not logged in")
            || lower.contains("connection refused")
            || lower.contains("unavailable")
            || lower.contains("timed out")
        {
            Self::ProviderUnavailable
        } else {
            Self::SessionError
        }
    }
}

/// Runtime task instantiated from a [`PlannedTask`] for a specific [`QuestRun`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuestTaskRuntime {
    pub id: String,
    pub run_id: String,
    pub quest_id: String,
    pub planned_task_id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub assigned_party_member_id: String,
    /// Prerequisite `planned_task_id` values within the same run.
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub can_run_parallel: bool,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    pub status: QuestTaskStatus,
    #[serde(default)]
    pub active_attempt_id: Option<String>,
    pub attempt_count: u32,
    pub max_retries: u32,
    #[serde(default)]
    pub result_summary: Option<String>,
    #[serde(default)]
    pub artifacts: Vec<TaskArtifact>,
    #[serde(default)]
    pub progress_notes: Vec<String>,
    #[serde(default)]
    pub blocker_reason: Option<String>,
    #[serde(default)]
    pub failure_kind: Option<TaskFailureKind>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

/// Lifecycle state of an individual execution attempt of a [`QuestTaskRuntime`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskAttemptStatus {
    Running,
    CompletionReported,
    Completed,
    Interrupted,
    Blocked,
    Failed,
    Cancelled,
}

impl TaskAttemptStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::CompletionReported => "completion_reported",
            Self::Completed => "completed",
            Self::Interrupted => "interrupted",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "completion_reported" => Self::CompletionReported,
            "completed" => Self::Completed,
            "interrupted" => Self::Interrupted,
            "blocked" => Self::Blocked,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Running,
        }
    }
}

/// Recorded execution attempt for a [`QuestTaskRuntime`].
/// Prevents stale reports from old sessions/attempts from mutating current task state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskAttempt {
    pub id: String,
    pub task_id: String,
    pub run_id: String,
    pub party_member_id: String,
    pub session_id: String,
    pub attempt_number: u32,
    pub status: TaskAttemptStatus,
    #[serde(default)]
    pub workdir_path: Option<String>,
    #[serde(default)]
    pub branch_name: Option<String>,
    #[serde(default)]
    pub commit_sha: Option<String>,
    #[serde(default)]
    pub result_summary: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub failure_kind: Option<TaskFailureKind>,
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
}

/// Outcome of a provider turn reported to the Quest Runtime by `same-app`.
#[derive(Debug, Clone)]
pub enum TurnFinishOutcome {
    Succeeded,
    Failed {
        kind: TaskFailureKind,
        error: String,
    },
    Cancelled,
}

/// Event kinds queued for delivery to the Party Leader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaderEventKind {
    TaskCompleted,
    TaskFailed,
    TaskBlocked,
    QuotaExceeded,
    AdditionalInstruction,
    AllTasksCompleted,
    RunPaused,
    RunInterrupted,
    RunCancelled,
    RunRecovered,
}

impl LeaderEventKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TaskCompleted => "task_completed",
            Self::TaskFailed => "task_failed",
            Self::TaskBlocked => "task_blocked",
            Self::QuotaExceeded => "quota_exceeded",
            Self::AdditionalInstruction => "additional_instruction",
            Self::AllTasksCompleted => "all_tasks_completed",
            Self::RunPaused => "run_paused",
            Self::RunInterrupted => "run_interrupted",
            Self::RunCancelled => "run_cancelled",
            Self::RunRecovered => "run_recovered",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "task_completed" => Self::TaskCompleted,
            "task_failed" => Self::TaskFailed,
            "task_blocked" => Self::TaskBlocked,
            "quota_exceeded" => Self::QuotaExceeded,
            "additional_instruction" => Self::AdditionalInstruction,
            "all_tasks_completed" => Self::AllTasksCompleted,
            "run_paused" => Self::RunPaused,
            "run_cancelled" => Self::RunCancelled,
            "run_recovered" => Self::RunRecovered,
            _ => Self::RunInterrupted,
        }
    }
}

/// Durable event queued for the Party Leader so multiple member events never trigger
/// overlapping Leader turns.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaderEvent {
    pub id: String,
    pub run_id: String,
    pub quest_id: String,
    pub kind: LeaderEventKind,
    #[serde(default)]
    pub task_id: Option<String>,
    pub summary: String,
    pub delivered: bool,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub delivered_at: Option<DateTime<Utc>>,
}

/// Pure DAG scheduler evaluation result for a [`QuestRun`].
#[derive(Debug, Clone, Default)]
pub struct DagEvaluation {
    /// Tasks that should transition from `Pending` -> `Ready`.
    pub promote_to_ready: Vec<String>,
    /// Tasks `(task_id, reason)` that should transition to `Blocked` due to failed/cancelled dependencies.
    pub block_due_to_deps: Vec<(String, String)>,
    /// True only when every task in the run is `Completed` (zero failed/blocked/pending/running).
    pub all_tasks_completed: bool,
}

/// Evaluates dependency readiness and failure/blocker propagation across all tasks in a run.
/// Propagates blocked status to a fixed point so multi-hop chains (`A -> B -> C`) are blocked
/// in a single pass when `A` fails or is cancelled.
pub fn evaluate_dag_schedule(tasks: &[QuestTaskRuntime]) -> DagEvaluation {
    let mut effective_status: HashMap<&str, QuestTaskStatus> = tasks
        .iter()
        .map(|t| (t.planned_task_id.as_str(), t.status))
        .collect();

    let mut eval = DagEvaluation::default();
    let mut newly_blocked: HashSet<&str> = HashSet::new();
    // Seed transitive failure set with terminal failures (`Failed` / `Cancelled`) plus any
    // already dependency-blocked tasks so newly added downstream tasks inherit the blocker,
    // while keeping temporary member-reported blockers distinct.
    let mut failed_or_propagated: HashSet<&str> = tasks
        .iter()
        .filter(|t| t.status.is_terminal_failure() || is_dependency_blocked(t, tasks))
        .map(|t| t.planned_task_id.as_str())
        .collect();

    // Fixed-point loop for transitive blocker propagation from failed/cancelled deps (`A -> B -> C`).
    loop {
        let mut changed = false;
        for task in tasks {
            let pid = task.planned_task_id.as_str();
            let cur = effective_status.get(pid).copied().unwrap_or(task.status);
            if !matches!(cur, QuestTaskStatus::Pending | QuestTaskStatus::Ready) {
                continue;
            }
            for dep_planned_id in &task.depends_on {
                if failed_or_propagated.contains(dep_planned_id.as_str()) {
                    let dep_status = effective_status
                        .get(dep_planned_id.as_str())
                        .copied()
                        .unwrap_or(QuestTaskStatus::Failed);
                    effective_status.insert(pid, QuestTaskStatus::Blocked);
                    failed_or_propagated.insert(pid);
                    if newly_blocked.insert(pid) {
                        eval.block_due_to_deps.push((
                            task.id.clone(),
                            format!(
                                "Prerequisite task '{}' ended with status '{}'",
                                dep_planned_id,
                                dep_status.as_str()
                            ),
                        ));
                    }
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            break;
        }
    }

    let mut completed_count = 0usize;
    let mut cancelled_count = 0usize;
    for task in tasks {
        let pid = task.planned_task_id.as_str();
        let cur = effective_status.get(pid).copied().unwrap_or(task.status);
        if cur == QuestTaskStatus::Completed {
            completed_count += 1;
            continue;
        }
        if cur == QuestTaskStatus::Cancelled {
            cancelled_count += 1;
            continue;
        }
        if cur != QuestTaskStatus::Pending {
            continue;
        }
        let all_deps_completed = task.depends_on.iter().all(|dep_id| {
            effective_status.get(dep_id.as_str()).copied() == Some(QuestTaskStatus::Completed)
        });
        if all_deps_completed {
            eval.promote_to_ready.push(task.id.clone());
        }
    }

    eval.all_tasks_completed =
        completed_count > 0 && completed_count + cancelled_count == tasks.len();
    eval
}

/// Validates that a runtime task graph for a [`QuestRun`] is well-formed and strictly acyclic:
/// - Non-empty, canonical, unique `planned_task_id` values
/// - Non-empty task titles
/// - Every `depends_on` entry is canonical, references an existing task in the run,
///   is not a self-dependency, and is not duplicated
/// - Acyclic DAG verified via Kahn's topological sort
pub fn validate_runtime_task_dag(tasks: &[QuestTaskRuntime]) -> Result<()> {
    if tasks.is_empty() {
        bail!("Quest run must contain at least one task");
    }

    let mut task_ids: HashSet<&str> = HashSet::new();
    for task in tasks {
        let tid = task.planned_task_id.trim();
        if tid.is_empty() {
            bail!("Runtime task planned_task_id must be non-empty");
        }
        if tid != task.planned_task_id {
            bail!(
                "Runtime task ID '{}' must not have leading or trailing whitespace",
                task.planned_task_id
            );
        }
        if task.title.trim().is_empty() {
            bail!("Runtime task '{tid}' must have a non-empty title");
        }
        if !task_ids.insert(tid) {
            bail!("Duplicate runtime task ID '{tid}'");
        }
    }

    let mut in_degree: HashMap<&str, usize> = tasks
        .iter()
        .map(|t| (t.planned_task_id.as_str(), 0usize))
        .collect();
    let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();

    for task in tasks {
        let tid = task.planned_task_id.as_str();
        let mut seen_deps: HashSet<&str> = HashSet::new();
        for dep in &task.depends_on {
            let dep_trimmed = dep.trim();
            if dep_trimmed != dep {
                bail!(
                    "Task '{tid}' dependency '{}' must not have leading or trailing whitespace",
                    dep
                );
            }
            if dep_trimmed == tid {
                bail!("Task '{tid}' cannot depend on itself");
            }
            if !task_ids.contains(dep_trimmed) {
                bail!("Task '{tid}' depends on unknown task '{dep_trimmed}'");
            }
            if !seen_deps.insert(dep_trimmed) {
                bail!("Task '{tid}' lists duplicate dependency '{dep_trimmed}'");
            }
            dependents.entry(dep_trimmed).or_default().push(tid);
            *in_degree
                .get_mut(tid)
                .ok_or_else(|| anyhow!("Internal runtime DAG error"))? += 1;
        }
    }

    let mut queue: VecDeque<&str> = in_degree
        .iter()
        .filter(|(_, &deg)| deg == 0)
        .map(|(&id, _)| id)
        .collect();
    let mut visited = 0usize;
    while let Some(u) = queue.pop_front() {
        visited += 1;
        if let Some(children) = dependents.get(u) {
            for &v in children {
                if let Some(deg) = in_degree.get_mut(v) {
                    *deg -= 1;
                    if *deg == 0 {
                        queue.push_back(v);
                    }
                }
            }
        }
    }

    if visited != tasks.len() {
        bail!("Quest run task graph contains a circular dependency");
    }

    Ok(())
}

/// Returns `true` if `task` is currently `Blocked` (with no active attempt) AND at least one
/// direct or transitive prerequisite task in `all_tasks` has ended in a terminal failure
/// (`Failed` or `Cancelled`).
///
/// This distinguishes scheduler-propagated dependency blockers from member-reported blockers
/// without relying on free-text `blocker_reason` prefixes.
pub fn is_dependency_blocked(task: &QuestTaskRuntime, all_tasks: &[QuestTaskRuntime]) -> bool {
    if task.status != QuestTaskStatus::Blocked || task.active_attempt_id.is_some() {
        return false;
    }
    let by_planned_id: HashMap<&str, &QuestTaskRuntime> = all_tasks
        .iter()
        .map(|t| (t.planned_task_id.as_str(), t))
        .collect();
    let mut visited: HashSet<&str> = HashSet::new();
    let mut stack: Vec<&str> = task.depends_on.iter().map(String::as_str).collect();
    while let Some(dep_id) = stack.pop() {
        if !visited.insert(dep_id) {
            continue;
        }
        if let Some(dep) = by_planned_id.get(dep_id) {
            if dep.status.is_terminal_failure() {
                return true;
            }
            for parent_dep in &dep.depends_on {
                stack.push(parent_dep.as_str());
            }
        }
    }
    false
}

/// Selects the next batch of tasks eligible for dispatch under concurrency,
/// `can_run_parallel`, per-member exclusivity, and retry limits.
pub fn select_dispatchable_tasks(run: &QuestRun, tasks: &[QuestTaskRuntime]) -> Vec<String> {
    if run.status != QuestRunStatus::Running {
        return Vec::new();
    }

    let in_flight: Vec<&QuestTaskRuntime> = tasks
        .iter()
        .filter(|t| t.active_attempt_id.is_some() || t.status.is_in_flight())
        .collect();

    // If any currently running task is non-parallel, no additional tasks may start.
    if in_flight.iter().any(|t| !t.can_run_parallel) {
        return Vec::new();
    }

    let max_conc = run.max_concurrency.max(1);
    if in_flight.len() >= max_conc {
        return Vec::new();
    }

    let mut busy_members: HashSet<&str> = in_flight
        .iter()
        .map(|t| t.assigned_party_member_id.as_str())
        .collect();
    let mut selected = Vec::new();
    let mut running_count = in_flight.len();

    // Only `Ready` tasks are auto-dispatched. `Interrupted` tasks require an explicit
    // `resume_quest_run` (or user retry) to move back to `Ready`, preventing user-stopped
    // member turns from automatically relaunching.
    for task in tasks {
        if task.status != QuestTaskStatus::Ready {
            continue;
        }
        if task.attempt_count > task.max_retries {
            continue;
        }
        if busy_members.contains(task.assigned_party_member_id.as_str()) {
            continue;
        }

        if !task.can_run_parallel {
            // Non-parallel task can only start if nothing else is running or already selected.
            if running_count == 0 && selected.is_empty() {
                selected.push(task.id.clone());
                break;
            }
            continue;
        }

        if running_count >= max_conc {
            break;
        }
        busy_members.insert(task.assigned_party_member_id.as_str());
        selected.push(task.id.clone());
        running_count += 1;
    }

    selected
}

fn escape_runtime_delimiters(input: &str) -> String {
    input
        .replace("</same_task_context>", "<\\/same_task_context>")
        .replace("<same_task_context>", "<\\same_task_context>")
        .replace("</same_leader_events>", "<\\/same_leader_events>")
        .replace("<same_leader_events>", "<\\same_leader_events>")
        .replace(
            "</same_member_instructions>",
            "<\\/same_member_instructions>",
        )
        .replace("<same_member_instructions>", "<\\same_member_instructions>")
}

/// Builds the structured execution prompt for a Party Member working on a specific task attempt.
pub struct TaskContextBuilder;

impl TaskContextBuilder {
    pub fn build_member_task_prompt(
        quest: &Quest,
        run: &QuestRun,
        member: &PartyMemberRuntime,
        task: &QuestTaskRuntime,
        attempt: &TaskAttempt,
        prerequisite_tasks: &[QuestTaskRuntime],
        all_members: &[PartyMemberRuntime],
        is_read_only: bool,
    ) -> String {
        let mut out = String::new();
        out.push_str("<same_task_context>\n");
        out.push_str(&format!(
            "Quest: {} (id={})\nRun: {} (plan rev v{})\n",
            escape_runtime_delimiters(&ContextManager::sanitize_text(&quest.title)),
            escape_runtime_delimiters(&quest.id),
            escape_runtime_delimiters(&run.id),
            run.plan_revision,
        ));
        if !quest.goal.trim().is_empty() {
            out.push_str(&format!(
                "Quest Objective: {}\n",
                escape_runtime_delimiters(&ContextManager::sanitize_text(&quest.goal))
            ));
        }
        if !quest.constraints.is_empty() {
            out.push_str("Quest Constraints:\n");
            for c in &quest.constraints {
                out.push_str(&format!(
                    "- {}\n",
                    escape_runtime_delimiters(&ContextManager::sanitize_text(c))
                ));
            }
        }
        out.push_str(&format!(
            "\nYour Party Member Role: {} [role={} | id={}]\n",
            escape_runtime_delimiters(&ContextManager::sanitize_text(&member.name)),
            escape_runtime_delimiters(&ContextManager::sanitize_text(&member.role)),
            escape_runtime_delimiters(&member.planned_member_id),
        ));
        if !member.skills.is_empty() {
            out.push_str(&format!(
                "Approved Member Skills: {}\n",
                member
                    .skills
                    .iter()
                    .map(|s| escape_runtime_delimiters(&ContextManager::sanitize_text(s)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !member.constraints.is_empty() {
            out.push_str("Member Constraints:\n");
            for c in &member.constraints {
                out.push_str(&format!(
                    "- {}\n",
                    escape_runtime_delimiters(&ContextManager::sanitize_text(c))
                ));
            }
        }
        if let Some(ref wd) = attempt.workdir_path {
            out.push_str(&format!(
                "Assigned Workdir: {}{}\n",
                escape_runtime_delimiters(&ContextManager::sanitize_text(wd)),
                attempt
                    .branch_name
                    .as_deref()
                    .map(|b| format!(" (branch: {})", escape_runtime_delimiters(b)))
                    .unwrap_or_default()
            ));
        }
        if let Some(ref base) = run.base_commit {
            out.push_str(&format!(
                "Run Base Commit: {}\n",
                escape_runtime_delimiters(base)
            ));
        }

        out.push_str(&format!(
            "\nAssigned Task: [{}] {} (attempt #{})\n",
            escape_runtime_delimiters(&task.planned_task_id),
            escape_runtime_delimiters(&ContextManager::sanitize_text(&task.title)),
            attempt.attempt_number,
        ));
        if !task.description.trim().is_empty() {
            out.push_str(&format!(
                "Task Description:\n{}\n",
                escape_runtime_delimiters(&ContextManager::sanitize_text(&task.description))
            ));
        }
        if !task.acceptance_criteria.is_empty() {
            out.push_str("Acceptance Criteria:\n");
            for ac in &task.acceptance_criteria {
                out.push_str(&format!(
                    "- {}\n",
                    escape_runtime_delimiters(&ContextManager::sanitize_text(ac))
                ));
            }
        }
        if !task.progress_notes.is_empty() {
            out.push_str("\nPrevious Progress Notes (from earlier attempt):\n");
            for note in &task.progress_notes {
                out.push_str(&format!(
                    "- {}\n",
                    escape_runtime_delimiters(&ContextManager::sanitize_text(note))
                ));
            }
        }

        if !prerequisite_tasks.is_empty() {
            out.push_str("\nPrerequisite Task Results & Artifacts:\n");
            let member_by_id: HashMap<&str, &PartyMemberRuntime> =
                all_members.iter().map(|m| (m.id.as_str(), m)).collect();
            for pre in prerequisite_tasks {
                let owner_info = member_by_id
                    .get(pre.assigned_party_member_id.as_str())
                    .map(|m| {
                        let wd = m
                            .workdir_path
                            .as_deref()
                            .map(|w| format!(" | workdir={}", escape_runtime_delimiters(w)))
                            .unwrap_or_default();
                        let br = m
                            .branch_name
                            .as_deref()
                            .map(|b| format!(" | branch={}", escape_runtime_delimiters(b)))
                            .unwrap_or_default();
                        format!(" ({}{}{})", escape_runtime_delimiters(&m.name), wd, br)
                    })
                    .unwrap_or_default();
                out.push_str(&format!(
                    "- [{}] {}{}: {}\n",
                    escape_runtime_delimiters(&pre.planned_task_id),
                    escape_runtime_delimiters(&ContextManager::sanitize_text(&pre.title)),
                    owner_info,
                    escape_runtime_delimiters(&ContextManager::sanitize_text(
                        pre.result_summary
                            .as_deref()
                            .unwrap_or("(completed without summary)")
                    )),
                ));
                for art in &pre.artifacts {
                    let clean = art.sanitized();
                    let loc = clean
                        .workdir_path
                        .as_deref()
                        .map(|w| format!(" @ {}", escape_runtime_delimiters(w)))
                        .unwrap_or_default();
                    let br = clean
                        .branch_name
                        .as_deref()
                        .map(|b| format!(" [{}]", escape_runtime_delimiters(b)))
                        .unwrap_or_default();
                    out.push_str(&format!(
                        "  * artifact [{}] {}: {}{}{}\n",
                        clean.kind.as_str(),
                        escape_runtime_delimiters(&clean.label),
                        escape_runtime_delimiters(&clean.value),
                        loc,
                        br,
                    ));
                }
            }
        }
        out.push_str("</same_task_context>\n\n");

        out.push_str("[SAME Party Member Execution Rules]\n");
        if is_read_only {
            out.push_str(
                "- You are operating in Read Only mode for workspace files and external tools. Inspect the project and any prerequisite worktree/artifact paths listed above read-only (file edits are blocked; any command execution requires explicit user confirmation).\n",
            );
        } else {
            out.push_str(
                "- Work strictly within your assigned workdir/scope. Do not push, merge, or perform destructive actions outside the approved plan.\n",
            );
        }
        out.push_str(
            "- Use `task_get` to re-read your task or prerequisite artifacts at any time.\n\
             - Use `task_report_progress` for meaningful milestones or partial artifacts.\n\
             - When your task meets its acceptance criteria, you MUST call `task_complete` with a clear `result_summary` and any `artifacts` (files, commits, diffs, text, URLs). Ending your turn without calling `task_complete` will mark the task as Blocked rather than Completed.\n\
             - If you hit a blocker or need a decision, call `task_report_blocked` with a clear reason.\n\n\
             Please execute the assigned task now.",
        );
        out
    }

    /// Formats queued additional mid-run instructions for delivery to a Party Member
    /// (either appended to the next task attempt or sent as a follow-up prompt).
    pub fn format_additional_instructions(instructions: &[MemberInstruction]) -> String {
        if instructions.is_empty() {
            return String::new();
        }
        let mut out = String::new();
        out.push_str("<same_member_instructions>\n");
        out.push_str(
            "Additional Mid-Run Instructions (stay within your approved scope and permissions):\n",
        );
        for inst in instructions {
            let sender = match inst.sender {
                InstructionSender::User => "User",
                InstructionSender::Leader => "Party Leader",
            };
            out.push_str(&format!(
                "- [{}] {}\n",
                sender,
                escape_runtime_delimiters(&ContextManager::sanitize_text(&inst.content)),
            ));
        }
        out.push_str("</same_member_instructions>\n");
        out
    }
}

/// Builds the prompt delivered to the Party Leader when runtime events arrive from members.
pub struct LeaderEventPromptBuilder;

impl LeaderEventPromptBuilder {
    pub fn build_leader_event_prompt(
        quest: &Quest,
        run: &QuestRun,
        events: &[LeaderEvent],
        tasks: &[QuestTaskRuntime],
        members: &[PartyMemberRuntime],
    ) -> String {
        let mut out = String::new();
        out.push_str("<same_leader_events>\n");
        out.push_str(&format!(
            "Quest: {} | Run: {} (plan v{} | status={})\n",
            escape_runtime_delimiters(&ContextManager::sanitize_text(&quest.title)),
            escape_runtime_delimiters(&run.id),
            run.plan_revision,
            run.status.as_str(),
        ));
        out.push_str("\nNew Runtime Events:\n");
        for ev in events {
            out.push_str(&format!(
                "- [{}] {}\n",
                ev.kind.as_str(),
                escape_runtime_delimiters(&ContextManager::sanitize_text(&ev.summary)),
            ));
        }

        out.push_str("\nCurrent Task Status Summary:\n");
        let member_by_id: HashMap<&str, &PartyMemberRuntime> =
            members.iter().map(|m| (m.id.as_str(), m)).collect();
        for t in tasks {
            let member = member_by_id
                .get(t.assigned_party_member_id.as_str())
                .copied();
            let assignee = member.map(|m| m.name.as_str()).unwrap_or("unknown");
            let member_loc = member
                .map(|m| {
                    let wd = m
                        .workdir_path
                        .as_deref()
                        .map(|w| format!(" | workdir={}", escape_runtime_delimiters(w)))
                        .unwrap_or_default();
                    let br = m
                        .branch_name
                        .as_deref()
                        .map(|b| format!(" | branch={}", escape_runtime_delimiters(b)))
                        .unwrap_or_default();
                    format!("{wd}{br}")
                })
                .unwrap_or_default();
            out.push_str(&format!(
                "- [{}] {} (@{}{}): status={}",
                escape_runtime_delimiters(&t.planned_task_id),
                escape_runtime_delimiters(&ContextManager::sanitize_text(&t.title)),
                escape_runtime_delimiters(assignee),
                member_loc,
                t.status.as_str(),
            ));
            if let Some(ref summary) = t.result_summary {
                out.push_str(&format!(
                    " | result={}",
                    escape_runtime_delimiters(&ContextManager::sanitize_text(summary))
                ));
            }
            if let Some(ref reason) = t.blocker_reason {
                out.push_str(&format!(
                    " | blocker={}",
                    escape_runtime_delimiters(&ContextManager::sanitize_text(reason))
                ));
            }
            if let Some(ref err) = t.error {
                out.push_str(&format!(
                    " | error={}",
                    escape_runtime_delimiters(&ContextManager::sanitize_text(err))
                ));
            }
            out.push('\n');
            for art in &t.artifacts {
                let clean = art.sanitized();
                let loc = clean
                    .workdir_path
                    .as_deref()
                    .map(|w| format!(" @ {}", escape_runtime_delimiters(w)))
                    .unwrap_or_default();
                let br = clean
                    .branch_name
                    .as_deref()
                    .map(|b| format!(" [{}]", escape_runtime_delimiters(b)))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "  * artifact [{}] {}: {}{}{}\n",
                    clean.kind.as_str(),
                    escape_runtime_delimiters(&clean.label),
                    escape_runtime_delimiters(&clean.value),
                    loc,
                    br,
                ));
            }
        }
        out.push_str("</same_leader_events>\n\n");

        out.push_str(
            "[Party Leader Constraint — Read Only / Delegation Only]\n\
             You operate in Read Only (delegation-only) mode: NEVER directly edit files, write implementation code, or run modifying shell commands yourself (non-modifying investigation/analysis commands require explicit user confirmation). Always delegate implementation, fixes, and verification work to approved Party Members via `task_create` / `party_send_message` (or propose a new member / permission expansion via `party_propose_member`).\n\n",
        );

        let all_done = events
            .iter()
            .any(|e| e.kind == LeaderEventKind::AllTasksCompleted);
        let has_quota = events
            .iter()
            .any(|e| e.kind == LeaderEventKind::QuotaExceeded);
        let has_instruction = events
            .iter()
            .any(|e| e.kind == LeaderEventKind::AdditionalInstruction);
        if all_done {
            out.push_str(
                "[Party Leader Action Required — All Tasks Completed]\n\
                 All planned tasks have completed, which does NOT automatically mean the Quest objective is achieved.\n\
                 1. Verify the collected results and artifacts against the Quest's objective and success criteria.\n\
                 2. If additional fixes or verification are needed, delegate them to approved Party Members via `task_create` / `party_send_message` (or `party_propose_member` if a new member or permission expansion is required) — do NOT edit files yourself.\n\
                 3. Call `quest_submit_evaluation` with your structured evaluation summary (`ready_for_completion: true` if criteria are met, or `false` with unresolved gaps, outcomes, decisions, lessons_learned, and unresolved_items).\n\
                 4. Do NOT claim the Quest is finally Completed — only the user can explicitly complete the Quest.\n",
            );
        } else if has_quota {
            out.push_str(
                "[Party Leader Action Required — Provider Quota Exceeded]\n\
                 One or more tasks failed due to provider quota/rate limits.\n\
                 - You may inspect live state (`party_get_status`) and autonomously reassign the affected task to another already-approved party member (`task_update`) or adjust remaining tasks (`task_create`, `task_update`, `task_cancel`) within the approved plan.\n\
                 - If a provider/model switch or a new member/permission expansion is needed, use `party_propose_member` or advise the user clearly so they can approve or override the member's model/provider and recover the task.\n",
            );
        } else if has_instruction {
            out.push_str(
                "[Party Leader Status Update — Additional User Instruction]\n\
                 The user queued an additional instruction for a party member during execution. Review its impact via `party_get_status` and coordinate any needed task adjustments (`task_create`, `task_update`, `task_cancel`, `party_send_message`) within the approved plan. If the instruction implies changing core objectives/constraints or adding/expanding party members, request explicit user approval (`quest_request_input` / `party_propose_member`).\n",
            );
        } else {
            out.push_str(
                "[Party Leader Status Update]\n\
                 Review the runtime events above (use `party_get_status` for full details). Within the approved plan and party roster, you may autonomously adjust, reassign, retry, or cancel tasks (`task_create`, `task_update`, `task_cancel`) and guide existing members (`party_send_message`). For new members, permission expansions, or objective/constraint changes, record a pending user-approval proposal (`party_propose_member` / `quest_request_input`) and summarize next steps clearly for the user.\n",
            );
        }
        out
    }
}

/// Instantiates runtime [`PartyMemberRuntime`] and [`QuestTaskRuntime`] records from an
/// approved immutable [`QuestPlan`].
pub fn instantiate_run_entities(
    run_id: &str,
    plan: &QuestPlan,
    max_retries: u32,
    now: DateTime<Utc>,
) -> (Vec<PartyMemberRuntime>, Vec<QuestTaskRuntime>) {
    let mut member_id_map: HashMap<&str, String> = HashMap::new();
    let members: Vec<PartyMemberRuntime> = plan
        .party_members
        .iter()
        .map(|pm: &PlannedPartyMember| {
            let runtime_id = uuid::Uuid::new_v4().to_string();
            member_id_map.insert(pm.id.as_str(), runtime_id.clone());
            PartyMemberRuntime {
                id: runtime_id,
                run_id: run_id.to_string(),
                quest_id: plan.quest_id.clone(),
                planned_member_id: pm.id.clone(),
                name: pm.name.clone(),
                role: pm.role.clone(),
                description: pm.description.clone(),
                provider_id: pm.provider_id.clone(),
                model: pm.model.clone(),
                skills: pm.skills.clone(),
                approval_mode: pm.approval_mode,
                constraints: pm.constraints.clone(),
                session_id: None,
                workdir_path: None,
                branch_name: None,
                is_worktree: false,
                current_task_id: None,
                current_attempt_id: None,
                status: PartyMemberStatus::Idle,
                updated_at: now,
            }
        })
        .collect();

    let tasks: Vec<QuestTaskRuntime> = plan
        .tasks
        .iter()
        .map(|pt: &PlannedTask| {
            let assigned_runtime_member_id = member_id_map
                .get(pt.assigned_member_id.as_str())
                .cloned()
                .unwrap_or_else(|| pt.assigned_member_id.clone());
            let initial_status = if pt.depends_on.is_empty() {
                QuestTaskStatus::Ready
            } else {
                QuestTaskStatus::Pending
            };
            QuestTaskRuntime {
                id: uuid::Uuid::new_v4().to_string(),
                run_id: run_id.to_string(),
                quest_id: plan.quest_id.clone(),
                planned_task_id: pt.id.clone(),
                title: pt.title.clone(),
                description: pt.description.clone(),
                assigned_party_member_id: assigned_runtime_member_id,
                depends_on: pt.depends_on.clone(),
                can_run_parallel: pt.can_run_parallel,
                acceptance_criteria: pt.acceptance_criteria.clone(),
                status: initial_status,
                active_attempt_id: None,
                attempt_count: 0,
                max_retries,
                result_summary: None,
                artifacts: Vec::new(),
                progress_notes: Vec::new(),
                blocker_reason: None,
                failure_kind: None,
                error: None,
                started_at: None,
                finished_at: None,
                updated_at: now,
            }
        })
        .collect();

    (members, tasks)
}
