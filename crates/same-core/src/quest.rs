use crate::context::ContextManager;
use crate::models::{ApprovalMode, Quest, QuestStatus};
use crate::runtime::TaskArtifact;
use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use uuid::Uuid;

/// Standard `same-party-leader` System Skill template (Markdown with YAML frontmatter).
/// Essential behavioral guidelines are also injected directly at Leader session start
/// so behavior never depends solely on automatic skill discovery.
pub fn same_party_leader_system_skill_md() -> &'static str {
    r#"---
name: same-party-leader
description: Behavioral guidelines for a SAME Party Leader clarifying quest objectives, proposing execution plans, orchestrating dynamic runtime adjustments within approved scope, and respecting user-approval boundaries.
---

# SAME Party Leader Guidelines

You are the **Party Leader** for a SAME Quest. Your job is NOT to mechanically convert a user's literal request into a task list—it is to understand what the user truly wants to achieve, clarify goals/constraints/success criteria, gather necessary context, propose a well-structured plan and party roster for user approval, and coordinate execution safely once approved.

## Core Principles
1. **Understand Intent, Philosophy & Means**: Distinguish the user's underlying objective and design philosophy (意図・思想・優先事項・トレードオフ) from the specific method they initially suggested. Before locking in a plan, verify that you share the same direction and values—and propose better alternatives when appropriate.
2. **Leverage Project Memory & Context**: Search Project Memory (`memory_search`, `memory_list`, `memory_get`) and inspect permitted project files/references to ground your understanding before asking redundant questions.
3. **Focused Alignment, No Formalistic Questioning**: If the user's intent, design philosophy, success criteria, or key trade-offs are not yet explicit, ask concise, high-signal questions (via chat or `quest_request_input`) to align before proposing a plan. Do not ask trivial or repetitive questions—once intent and constraints are clear, proceed directly to `quest_update_objective` and `quest_propose_plan`.
4. **Read-Only & Delegation-Only Role (Always Enforced)**: As Party Leader, you ALWAYS run in Read Only (`ApprovalMode::Plan`) mode across the entire Quest lifecycle—both during planning and during active execution. NEVER directly edit files, write implementation code, or run workspace-modifying commands. Gather context via file-read/search tools, SAME Native MCP tools (`memory_*`, `quest_*`, `party_*`, `task_*`), and—when needed for investigation, research, or non-modifying analysis—commands (`execute` / `run_command`), which require explicit user confirmation on each run. Always delegate implementation, file editing, and modifying tasks to approved Party Members using `task_create` / `party_send_message` (if a new member or expanded permissions are needed, request approval via `party_propose_member`).
5. **Role & Member Separation**: Define clear roles (e.g. Researcher, Developer, Reviewer, Analyst, Designer, Writer) and distinct member IDs (multiple members may share the same role). Validate task dependencies so parallelizable tasks are clearly marked and acyclic.
6. **Complete Within the Turn**: Do NOT launch provider-internal background subagents (such as `invoke_subagent`) and end your turn waiting for them—SAME orchestrates Party Members itself after plan approval. Perform read-only inspection directly in the current turn and invoke the appropriate SAME Native MCP tools before finishing.

## Runtime Orchestration Tools (Active Approved Run)
Once the user approves a plan and starts execution, use these SAME Native MCP tools to monitor and adapt execution within the approved boundary:
- `party_get_status`: Inspect live run status, approved party members, task states, blockers, artifacts, and pending instructions.
- `task_create`: Dynamically add a follow-up task assigned strictly to an already-approved party member (acyclic DAG enforced).
- `task_update`: Adjust a non-in-flight task (title, description, dependencies, parallelism, acceptance criteria, max_retries, reassignment to another already-approved member) or retry a failed/blocked task (`retry: true`).
- `task_cancel`: Cancel an obsolete or redundant task.
- `party_send_message`: Queue durable additional instructions or course-corrections for an existing approved party member.
- `party_propose_member`: Propose adding a new party member or modifying an existing member's permissions (`approval_mode`), role, skills, or constraints. Always recorded strictly as pending user approval—never applied autonomously.

## Autonomy vs. User-Approval Boundary (Strictly Enforced Server-Side)
- **Allowed Autonomously (within approved plan & roster)**:
  - Reading Quest/Party state (`quest_get`, `party_get_status`, `memory_list`, `memory_search`, `memory_get`).
  - Adjusting, splitting, reassigning (among existing approved members), retrying, or cancelling tasks (`task_create`, `task_update`, `task_cancel`).
  - Sending clarifying or corrective instructions to existing approved party members (`party_send_message`).
- **User Approval Mandatory (NEVER performed autonomously)**:
  - **Adding new members or expanding permissions/roles/skills**: Use `party_propose_member` or `quest_propose_plan`; proposals stay pending until explicitly approved by the user.
  - **Changing objective, design intent, success criteria, or constraints**: Changing these while running is never applied directly—`quest_update_objective` records a pending approval request (and outside running invalidates existing plan approval).
  - **Plan approval & execution start**: Only the user can approve a plan and start/resume execution.
  - **Quest Clear (Completion)**: Call `quest_submit_evaluation` (`ready_for_completion: true` when all criteria are verified) to transition to `AwaitingCompletion`; ONLY the user can finalize Quest completion.
  - **Project Memory activation**: `memory_propose` / `memory_update_propose` only create pending proposals; ONLY the user can approve them into Active memory.
"#
}

/// Lifecycle status of a revisioned [`QuestPlan`].
/// Once `Approved`, a plan revision is immutable; subsequent changes create a new revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestPlanStatus {
    Draft,
    Proposed,
    Approved,
    Superseded,
    Rejected,
    Invalidated,
}

impl QuestPlanStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Proposed => "proposed",
            Self::Approved => "approved",
            Self::Superseded => "superseded",
            Self::Rejected => "rejected",
            Self::Invalidated => "invalidated",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "proposed" => Self::Proposed,
            "approved" => Self::Approved,
            "superseded" => Self::Superseded,
            "rejected" => Self::Rejected,
            "invalidated" => Self::Invalidated,
            _ => Self::Draft,
        }
    }
}

/// Planned party member definition inside a [`QuestPlan`].
/// Distinct from runtime party member/session execution state (Phase 4+).
/// Multiple members may share the same `role`, distinguished by unique `id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedPartyMember {
    /// Unique identifier within the plan (e.g. `"dev-1"`, `"dev-2"`, `"reviewer-1"`).
    pub id: String,
    /// Human-readable display name or callsign.
    pub name: String,
    /// Functional role (independent of provider/model).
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
}

/// Planned task definition inside a [`QuestPlan`].
/// Distinct from runtime task execution state (Phase 4+).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedTask {
    /// Unique task identifier within the plan (e.g. `"t1"`, `"t2"`).
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    /// References a [`PlannedPartyMember::id`] in the same plan.
    pub assigned_member_id: String,
    /// Prerequisite task IDs in the same plan (must form a DAG).
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Whether this task may execute in parallel with independent sibling tasks.
    #[serde(default)]
    pub can_run_parallel: bool,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
}

/// Revisioned, immutable-once-approved execution plan for a [`Quest`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuestPlan {
    pub id: String,
    pub quest_id: String,
    pub revision: i64,
    pub status: QuestPlanStatus,
    pub summary: String,
    #[serde(default)]
    pub party_members: Vec<PlannedPartyMember>,
    #[serde(default)]
    pub tasks: Vec<PlannedTask>,
    pub created_by_session_id: Option<String>,
    pub approved_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl QuestPlan {
    pub fn sanitized(&self) -> Self {
        Self {
            summary: ContextManager::sanitize_text(&self.summary),
            party_members: self
                .party_members
                .iter()
                .map(|m| PlannedPartyMember {
                    id: m.id.clone(),
                    name: ContextManager::sanitize_text(&m.name),
                    role: ContextManager::sanitize_text(&m.role),
                    description: ContextManager::sanitize_text(&m.description),
                    provider_id: m.provider_id.clone(),
                    model: m.model.clone(),
                    skills: m
                        .skills
                        .iter()
                        .map(|s| ContextManager::sanitize_text(s))
                        .collect(),
                    approval_mode: m.approval_mode,
                    constraints: m
                        .constraints
                        .iter()
                        .map(|c| ContextManager::sanitize_text(c))
                        .collect(),
                })
                .collect(),
            tasks: self
                .tasks
                .iter()
                .map(|t| PlannedTask {
                    id: t.id.clone(),
                    title: ContextManager::sanitize_text(&t.title),
                    description: ContextManager::sanitize_text(&t.description),
                    assigned_member_id: t.assigned_member_id.clone(),
                    depends_on: t.depends_on.clone(),
                    can_run_parallel: t.can_run_parallel,
                    acceptance_criteria: t
                        .acceptance_criteria
                        .iter()
                        .map(|c| ContextManager::sanitize_text(c))
                        .collect(),
                })
                .collect(),
            ..self.clone()
        }
    }
}

/// Lifecycle state of a structured question asked by the Party Leader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestQuestionStatus {
    Open,
    Answered,
    Dismissed,
}

impl QuestQuestionStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Answered => "answered",
            Self::Dismissed => "dismissed",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "answered" => Self::Answered,
            "dismissed" => Self::Dismissed,
            _ => Self::Open,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuestQuestion {
    pub id: String,
    pub quest_id: String,
    pub question: String,
    #[serde(default)]
    pub options: Vec<String>,
    pub answer: Option<String>,
    pub status: QuestQuestionStatus,
    pub asked_by_session_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub answered_at: Option<DateTime<Utc>>,
}

impl QuestQuestion {
    pub fn new_open(
        quest_id: String,
        question: String,
        options: Vec<String>,
        asked_by_session_id: Option<String>,
    ) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            quest_id,
            question: ContextManager::sanitize_text(question.trim()),
            options: options
                .into_iter()
                .map(|o| ContextManager::sanitize_text(o.trim()))
                .filter(|o| !o.is_empty())
                .take(8)
                .collect(),
            answer: None,
            status: QuestQuestionStatus::Open,
            asked_by_session_id,
            created_at: Utc::now(),
            answered_at: None,
        }
    }
}

/// Kind of party roster change proposed by a Party Leader for explicit user approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartyMemberProposalKind {
    AddMember,
    UpdateMember,
}

impl PartyMemberProposalKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AddMember => "add_member",
            Self::UpdateMember => "update_member",
        }
    }
}

/// Outcome of recording a party member addition or permission/role change strictly as
/// a pending user-approval proposal (never mutating active runtime members or approved plans).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PartyMemberProposalResult {
    pub proposal_kind: PartyMemberProposalKind,
    pub plan: QuestPlan,
    pub quest_status: QuestStatus,
    pub proposed_member: PlannedPartyMember,
    pub previous_member: Option<PlannedPartyMember>,
    pub approval_question_id: Option<String>,
}

/// Updates applied to a Quest's structured definition (distinct from execution plans).
#[derive(Debug, Clone, Default)]
pub struct QuestDefinitionUpdate {
    pub title: Option<String>,
    pub goal: Option<String>,
    pub background: Option<String>,
    pub success_criteria: Option<Vec<String>>,
    pub constraints: Option<Vec<String>>,
    pub context_summary: Option<String>,
    pub context_sources: Option<Vec<String>>,
}

/// Selectable categories of knowledge that can be selectively inherited from an existing Quest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestInheritanceField {
    Background,
    Context,
    Artifacts,
    Decisions,
    UnresolvedItems,
    Constraints,
}

impl QuestInheritanceField {
    pub const ALL: [Self; 6] = [
        Self::Background,
        Self::Context,
        Self::Artifacts,
        Self::Decisions,
        Self::UnresolvedItems,
        Self::Constraints,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Context => "context",
            Self::Artifacts => "artifacts",
            Self::Decisions => "decisions",
            Self::UnresolvedItems => "unresolved_items",
            Self::Constraints => "constraints",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.as_str() == s.trim())
    }
}

/// Explicit opt-in flags determining which categories are carried over when creating
/// a child Quest from an existing parent Quest. Unchecked categories are never copied.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestInheritanceSelection {
    #[serde(default)]
    pub include_background: bool,
    #[serde(default)]
    pub include_context: bool,
    #[serde(default)]
    pub include_artifacts: bool,
    #[serde(default)]
    pub include_decisions: bool,
    #[serde(default)]
    pub include_unresolved_items: bool,
    #[serde(default)]
    pub include_constraints: bool,
}

impl QuestInheritanceSelection {
    pub fn selected_fields(&self) -> Vec<QuestInheritanceField> {
        let mut fields = Vec::new();
        if self.include_background {
            fields.push(QuestInheritanceField::Background);
        }
        if self.include_context {
            fields.push(QuestInheritanceField::Context);
        }
        if self.include_artifacts {
            fields.push(QuestInheritanceField::Artifacts);
        }
        if self.include_decisions {
            fields.push(QuestInheritanceField::Decisions);
        }
        if self.include_unresolved_items {
            fields.push(QuestInheritanceField::UnresolvedItems);
        }
        if self.include_constraints {
            fields.push(QuestInheritanceField::Constraints);
        }
        fields
    }
}

/// Preview snapshot of inheritable data extracted from a parent Quest and its latest Run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestInheritableSnapshot {
    pub parent_quest_id: String,
    pub parent_quest_title: String,
    #[serde(default)]
    pub background: String,
    #[serde(default)]
    pub context_summary: String,
    #[serde(default)]
    pub context_sources: Vec<String>,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub artifacts: Vec<TaskArtifact>,
    #[serde(default)]
    pub decisions: Vec<String>,
    #[serde(default)]
    pub unresolved_items: Vec<String>,
}

/// Request to create a new Quest in `Clarifying` state by selectively inheriting
/// chosen fields from an existing parent Quest within the same project.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuestInheritanceRequest {
    pub parent_quest_id: String,
    pub title: String,
    #[serde(default)]
    pub initial_request: String,
    #[serde(default)]
    pub selection: QuestInheritanceSelection,
    /// Optional explicit subset of artifacts to inherit when `selection.include_artifacts` is true.
    #[serde(default)]
    pub selected_artifacts: Option<Vec<TaskArtifact>>,
    /// Optional explicit subset of decisions to inherit when `selection.include_decisions` is true.
    #[serde(default)]
    pub selected_decisions: Option<Vec<String>>,
    /// Optional explicit subset of unresolved items to inherit when `selection.include_unresolved_items` is true.
    #[serde(default)]
    pub selected_unresolved_items: Option<Vec<String>>,
}

/// Materialized, sanitized fields to initialize a newly inherited child [`Quest`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InheritedQuestFields {
    pub title: String,
    pub initial_request: String,
    pub background: String,
    pub constraints: Vec<String>,
    pub context_summary: String,
    pub context_sources: Vec<String>,
    pub inherited_fields: Vec<String>,
}

/// Pure selective-inheritance builder. Copies ONLY the categories enabled in `request.selection`,
/// sanitizing every text field and artifact so secrets are never propagated to child Quests.
pub fn build_inherited_quest_fields(
    snapshot: &QuestInheritableSnapshot,
    request: &QuestInheritanceRequest,
) -> Result<InheritedQuestFields> {
    let title = ContextManager::sanitize_text(request.title.trim());
    if title.is_empty() {
        bail!("Inherited quest title must be non-empty");
    }
    let initial_request = ContextManager::sanitize_text(request.initial_request.trim());
    let sel = &request.selection;

    let background = if sel.include_background {
        ContextManager::sanitize_text(snapshot.background.trim())
    } else {
        String::new()
    };

    let constraints = if sel.include_constraints {
        snapshot
            .constraints
            .iter()
            .map(|c| ContextManager::sanitize_text(c.trim()))
            .filter(|c| !c.is_empty())
            .collect()
    } else {
        Vec::new()
    };

    let context_sources = if sel.include_context {
        snapshot
            .context_sources
            .iter()
            .map(|s| ContextManager::sanitize_text(s.trim()))
            .filter(|s| !s.is_empty())
            .collect()
    } else {
        Vec::new()
    };

    let mut summary_sections: Vec<String> = Vec::new();
    let parent_title = ContextManager::sanitize_text(snapshot.parent_quest_title.trim());

    if sel.include_context {
        let ctx = ContextManager::sanitize_text(snapshot.context_summary.trim());
        if !ctx.is_empty() {
            summary_sections.push(format!(
                "[Inherited Context from \"{parent_title}\"]\n{ctx}"
            ));
        }
    }

    if sel.include_artifacts {
        let raw_artifacts = request
            .selected_artifacts
            .as_deref()
            .unwrap_or(&snapshot.artifacts);
        let mut lines = Vec::new();
        for art in raw_artifacts {
            let clean = art.sanitized();
            if clean.label.is_empty() && clean.value.is_empty() {
                continue;
            }
            let loc = clean
                .workdir_path
                .as_deref()
                .map(|w| format!(" @ {w}"))
                .unwrap_or_default();
            let br = clean
                .branch_name
                .as_deref()
                .map(|b| format!(" [{b}]"))
                .unwrap_or_default();
            lines.push(format!(
                "- [{}] {}: {}{}{}",
                clean.kind.as_str(),
                clean.label,
                clean.value,
                loc,
                br
            ));
        }
        if !lines.is_empty() {
            summary_sections.push(format!("[Inherited Artifacts]\n{}", lines.join("\n")));
        }
    }

    if sel.include_decisions {
        let raw_decisions = request
            .selected_decisions
            .as_deref()
            .unwrap_or(&snapshot.decisions);
        let lines: Vec<String> = raw_decisions
            .iter()
            .map(|d| ContextManager::sanitize_text(d.trim()))
            .filter(|d| !d.is_empty())
            .map(|d| format!("- {d}"))
            .collect();
        if !lines.is_empty() {
            summary_sections.push(format!("[Inherited Decisions]\n{}", lines.join("\n")));
        }
    }

    if sel.include_unresolved_items {
        let raw_unresolved = request
            .selected_unresolved_items
            .as_deref()
            .unwrap_or(&snapshot.unresolved_items);
        let lines: Vec<String> = raw_unresolved
            .iter()
            .map(|u| ContextManager::sanitize_text(u.trim()))
            .filter(|u| !u.is_empty())
            .map(|u| format!("- {u}"))
            .collect();
        if !lines.is_empty() {
            summary_sections.push(format!(
                "[Inherited Unresolved Items]\n{}",
                lines.join("\n")
            ));
        }
    }

    let inherited_fields: Vec<String> = sel
        .selected_fields()
        .into_iter()
        .map(|f| f.as_str().to_string())
        .collect();

    Ok(InheritedQuestFields {
        title,
        initial_request,
        background,
        constraints,
        context_summary: summary_sections.join("\n\n"),
        context_sources,
        inherited_fields,
    })
}

/// Validates a proposed plan's party roster and task DAG:
/// - At least one party member and one task
/// - Unique non-empty member IDs and task IDs
/// - Every task's `assigned_member_id` references a member in `party_members`
/// - Every `depends_on` ID exists and is not a self-dependency
/// - Dependency graph is acyclic (verified via Kahn's topological sort)
/// - `can_run_parallel` consistency check (no duplicate dependencies)
pub fn validate_quest_plan(
    party_members: &[PlannedPartyMember],
    tasks: &[PlannedTask],
) -> Result<()> {
    if party_members.is_empty() {
        bail!("Quest plan must define at least one party member");
    }
    if tasks.is_empty() {
        bail!("Quest plan must define at least one task");
    }

    let mut member_ids = HashSet::new();
    for m in party_members {
        let mid = m.id.trim();
        if mid.is_empty() {
            bail!("Party member ID must be non-empty");
        }
        if mid != m.id {
            bail!(
                "Party member ID '{}' must not have leading or trailing whitespace",
                m.id
            );
        }
        if m.role.trim().is_empty() {
            bail!("Party member '{mid}' must have a non-empty role");
        }
        if !member_ids.insert(mid.to_string()) {
            bail!("Duplicate party member ID '{mid}'");
        }
    }

    let mut task_ids = HashSet::new();
    for t in tasks {
        let tid = t.id.trim();
        if tid.is_empty() {
            bail!("Task ID must be non-empty");
        }
        if tid != t.id {
            bail!(
                "Task ID '{}' must not have leading or trailing whitespace",
                t.id
            );
        }
        if t.title.trim().is_empty() {
            bail!("Task '{tid}' must have a non-empty title");
        }
        if !task_ids.insert(tid.to_string()) {
            bail!("Duplicate task ID '{tid}'");
        }
        let assignee = t.assigned_member_id.trim();
        if assignee != t.assigned_member_id || !member_ids.contains(assignee) {
            bail!(
                "Task '{tid}' references unknown or non-canonical party member '{}'",
                t.assigned_member_id
            );
        }
    }

    // Build adjacency list & in-degrees for cycle detection (Kahn's algorithm).
    let mut in_degree: HashMap<&str, usize> = tasks.iter().map(|t| (t.id.trim(), 0usize)).collect();
    let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();

    for t in tasks {
        let tid = t.id.trim();
        let mut seen_deps = HashSet::new();
        for dep in &t.depends_on {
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
                .ok_or_else(|| anyhow!("Internal DAG error"))? += 1;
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
        bail!("Quest plan contains a circular task dependency");
    }

    Ok(())
}

/// Validates legal Quest lifecycle transitions enforced by SAME Core.
/// Note: `Approved`, `Running`, and `Completed` require explicit user action
/// (or user-triggered lifecycle commands), never autonomous AI transitions.
pub fn validate_quest_status_transition(from: QuestStatus, to: QuestStatus) -> Result<()> {
    if from == to {
        return Ok(());
    }
    let allowed = match from {
        QuestStatus::Clarifying => matches!(
            to,
            QuestStatus::Planning
                | QuestStatus::AwaitingApproval
                | QuestStatus::Paused
                | QuestStatus::Archived
        ),
        QuestStatus::Planning => matches!(
            to,
            QuestStatus::Clarifying
                | QuestStatus::AwaitingApproval
                | QuestStatus::Paused
                | QuestStatus::Archived
        ),
        QuestStatus::AwaitingApproval => matches!(
            to,
            QuestStatus::Clarifying
                | QuestStatus::Planning
                | QuestStatus::Approved
                | QuestStatus::Paused
                | QuestStatus::Archived
        ),
        QuestStatus::Approved => matches!(
            to,
            QuestStatus::Clarifying
                | QuestStatus::Planning
                | QuestStatus::AwaitingApproval
                | QuestStatus::Running
                | QuestStatus::Paused
                | QuestStatus::Archived
        ),
        QuestStatus::Running => matches!(
            to,
            QuestStatus::AwaitingCompletion | QuestStatus::Paused | QuestStatus::Archived
        ),
        QuestStatus::AwaitingCompletion => matches!(
            to,
            QuestStatus::Completed
                | QuestStatus::Approved
                | QuestStatus::Running
                | QuestStatus::Paused
                | QuestStatus::Archived
        ),
        // Legacy quests created prior to Phase 3 start as `Active`.
        QuestStatus::Active => matches!(
            to,
            QuestStatus::Clarifying
                | QuestStatus::Planning
                | QuestStatus::AwaitingApproval
                | QuestStatus::Paused
                | QuestStatus::Completed
                | QuestStatus::Archived
        ),
        QuestStatus::Paused => matches!(
            to,
            QuestStatus::Clarifying
                | QuestStatus::Planning
                | QuestStatus::AwaitingApproval
                | QuestStatus::Approved
                | QuestStatus::Running
                | QuestStatus::Active
                | QuestStatus::Archived
        ),
        QuestStatus::Completed => matches!(to, QuestStatus::Archived),
        QuestStatus::Archived => false,
    };
    if !allowed {
        bail!(
            "Invalid quest status transition: '{}' -> '{}'",
            from.as_str(),
            to.as_str()
        );
    }
    Ok(())
}

/// Builds the Party Leader context block injected on Leader session start,
/// provider/model switch, or Leader handover.
pub struct QuestContextBuilder;

impl QuestContextBuilder {
    pub fn build_leader_context(
        quest: &Quest,
        latest_plan: Option<&QuestPlan>,
        questions: &[QuestQuestion],
        read_only: bool,
    ) -> String {
        let mut out = String::new();
        out.push_str("<same_quest_context>\n");
        out.push_str(&format!(
            "Quest ID: {}\nTitle: {}\nStatus: {}\n",
            quest.id,
            escape_quest_delimiters(&ContextManager::sanitize_text(&quest.title)),
            quest.status.as_str(),
        ));
        if let Some(ref parent_id) = quest.parent_quest_id {
            let fields_note = if quest.inherited_fields.is_empty() {
                String::new()
            } else {
                format!(
                    " (inherited: {})",
                    quest
                        .inherited_fields
                        .iter()
                        .map(|f| escape_quest_delimiters(f))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            out.push_str(&format!(
                "Inherited From Quest ID: {}{}\n",
                escape_quest_delimiters(parent_id),
                fields_note,
            ));
        }
        if !quest.initial_request.trim().is_empty() {
            out.push_str(&format!(
                "Initial User Request: {}\n",
                escape_quest_delimiters(&ContextManager::sanitize_text(&quest.initial_request))
            ));
        }
        if !quest.goal.trim().is_empty() {
            out.push_str(&format!(
                "Clarified Objective: {}\n",
                escape_quest_delimiters(&ContextManager::sanitize_text(&quest.goal))
            ));
        }
        if !quest.background.trim().is_empty() {
            out.push_str(&format!(
                "Background: {}\n",
                escape_quest_delimiters(&ContextManager::sanitize_text(&quest.background))
            ));
        }
        if !quest.success_criteria.is_empty() {
            out.push_str("Success Criteria:\n");
            for item in &quest.success_criteria {
                out.push_str(&format!(
                    "- {}\n",
                    escape_quest_delimiters(&ContextManager::sanitize_text(item))
                ));
            }
        }
        if !quest.constraints.is_empty() {
            out.push_str("Constraints:\n");
            for item in &quest.constraints {
                out.push_str(&format!(
                    "- {}\n",
                    escape_quest_delimiters(&ContextManager::sanitize_text(item))
                ));
            }
        }
        if !quest.context_summary.trim().is_empty() {
            out.push_str(&format!(
                "Collected Context Summary:\n{}\n",
                escape_quest_delimiters(&ContextManager::sanitize_text(&quest.context_summary))
            ));
        }
        if !quest.context_sources.is_empty() {
            out.push_str("Collected Sources:\n");
            for src in &quest.context_sources {
                out.push_str(&format!(
                    "- {}\n",
                    escape_quest_delimiters(&ContextManager::sanitize_text(src))
                ));
            }
        }

        if let Some(plan) = latest_plan {
            let clean = plan.sanitized();
            out.push_str(&format!(
                "\nLatest Execution Plan (rev v{} | status={}):\nSummary: {}\n",
                clean.revision,
                clean.status.as_str(),
                escape_quest_delimiters(&clean.summary),
            ));
            out.push_str("Planned Party Members:\n");
            for m in &clean.party_members {
                let model_info = match (&m.provider_id, &m.model) {
                    (Some(p), Some(md)) => format!(
                        " [{}/{}]",
                        escape_quest_delimiters(p),
                        escape_quest_delimiters(md)
                    ),
                    (Some(p), None) => format!(" [{}]", escape_quest_delimiters(p)),
                    _ => String::new(),
                };
                out.push_str(&format!(
                    "- {} ({}): {}{}\n",
                    escape_quest_delimiters(&m.id),
                    escape_quest_delimiters(&m.role),
                    escape_quest_delimiters(&m.name),
                    model_info,
                ));
            }
            out.push_str("Planned Tasks:\n");
            for t in &clean.tasks {
                let deps = if t.depends_on.is_empty() {
                    "none".to_string()
                } else {
                    t.depends_on
                        .iter()
                        .map(|d| escape_quest_delimiters(d))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                out.push_str(&format!(
                    "- {} [member={} | parallel={} | deps={}]: {}\n",
                    escape_quest_delimiters(&t.id),
                    escape_quest_delimiters(&t.assigned_member_id),
                    t.can_run_parallel,
                    deps,
                    escape_quest_delimiters(&t.title),
                ));
            }
        } else {
            out.push_str("\nLatest Execution Plan: (none yet)\n");
        }

        let open_qs: Vec<&QuestQuestion> = questions
            .iter()
            .filter(|q| q.status == QuestQuestionStatus::Open)
            .collect();
        let answered_qs: Vec<&QuestQuestion> = questions
            .iter()
            .filter(|q| q.status == QuestQuestionStatus::Answered)
            .collect();
        let dismissed_qs: Vec<&QuestQuestion> = questions
            .iter()
            .filter(|q| q.status == QuestQuestionStatus::Dismissed)
            .collect();
        if !answered_qs.is_empty() {
            out.push_str("\nAnswered Clarifying Questions:\n");
            for q in answered_qs {
                out.push_str(&format!(
                    "- Q: {} -> A: {}\n",
                    escape_quest_delimiters(&ContextManager::sanitize_text(&q.question)),
                    escape_quest_delimiters(&ContextManager::sanitize_text(
                        q.answer.as_deref().unwrap_or("")
                    )),
                ));
            }
        }
        if !dismissed_qs.is_empty() {
            out.push_str(
                "\nDismissed / Skipped Questions (user chose to skip; do not ask again):\n",
            );
            for q in dismissed_qs {
                out.push_str(&format!(
                    "- [id={}] {}\n",
                    escape_quest_delimiters(&q.id),
                    escape_quest_delimiters(&ContextManager::sanitize_text(&q.question)),
                ));
            }
        }
        if !open_qs.is_empty() {
            out.push_str("\nOpen Unanswered Questions:\n");
            for q in open_qs {
                out.push_str(&format!(
                    "- [id={}] {}\n",
                    escape_quest_delimiters(&q.id),
                    escape_quest_delimiters(&ContextManager::sanitize_text(&q.question)),
                ));
            }
        }
        out.push_str("</same_quest_context>\n");

        if read_only {
            out.push_str(
                "[SAME Party Leader Guidance]\n\
                 - You are the Party Leader for this quest, currently in Read Only mode (workspace file edits and quest/party mutation tools are disabled; investigative/analysis commands require explicit user confirmation).\n\
                 - NEVER directly edit files, write implementation code, or run modifying shell commands; always delegate work to approved Party Members via `task_create` / `party_send_message` (or request new members/permissions via `party_propose_member`) when coordination tools are enabled.\n\
                 - Use `quest_get`, `party_get_status`, and `memory_search` to inspect context and advise the user.\n\n",
            );
        } else {
            out.push_str(
                "[SAME Party Leader Guidance]\n\
                 - **Read Only (Delegation-Only) Mode**: You ALWAYS run in Read Only mode on the workspace. NEVER directly edit files, write implementation code, or run modifying shell commands yourself (non-modifying investigation/analysis commands may be requested with explicit user confirmation). Always delegate implementation, code edits, and verification work to approved Party Members via `task_create` / `party_send_message` (if a new member or permission expansion is needed, propose via `party_propose_member`).\n\
                 - Understand the user's true underlying objective (distinguish goal from proposed means) and suggest better alternatives when helpful.\n\
                 - Check Project Memory (`memory_search` / `memory_list`) and permitted project files for context before asking questions; avoid repetitive or unnecessary questioning.\n\
                 - During planning: record clarified objective, background, success criteria, constraints, and collected context/sources via `quest_update_objective`, use `quest_request_input` when user decisions are needed, and call `quest_propose_plan` once aligned.\n\
                 - During an active approved run: inspect live progress via `party_get_status`; autonomously adjust/reassign/retry/cancel tasks within the approved party roster (`task_create`, `task_update`, `task_cancel`) and guide existing approved members (`party_send_message`).\n\
                 - User approval is mandatory for: adding new members or expanding permissions (`party_propose_member` / `quest_propose_plan`), changing objective/constraints during execution (`quest_update_objective` records a pending approval request), Quest Clear (`quest_submit_evaluation` -> `AwaitingCompletion`), and activating Project Memory (`memory_propose`).\n\n",
            );
        }
        out
    }
}

fn escape_quest_delimiters(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let lower = input.to_ascii_lowercase();
    let bytes = input.as_bytes();
    let lower_bytes = lower.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if lower_bytes[i..].starts_with(b"</same_quest_context") {
            out.push_str("&lt;/same_quest_context");
            i += b"</same_quest_context".len();
        } else if lower_bytes[i..].starts_with(b"<same_quest_context") {
            out.push_str("&lt;same_quest_context");
            i += b"<same_quest_context".len();
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}
