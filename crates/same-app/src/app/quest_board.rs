//! Dedicated Quest Board workspace view: provides a full-width operational view of
//! Quests across five switchable perspectives plus Quest Clear & Selective Inheritance flows:
//! 1. Kanban board (Pending / Ready / Running / Blocked / Completed / Failed + live inspector)
//! 2. Dependency Graph (DAG stages with upstream/downstream highlighting + live inspector)
//! 3. Execution Timeline (clickable attempt span bars + full event/instruction stream)
//! 4. Artifacts (aggregated deliverables with kind filter, session jump & file/copy actions)
//! 5. Party & Quota Summary (Party Leader + live member interventions + provider quota & token stats)

use super::quest::{
    approval_mode_short, compute_quest_priority_summary, quest_status_badge_label,
};
use super::runtime::inspect_member_worktree_summary;
use super::token_stats::{fmt_tokens, period_label, PERIODS as STATS_PERIODS};
use super::usage::{fmt_duration, fmt_pct, local_time, QUOTA_REFRESH_SOON};
use super::{MainView, NoteKind, SameAppView};
use crate::i18n::t;
use crate::theme::{accent, accent_text, status_amber, status_green, status_red};
use crate::workspace_fs::reveal_in_file_manager;
use chrono::{DateTime, Utc};
use gpui::{
    div, prelude::FluentBuilder as _, px, relative, AnyElement, AppContext as _, ClipboardItem,
    Context, Div, Entity, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _, Theme,
};
use same_core::{
    InstructionSender, Language, LeaderEvent, MemberInstruction, PartyMemberRuntime,
    PartyMemberStatus, PlannedPartyMember, Quest, QuestCompletionReport,
    QuestCompletionReportInput, QuestInheritableSnapshot, QuestInheritanceRequest,
    QuestInheritanceSelection, QuestPlan, QuestPlanStatus, QuestQuestion, QuestQuestionStatus,
    QuestRun, QuestRunStatus, QuestStatus, QuestTaskRuntime, QuestTaskStatus, QuotaReport,
    StatsReport, TaskArtifact, TaskArtifactKind, TaskAttempt, TaskAttemptStatus, TaskFailureKind,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QuestBoardTab {
    Kanban,
    Dag,
    Timeline,
    Artifacts,
    PartyQuota,
}

impl QuestBoardTab {
    pub(super) const ALL: [QuestBoardTab; 5] = [
        QuestBoardTab::Kanban,
        QuestBoardTab::Dag,
        QuestBoardTab::Timeline,
        QuestBoardTab::Artifacts,
        QuestBoardTab::PartyQuota,
    ];

    pub(super) fn label(self, lang: Language) -> &'static str {
        match self {
            QuestBoardTab::Kanban => t(lang, "カンバン", "Kanban"),
            QuestBoardTab::Dag => t(lang, "依存グラフ (DAG)", "Dependency Graph"),
            QuestBoardTab::Timeline => t(lang, "タイムライン", "Timeline"),
            QuestBoardTab::Artifacts => t(lang, "成果物", "Artifacts"),
            QuestBoardTab::PartyQuota => t(lang, "パーティ & 利用枠", "Party & Quota"),
        }
    }

    fn id_suffix(self) -> &'static str {
        match self {
            QuestBoardTab::Kanban => "kanban",
            QuestBoardTab::Dag => "dag",
            QuestBoardTab::Timeline => "timeline",
            QuestBoardTab::Artifacts => "artifacts",
            QuestBoardTab::PartyQuota => "party-quota",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QuestBoardOverlay {
    None,
    ClearConfirmation,
    InheritQuest,
}

#[derive(Debug, Clone)]
pub(super) struct QuestClearDraft {
    pub quest_id: String,
    pub criteria_checked: Vec<bool>,
    pub extract_memory: bool,
}

#[derive(Debug, Clone)]
pub(super) struct QuestInheritDraft {
    pub parent_quest_id: String,
    pub snapshot: QuestInheritableSnapshot,
    pub selection: QuestInheritanceSelection,
    pub selected_artifact_flags: Vec<bool>,
    pub selected_decision_flags: Vec<bool>,
    pub selected_unresolved_flags: Vec<bool>,
    pub error: Option<String>,
}

impl QuestInheritDraft {
    fn from_snapshot(snapshot: QuestInheritableSnapshot) -> Self {
        let has_bg = !snapshot.background.trim().is_empty();
        let has_ctx =
            !snapshot.context_summary.trim().is_empty() || !snapshot.context_sources.is_empty();
        let has_art = !snapshot.artifacts.is_empty();
        let has_dec = !snapshot.decisions.is_empty();
        let has_unres = !snapshot.unresolved_items.is_empty();
        let has_cons = !snapshot.constraints.is_empty();
        let art_len = snapshot.artifacts.len();
        let dec_len = snapshot.decisions.len();
        let unres_len = snapshot.unresolved_items.len();
        Self {
            parent_quest_id: snapshot.parent_quest_id.clone(),
            snapshot,
            selection: QuestInheritanceSelection {
                include_background: has_bg,
                include_context: has_ctx,
                include_artifacts: has_art,
                include_decisions: has_dec,
                include_unresolved_items: has_unres,
                include_constraints: has_cons,
            },
            selected_artifact_flags: vec![true; art_len],
            selected_decision_flags: vec![true; dec_len],
            selected_unresolved_flags: vec![true; unres_len],
            error: None,
        }
    }

    fn set_all(&mut self, checked: bool) {
        self.selection.include_background = checked && !self.snapshot.background.trim().is_empty();
        self.selection.include_context = checked
            && (!self.snapshot.context_summary.trim().is_empty()
                || !self.snapshot.context_sources.is_empty());
        self.selection.include_artifacts = checked && !self.snapshot.artifacts.is_empty();
        self.selection.include_decisions = checked && !self.snapshot.decisions.is_empty();
        self.selection.include_unresolved_items =
            checked && !self.snapshot.unresolved_items.is_empty();
        self.selection.include_constraints = checked && !self.snapshot.constraints.is_empty();
        self.selected_artifact_flags.fill(checked);
        self.selected_decision_flags.fill(checked);
        self.selected_unresolved_flags.fill(checked);
    }
}

pub(super) struct QuestBoardUiState {
    pub viewing_project_id: Option<String>,
    pub selected_quest_id: Option<String>,
    pub active_tab: QuestBoardTab,
    pub overlay: QuestBoardOverlay,
    /// Selected task's `planned_task_id` (shared across Kanban and DAG views).
    pub selected_task_id: Option<String>,
    pub artifact_kind_filter: Option<TaskArtifactKind>,
    pub timeline_category_filter: Option<TimelineCategory>,

    // Cached snapshot from SQLite so render never performs synchronous DB queries per frame.
    pub quests: Vec<Quest>,
    pub latest_plan: Option<QuestPlan>,
    pub questions: Vec<QuestQuestion>,
    pub latest_run: Option<QuestRun>,
    pub run_members: Vec<PartyMemberRuntime>,
    pub run_tasks: Vec<QuestTaskRuntime>,
    pub run_attempts: Vec<TaskAttempt>,
    pub leader_events: Vec<LeaderEvent>,
    pub pending_leader_events: Vec<LeaderEvent>,
    pub run_instructions: Vec<MemberInstruction>,
    pub pending_memory_proposals_count: usize,
    /// Cached recent messages of the selected Quest's Party Leader session for the collapsible
    /// right-hand Party Leader live chat pane (so render never hits SQLite per frame).
    pub leader_messages: Vec<same_core::Message>,

    // 3-pane & view toggles
    pub leader_pane_open: bool,
    pub leader_chat_input: Entity<InputState>,
    pub party_compact_mode: bool,

    // Live intervention & lifecycle UI state
    pub answering_question_id: Option<String>,
    pub question_answer_input: Entity<InputState>,
    /// `None` = closed, `Some(None)` = Leader, `Some(Some(member_id))` = Member.
    pub instruction_target: Option<Option<String>>,
    pub instruction_task_id: Option<String>,
    pub instruction_input: Entity<InputState>,
    pub editing_member_model_id: Option<String>,
    pub member_model_input: Entity<InputState>,
    pub clear_draft: Option<QuestClearDraft>,
    pub clear_summary_input: Entity<InputState>,
    pub inherit_draft: Option<QuestInheritDraft>,
    pub inherit_title_input: Entity<InputState>,
    pub inherit_request_input: Entity<InputState>,
}

impl QuestBoardUiState {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SameAppView>) -> Self {
        let question_answer_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("回答を入力... / Type your answer...")
        });
        let instruction_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("追加指示を入力... / Type additional instruction...")
        });
        let member_model_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("モデル名 (空で既定) / Model (empty = default)")
        });
        let clear_summary_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("最終完了サマリーを入力・編集... / Edit final completion summary...")
        });
        let inherit_title_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("新しいクエスト名 / New Quest title")
        });
        let inherit_request_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("今回の目的・初期依頼 (任意) / New goal or initial request (optional)")
        });
        let leader_chat_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Party Leader へメッセージ... / Message Party Leader...")
        });
        Self {
            viewing_project_id: None,
            selected_quest_id: None,
            active_tab: QuestBoardTab::Kanban,
            overlay: QuestBoardOverlay::None,
            selected_task_id: None,
            artifact_kind_filter: None,
            timeline_category_filter: None,
            quests: Vec::new(),
            latest_plan: None,
            questions: Vec::new(),
            latest_run: None,
            run_members: Vec::new(),
            run_tasks: Vec::new(),
            run_attempts: Vec::new(),
            leader_events: Vec::new(),
            pending_leader_events: Vec::new(),
            run_instructions: Vec::new(),
            pending_memory_proposals_count: 0,
            leader_messages: Vec::new(),
            leader_pane_open: true,
            leader_chat_input,
            party_compact_mode: false,
            answering_question_id: None,
            question_answer_input,
            instruction_target: None,
            instruction_task_id: None,
            instruction_input,
            editing_member_model_id: None,
            member_model_input,
            clear_draft: None,
            clear_summary_input,
            inherit_draft: None,
            inherit_title_input,
            inherit_request_input,
        }
    }

    fn clear_quest_details(&mut self) {
        self.latest_plan = None;
        self.questions.clear();
        self.latest_run = None;
        self.run_members.clear();
        self.run_tasks.clear();
        self.run_attempts.clear();
        self.leader_events.clear();
        self.pending_leader_events.clear();
        self.run_instructions.clear();
        self.leader_messages.clear();
        self.selected_task_id = None;
        self.answering_question_id = None;
        self.instruction_target = None;
        self.instruction_task_id = None;
        self.editing_member_model_id = None;
    }

    pub(super) fn dismiss_active_overlay(&mut self) -> bool {
        if self.overlay != QuestBoardOverlay::None {
            self.overlay = QuestBoardOverlay::None;
            self.clear_draft = None;
            self.inherit_draft = None;
            return true;
        }
        if self.instruction_target.take().is_some() {
            self.instruction_task_id = None;
            return true;
        }
        if self.editing_member_model_id.take().is_some() {
            return true;
        }
        if self.answering_question_id.take().is_some() {
            return true;
        }
        false
    }
}

/// Unified task representation for Quest Board views, supporting both live runtime tasks
/// and pre-execution planned tasks from `QuestPlan`.
#[derive(Debug, Clone)]
struct BoardTaskItem {
    planned_id: String,
    runtime_id: Option<String>,
    title: String,
    description: String,
    assigned_party_member_id: Option<String>,
    assignee_label: String,
    assignee_session_id: Option<String>,
    depends_on: Vec<String>,
    can_run_parallel: bool,
    acceptance_criteria: Vec<String>,
    status: Option<QuestTaskStatus>,
    failure_kind: Option<TaskFailureKind>,
    attempt_count: u32,
    max_retries: u32,
    artifact_count: usize,
    result_summary: Option<String>,
    blocker_reason: Option<String>,
    error: Option<String>,
    progress_notes: Vec<String>,
    can_dispatch_ready: bool,
    can_retry_task: bool,
    can_cancel_task: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum KanbanColumn {
    Pending,
    Working,
    Blocked,
    Done,
}

impl KanbanColumn {
    const ALL: [KanbanColumn; 4] = [
        KanbanColumn::Pending,
        KanbanColumn::Working,
        KanbanColumn::Blocked,
        KanbanColumn::Done,
    ];

    fn from_status(status: Option<QuestTaskStatus>) -> Self {
        match status {
            None | Some(QuestTaskStatus::Pending) | Some(QuestTaskStatus::Ready) => Self::Pending,
            Some(QuestTaskStatus::Running) | Some(QuestTaskStatus::CompletionReported) => {
                Self::Working
            }
            Some(QuestTaskStatus::Blocked)
            | Some(QuestTaskStatus::Interrupted)
            | Some(QuestTaskStatus::Failed) => Self::Blocked,
            Some(QuestTaskStatus::Completed) | Some(QuestTaskStatus::Cancelled) => Self::Done,
        }
    }

    fn title(self, lang: Language) -> &'static str {
        match self {
            Self::Pending => t(lang, "Pending（待機）", "Pending"),
            Self::Working => t(lang, "Working（作業中）", "Working"),
            Self::Blocked => t(lang, "Blocked（要確認）", "Blocked"),
            Self::Done => t(lang, "Done（完了）", "Done"),
        }
    }

    fn color(self, theme: &Theme) -> Hsla {
        match self {
            Self::Pending => theme.muted_foreground,
            Self::Working => accent_text().into(),
            Self::Blocked => status_amber().into(),
            Self::Done => status_green().into(),
        }
    }
}

#[derive(Debug, Clone)]
struct DagNode {
    task: BoardTaskItem,
    dependents: Vec<String>,
}

/// Computes topological stages (longest-path depth from prerequisites) for a list of tasks.
/// Handles missing dependencies or malformed cycles safely without panicking or looping forever.
fn compute_dag_layers(tasks: &[BoardTaskItem]) -> Vec<Vec<DagNode>> {
    if tasks.is_empty() {
        return Vec::new();
    }
    let id_set: HashSet<&str> = tasks.iter().map(|t| t.planned_id.as_str()).collect();
    let mut deps_map: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut dependents_map: HashMap<&str, Vec<String>> = HashMap::new();

    for t in tasks {
        let valid_deps: Vec<&str> = t
            .depends_on
            .iter()
            .map(String::as_str)
            .filter(|d| *d != t.planned_id.as_str() && id_set.contains(d))
            .collect();
        for &d in &valid_deps {
            dependents_map
                .entry(d)
                .or_default()
                .push(t.planned_id.clone());
        }
        deps_map.insert(t.planned_id.as_str(), valid_deps);
    }

    fn compute_depth<'a>(
        id: &'a str,
        deps_map: &HashMap<&'a str, Vec<&'a str>>,
        memo: &mut HashMap<&'a str, usize>,
        visiting: &mut HashSet<&'a str>,
    ) -> usize {
        if let Some(&d) = memo.get(id) {
            return d;
        }
        if !visiting.insert(id) {
            return 0;
        }
        let depth = deps_map
            .get(id)
            .map(|deps| {
                deps.iter()
                    .map(|dep| compute_depth(dep, deps_map, memo, visiting) + 1)
                    .max()
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        visiting.remove(id);
        memo.insert(id, depth);
        depth
    }

    let mut memo: HashMap<&str, usize> = HashMap::new();
    let mut visiting: HashSet<&str> = HashSet::new();
    let mut max_stage = 0usize;

    for t in tasks {
        let stage = compute_depth(t.planned_id.as_str(), &deps_map, &mut memo, &mut visiting);
        max_stage = max_stage.max(stage);
    }

    let mut layers: Vec<Vec<DagNode>> = vec![Vec::new(); max_stage + 1];
    for t in tasks {
        let stage = memo.get(t.planned_id.as_str()).copied().unwrap_or(0);
        let dependents = dependents_map
            .get(t.planned_id.as_str())
            .cloned()
            .unwrap_or_default();
        layers[stage].push(DagNode {
            task: t.clone(),
            dependents,
        });
    }
    layers
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TimelineCategory {
    Milestone,
    Attempt,
    LeaderEvent,
    Instruction,
    Question,
}

#[derive(Debug, Clone)]
struct TimelineEntry {
    at: DateTime<Utc>,
    category: TimelineCategory,
    title: String,
    detail: Option<String>,
    status_label: String,
    duration_secs: Option<i64>,
    session_id: Option<String>,
    tone: TimelineTone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimelineTone {
    Neutral,
    Accent,
    Success,
    Warning,
    Danger,
}

#[derive(Debug, Clone)]
struct AttemptSpan {
    task_label: String,
    member_label: String,
    session_id: String,
    attempt_number: u32,
    status: TaskAttemptStatus,
    start_ratio: f32,
    width_ratio: f32,
    duration_secs: i64,
}

#[derive(Debug, Clone)]
struct BoardArtifactEntry {
    kind: TaskArtifactKind,
    label: String,
    value: String,
    task_planned_id: String,
    task_title: String,
    member_label: String,
    session_id: Option<String>,
    workdir_path: Option<String>,
    branch_name: Option<String>,
}

fn is_member_proposal_plan(plan: &QuestPlan) -> bool {
    plan.summary.starts_with("[Member Proposal]")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProposedMemberDiff {
    Added,
    Modified,
    Unchanged,
}

fn diff_proposed_member(
    candidate: &PlannedPartyMember,
    run_members: &[PartyMemberRuntime],
) -> ProposedMemberDiff {
    if run_members.is_empty() {
        return ProposedMemberDiff::Unchanged;
    }
    let Some(existing) = run_members
        .iter()
        .find(|m| m.planned_member_id == candidate.id)
    else {
        return ProposedMemberDiff::Added;
    };
    if existing.name != candidate.name
        || existing.role != candidate.role
        || existing.approval_mode != candidate.approval_mode
        || existing.skills != candidate.skills
        || existing.constraints != candidate.constraints
        || existing.provider_id != candidate.provider_id
        || existing.model != candidate.model
    {
        ProposedMemberDiff::Modified
    } else {
        ProposedMemberDiff::Unchanged
    }
}

/// Pure builder assembling a [`QuestCompletionReportInput`] from the Clear Confirmation form,
/// preserving the Party Leader's structured report fields while applying the user's edited
/// final summary and verified success criteria checklist.
fn build_completion_report_input_from_draft(
    quest: &Quest,
    existing_report: Option<&QuestCompletionReport>,
    edited_summary: &str,
    criteria_checked: &[bool],
    fallback_artifacts: &[TaskArtifact],
) -> QuestCompletionReportInput {
    let mut input = if let Some(rep) = existing_report {
        QuestCompletionReportInput {
            summary: rep.summary.clone(),
            outcomes: rep.outcomes.clone(),
            artifacts: rep.artifacts.clone(),
            decisions: rep.decisions.clone(),
            lessons_learned: rep.lessons_learned.clone(),
            unresolved_items: rep.unresolved_items.clone(),
            criteria_verified: rep.criteria_verified.clone(),
            ready_for_completion: true,
        }
    } else {
        QuestCompletionReportInput {
            ready_for_completion: true,
            ..Default::default()
        }
    };

    let trimmed = edited_summary.trim();
    if !trimmed.is_empty() {
        input.summary = trimmed.to_string();
    }

    if !quest.success_criteria.is_empty() {
        let checked_items: Vec<String> = quest
            .success_criteria
            .iter()
            .enumerate()
            .filter(|&(i, _)| criteria_checked.get(i).copied().unwrap_or(false))
            .map(|(_, crit)| crit.clone())
            .collect();
        if !checked_items.is_empty() {
            input.criteria_verified = checked_items;
        }
    }

    if input.artifacts.is_empty() && !fallback_artifacts.is_empty() {
        input.artifacts = fallback_artifacts.to_vec();
    }
    input
}

/// Pure builder converting a [`QuestInheritDraft`] and user inputs into a strict opt-in
/// [`QuestInheritanceRequest`], guaranteeing unchecked categories and unchecked items are omitted.
fn build_inheritance_request_from_draft(
    draft: &QuestInheritDraft,
    title: &str,
    initial_request: &str,
) -> QuestInheritanceRequest {
    let selected_artifacts = if draft.selection.include_artifacts {
        let items: Vec<TaskArtifact> = draft
            .snapshot
            .artifacts
            .iter()
            .enumerate()
            .filter(|&(i, _)| draft.selected_artifact_flags.get(i).copied().unwrap_or(true))
            .map(|(_, art)| art.clone())
            .collect();
        Some(items)
    } else {
        None
    };

    let selected_decisions = if draft.selection.include_decisions {
        let items: Vec<String> = draft
            .snapshot
            .decisions
            .iter()
            .enumerate()
            .filter(|&(i, _)| draft.selected_decision_flags.get(i).copied().unwrap_or(true))
            .map(|(_, d)| d.clone())
            .collect();
        Some(items)
    } else {
        None
    };

    let selected_unresolved_items = if draft.selection.include_unresolved_items {
        let items: Vec<String> = draft
            .snapshot
            .unresolved_items
            .iter()
            .enumerate()
            .filter(|&(i, _)| {
                draft
                    .selected_unresolved_flags
                    .get(i)
                    .copied()
                    .unwrap_or(true)
            })
            .map(|(_, u)| u.clone())
            .collect();
        Some(items)
    } else {
        None
    };

    let mut selection = draft.selection.clone();
    if selected_artifacts.as_ref().is_some_and(Vec::is_empty) {
        selection.include_artifacts = false;
    }
    if selected_decisions.as_ref().is_some_and(Vec::is_empty) {
        selection.include_decisions = false;
    }
    if selected_unresolved_items.as_ref().is_some_and(Vec::is_empty) {
        selection.include_unresolved_items = false;
    }

    QuestInheritanceRequest {
        parent_quest_id: draft.parent_quest_id.clone(),
        title: title.trim().to_string(),
        initial_request: initial_request.trim().to_string(),
        selection,
        selected_artifacts,
        selected_decisions,
        selected_unresolved_items,
    }
}

fn fmt_elapsed_duration(secs: i64, lang: Language) -> String {
    let s = secs.max(0);
    let h = s / 3600;
    let m = (s % 3600) / 60;
    let rem_s = s % 60;
    if h > 0 {
        match lang {
            Language::Ja => format!("{h}時間{m}分"),
            Language::En => format!("{h}h {m}m"),
        }
    } else if m > 0 {
        match lang {
            Language::Ja => format!("{m}分{rem_s}秒"),
            Language::En => format!("{m}m {rem_s}s"),
        }
    } else {
        match lang {
            Language::Ja => format!("{rem_s}秒"),
            Language::En => format!("{rem_s}s"),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_timeline_entries(
    quest: &Quest,
    latest_plan: Option<&QuestPlan>,
    latest_run: Option<&QuestRun>,
    tasks: &[QuestTaskRuntime],
    members: &[PartyMemberRuntime],
    attempts: &[TaskAttempt],
    leader_events: &[LeaderEvent],
    instructions: &[MemberInstruction],
    questions: &[QuestQuestion],
    lang: Language,
) -> Vec<TimelineEntry> {
    let mut entries = Vec::new();
    let task_by_id: HashMap<&str, &QuestTaskRuntime> =
        tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let member_by_id: HashMap<&str, &PartyMemberRuntime> =
        members.iter().map(|m| (m.id.as_str(), m)).collect();

    entries.push(TimelineEntry {
        at: quest.created_at,
        category: TimelineCategory::Milestone,
        title: t(lang, "クエストを作成", "Quest created").to_string(),
        detail: (!quest.goal.is_empty()).then(|| quest.goal.clone()),
        status_label: "quest".to_string(),
        duration_secs: None,
        session_id: quest.leader_session_id.clone(),
        tone: TimelineTone::Neutral,
    });

    if let Some(plan) = latest_plan {
        entries.push(TimelineEntry {
            at: plan.created_at,
            category: TimelineCategory::Milestone,
            title: format!(
                "{} v{}",
                if is_member_proposal_plan(plan) {
                    t(lang, "メンバー / 権限変更を提案", "Member change proposed")
                } else {
                    t(lang, "実行計画を提案", "Execution plan proposed")
                },
                plan.revision
            ),
            detail: (!plan.summary.is_empty()).then(|| plan.summary.clone()),
            status_label: plan.status.as_str().to_string(),
            duration_secs: None,
            session_id: plan
                .created_by_session_id
                .clone()
                .or_else(|| quest.leader_session_id.clone()),
            tone: TimelineTone::Accent,
        });
        if let Some(approved_at) = plan.approved_at {
            entries.push(TimelineEntry {
                at: approved_at,
                category: TimelineCategory::Milestone,
                title: format!(
                    "{} v{}",
                    t(lang, "実行計画を承認", "Execution plan approved"),
                    plan.revision
                ),
                detail: Some(format!(
                    "{} {} · {} {}",
                    plan.party_members.len(),
                    t(lang, "メンバー", "members"),
                    plan.tasks.len(),
                    t(lang, "タスク", "tasks"),
                )),
                status_label: "approved".to_string(),
                duration_secs: None,
                session_id: quest.leader_session_id.clone(),
                tone: TimelineTone::Success,
            });
        }
    }

    for q in questions {
        entries.push(TimelineEntry {
            at: q.created_at,
            category: TimelineCategory::Question,
            title: q.question.clone(),
            detail: q.answer.clone(),
            status_label: q.status.as_str().to_string(),
            duration_secs: q
                .answered_at
                .map(|ans_at| (ans_at - q.created_at).num_seconds().max(0)),
            session_id: q
                .asked_by_session_id
                .clone()
                .or_else(|| quest.leader_session_id.clone()),
            tone: match q.status {
                QuestQuestionStatus::Open => TimelineTone::Warning,
                QuestQuestionStatus::Answered => TimelineTone::Success,
                QuestQuestionStatus::Dismissed => TimelineTone::Neutral,
            },
        });
    }

    if let Some(run) = latest_run {
        entries.push(TimelineEntry {
            at: run.started_at,
            category: TimelineCategory::Milestone,
            title: format!(
                "{} (plan v{})",
                t(lang, "パーティ実行を開始", "Party execution started"),
                run.plan_revision
            ),
            detail: run
                .base_commit
                .as_deref()
                .map(|c| format!("base commit {}", &c[..c.len().min(7)])),
            status_label: run.status.as_str().to_string(),
            duration_secs: run
                .finished_at
                .map(|f| (f - run.started_at).num_seconds().max(0)),
            session_id: quest.leader_session_id.clone(),
            tone: TimelineTone::Accent,
        });
        if let Some(finished_at) = run.finished_at {
            entries.push(TimelineEntry {
                at: finished_at,
                category: TimelineCategory::Milestone,
                title: t(lang, "パーティ実行を終了", "Party execution finished").to_string(),
                detail: run.leader_summary.clone(),
                status_label: run.status.as_str().to_string(),
                duration_secs: Some((finished_at - run.started_at).num_seconds().max(0)),
                session_id: quest.leader_session_id.clone(),
                tone: match run.status {
                    QuestRunStatus::Completed | QuestRunStatus::AwaitingCompletion => {
                        TimelineTone::Success
                    }
                    QuestRunStatus::Failed | QuestRunStatus::Cancelled => TimelineTone::Danger,
                    _ => TimelineTone::Warning,
                },
            });
        }
    }

    let now = Utc::now();
    for att in attempts {
        let task_label = task_by_id
            .get(att.task_id.as_str())
            .map(|t| format!("[{}] {}", t.planned_task_id, t.title))
            .unwrap_or_else(|| att.task_id.clone());
        let member_label = member_by_id
            .get(att.party_member_id.as_str())
            .map(|m| format!("{} [{}]", m.name, m.role))
            .unwrap_or_else(|| att.party_member_id.clone());
        let end_at = att.finished_at.unwrap_or(now);
        let duration_secs = Some((end_at - att.started_at).num_seconds().max(0));
        let detail = att
            .result_summary
            .clone()
            .or_else(|| att.error.clone())
            .or_else(|| att.branch_name.as_ref().map(|b| format!("branch: {b}")));
        let tone = match att.status {
            TaskAttemptStatus::Completed => TimelineTone::Success,
            TaskAttemptStatus::Running | TaskAttemptStatus::CompletionReported => {
                TimelineTone::Accent
            }
            TaskAttemptStatus::Blocked | TaskAttemptStatus::Interrupted => TimelineTone::Warning,
            TaskAttemptStatus::Failed | TaskAttemptStatus::Cancelled => TimelineTone::Danger,
        };
        entries.push(TimelineEntry {
            at: att.started_at,
            category: TimelineCategory::Attempt,
            title: format!("{task_label} — #{0} ({member_label})", att.attempt_number),
            detail,
            status_label: att.status.as_str().to_string(),
            duration_secs,
            session_id: Some(att.session_id.clone()),
            tone,
        });
    }

    for ev in leader_events {
        let task_prefix = ev
            .task_id
            .as_deref()
            .and_then(|tid| task_by_id.get(tid))
            .map(|t| format!("[{}] ", t.planned_task_id))
            .unwrap_or_default();
        entries.push(TimelineEntry {
            at: ev.created_at,
            category: TimelineCategory::LeaderEvent,
            title: format!("{task_prefix}Leader Event: {}", ev.kind.as_str()),
            detail: (!ev.summary.is_empty()).then(|| ev.summary.clone()),
            status_label: if ev.delivered {
                t(lang, "配信済", "delivered").to_string()
            } else {
                t(lang, "待機中", "queued").to_string()
            },
            duration_secs: None,
            session_id: quest.leader_session_id.clone(),
            tone: if ev.delivered {
                TimelineTone::Neutral
            } else {
                TimelineTone::Warning
            },
        });
    }

    for inst in instructions {
        let member = member_by_id.get(inst.party_member_id.as_str()).copied();
        let member_label = member
            .map(|m| format!("{} [{}]", m.name, m.role))
            .unwrap_or_else(|| inst.party_member_id.clone());
        let sender_label = match inst.sender {
            InstructionSender::User => t(lang, "ユーザー", "User"),
            InstructionSender::Leader => "Party Leader",
        };
        let task_suffix = inst
            .task_id
            .as_deref()
            .and_then(|tid| task_by_id.get(tid))
            .map(|t| format!(" ([{}])", t.planned_task_id))
            .unwrap_or_default();
        entries.push(TimelineEntry {
            at: inst.created_at,
            category: TimelineCategory::Instruction,
            title: format!("{sender_label} → {member_label}{task_suffix}"),
            detail: Some(inst.content.clone()),
            status_label: if inst.delivered {
                t(lang, "反映済", "delivered").to_string()
            } else {
                t(lang, "キュー中", "queued").to_string()
            },
            duration_secs: None,
            session_id: member.and_then(|m| m.session_id.clone()),
            tone: if inst.delivered {
                TimelineTone::Accent
            } else {
                TimelineTone::Warning
            },
        });
    }

    entries.sort_by_key(|entry| std::cmp::Reverse(entry.at));
    entries
}

fn compute_attempt_spans(
    run: &QuestRun,
    tasks: &[QuestTaskRuntime],
    members: &[PartyMemberRuntime],
    attempts: &[TaskAttempt],
    now: DateTime<Utc>,
) -> Vec<AttemptSpan> {
    if attempts.is_empty() {
        return Vec::new();
    }
    let task_by_id: HashMap<&str, &QuestTaskRuntime> =
        tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let member_by_id: HashMap<&str, &PartyMemberRuntime> =
        members.iter().map(|m| (m.id.as_str(), m)).collect();

    let min_start = attempts
        .iter()
        .map(|a| a.started_at)
        .min()
        .unwrap_or(run.started_at)
        .min(run.started_at);
    let max_end = attempts
        .iter()
        .map(|a| a.finished_at.unwrap_or(now))
        .max()
        .unwrap_or(now)
        .max(run.finished_at.unwrap_or(now));
    let total_secs = (max_end - min_start).num_seconds().max(1) as f64;

    let mut ordered: Vec<&TaskAttempt> = attempts.iter().collect();
    ordered.sort_by_key(|a| a.started_at);

    ordered
        .into_iter()
        .map(|att| {
            let end = att.finished_at.unwrap_or(now);
            let dur = (end - att.started_at).num_seconds().max(0);
            let start_offset = (att.started_at - min_start).num_seconds().max(0) as f64;
            let start_ratio = (start_offset / total_secs).clamp(0.0, 0.96) as f32;
            let width_ratio = ((dur.max(1) as f64) / total_secs)
                .clamp(0.03, (1.0 - start_ratio as f64).max(0.03)) as f32;
            let task_label = task_by_id
                .get(att.task_id.as_str())
                .map(|t| format!("[{}] {}", t.planned_task_id, t.title))
                .unwrap_or_else(|| att.task_id.clone());
            let member_label = member_by_id
                .get(att.party_member_id.as_str())
                .map(|m| m.name.clone())
                .unwrap_or_else(|| att.party_member_id.clone());
            AttemptSpan {
                task_label,
                member_label,
                session_id: att.session_id.clone(),
                attempt_number: att.attempt_number,
                status: att.status,
                start_ratio,
                width_ratio,
                duration_secs: dur,
            }
        })
        .collect()
}

fn collect_board_artifacts(
    tasks: &[QuestTaskRuntime],
    attempts: &[TaskAttempt],
    members: &[PartyMemberRuntime],
    completion_report: Option<&QuestCompletionReport>,
    leader_session_id: Option<&str>,
) -> Vec<BoardArtifactEntry> {
    let member_by_id: HashMap<&str, &PartyMemberRuntime> =
        members.iter().map(|m| (m.id.as_str(), m)).collect();
    let task_by_id: HashMap<&str, &QuestTaskRuntime> =
        tasks.iter().map(|t| (t.id.as_str(), t)).collect();

    let mut out = Vec::new();
    let mut seen_commits: HashSet<(String, String)> = HashSet::new();
    let mut seen_keys: HashSet<(String, String, String)> = HashSet::new();

    for task in tasks {
        let member = member_by_id.get(task.assigned_party_member_id.as_str()).copied();
        let member_label = member
            .map(|m| format!("{} [{}]", m.name, m.role))
            .unwrap_or_else(|| task.assigned_party_member_id.clone());
        let session_id = member.and_then(|m| m.session_id.clone()).or_else(|| {
            attempts
                .iter()
                .rev()
                .find(|a| a.task_id == task.id)
                .map(|a| a.session_id.clone())
        });
        for art in &task.artifacts {
            if art.kind == TaskArtifactKind::Commit {
                seen_commits.insert((task.id.clone(), art.value.clone()));
            }
            seen_keys.insert((
                art.kind.as_str().to_string(),
                art.label.to_lowercase(),
                art.value.clone(),
            ));
            out.push(BoardArtifactEntry {
                kind: art.kind,
                label: art.label.clone(),
                value: art.value.clone(),
                task_planned_id: task.planned_task_id.clone(),
                task_title: task.title.clone(),
                member_label: member_label.clone(),
                session_id: session_id.clone(),
                workdir_path: art.workdir_path.clone(),
                branch_name: art.branch_name.clone(),
            });
        }
    }

    for att in attempts {
        if let Some(ref sha) = att.commit_sha {
            if !sha.trim().is_empty() && seen_commits.insert((att.task_id.clone(), sha.clone())) {
                let (task_planned_id, task_title) = task_by_id
                    .get(att.task_id.as_str())
                    .map(|t| (t.planned_task_id.clone(), t.title.clone()))
                    .unwrap_or_else(|| (att.task_id.clone(), String::new()));
                let member_label = member_by_id
                    .get(att.party_member_id.as_str())
                    .map(|m| format!("{} [{}]", m.name, m.role))
                    .unwrap_or_else(|| att.party_member_id.clone());
                seen_keys.insert((
                    TaskArtifactKind::Commit.as_str().to_string(),
                    format!("attempt #{} commit", att.attempt_number),
                    sha.clone(),
                ));
                out.push(BoardArtifactEntry {
                    kind: TaskArtifactKind::Commit,
                    label: format!("Attempt #{} commit", att.attempt_number),
                    value: sha.clone(),
                    task_planned_id,
                    task_title,
                    member_label,
                    session_id: Some(att.session_id.clone()),
                    workdir_path: att.workdir_path.clone(),
                    branch_name: att.branch_name.clone(),
                });
            }
        }
    }

    if let Some(report) = completion_report {
        for art in &report.artifacts {
            let key = (
                art.kind.as_str().to_string(),
                art.label.to_lowercase(),
                art.value.clone(),
            );
            if seen_keys.insert(key) {
                out.push(BoardArtifactEntry {
                    kind: art.kind,
                    label: art.label.clone(),
                    value: art.value.clone(),
                    task_planned_id: "FINAL".to_string(),
                    task_title: "Completion Report".to_string(),
                    member_label: "Party Leader".to_string(),
                    session_id: leader_session_id.map(str::to_string),
                    workdir_path: art.workdir_path.clone(),
                    branch_name: art.branch_name.clone(),
                });
            }
        }
    }

    out
}

fn task_status_color(status: Option<QuestTaskStatus>, theme: &Theme) -> Hsla {
    match status {
        Some(QuestTaskStatus::Completed) => status_green().into(),
        Some(QuestTaskStatus::Running) | Some(QuestTaskStatus::CompletionReported) => {
            accent_text().into()
        }
        Some(QuestTaskStatus::Blocked) | Some(QuestTaskStatus::Interrupted) => {
            status_amber().into()
        }
        Some(QuestTaskStatus::Failed) | Some(QuestTaskStatus::Cancelled) => status_red().into(),
        _ => theme.muted_foreground,
    }
}

fn quest_status_color(status: QuestStatus, theme: &Theme) -> Hsla {
    match status {
        QuestStatus::Approved | QuestStatus::Completed => status_green().into(),
        QuestStatus::AwaitingApproval | QuestStatus::AwaitingCompletion => status_amber().into(),
        QuestStatus::Archived | QuestStatus::Paused => theme.muted_foreground,
        _ => accent_text().into(),
    }
}

fn artifact_kind_label(kind: TaskArtifactKind, lang: Language) -> &'static str {
    match kind {
        TaskArtifactKind::File => t(lang, "ファイル", "File"),
        TaskArtifactKind::Diff => t(lang, "差分", "Diff"),
        TaskArtifactKind::Commit => t(lang, "コミット", "Commit"),
        TaskArtifactKind::Text => t(lang, "テキスト", "Text"),
        TaskArtifactKind::Url => "URL",
    }
}

impl SameAppView {
    pub(super) fn quest_board_viewing_project_id(&self) -> Option<String> {
        if let Some(ref pid) = self.quest_board_ui.viewing_project_id {
            if self.projects.iter().any(|p| &p.id == pid) {
                return Some(pid.clone());
            }
        }
        self.selected_project_id
            .clone()
            .or_else(|| self.projects.first().map(|p| p.id.clone()))
    }

    pub(super) fn open_quest_board(
        &mut self,
        quest_id: Option<String>,
        tab: Option<QuestBoardTab>,
    ) {
        self.active_view = MainView::QuestBoard;
        self.show_skill_picker = false;
        self.font_menu_open = None;
        self.focus_board_root = true;
        self.quest_board_ui.overlay = QuestBoardOverlay::None;

        if let Some(qid) = quest_id {
            self.quest_board_ui.viewing_project_id = self.selected_project_id.clone();
            self.quest_board_ui.selected_quest_id = Some(qid);
            self.quest_board_ui.selected_task_id = None;
        } else if self.quest_board_ui.viewing_project_id.is_none() {
            self.quest_board_ui.viewing_project_id = self.selected_project_id.clone();
            if self.quest_board_ui.selected_quest_id.is_none() {
                self.quest_board_ui.selected_quest_id = self
                    .current_session()
                    .and_then(|s| s.quest_id.clone())
                    .or_else(|| self.selected_quest_filter.clone());
            }
        }

        if let Some(t) = tab {
            self.quest_board_ui.active_tab = t;
        }

        self.refresh_quest_board_state();
        self.refresh_quotas(QUOTA_REFRESH_SOON, None);
        self.refresh_stats(QUOTA_REFRESH_SOON);
    }

    /// Opens the Quest Board directly into the Quest Clear Confirmation View for `quest_id`.
    pub(super) fn open_quest_clear_confirmation(
        &mut self,
        quest_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_view != MainView::QuestBoard {
            self.open_quest_board(Some(quest_id.to_string()), None);
        } else {
            self.quest_board_ui.selected_quest_id = Some(quest_id.to_string());
            self.refresh_quest_board_state();
        }
        let Some(quest) = self.quest_board_selected_quest().cloned() else {
            return;
        };
        let run = self.quest_board_ui.latest_run.as_ref();
        let existing_report = run.and_then(|r| r.completion_report.as_ref());
        let initial_summary = existing_report
            .map(|r| r.summary.clone())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| run.and_then(|r| r.leader_summary.clone()))
            .unwrap_or_default();

        let verified_lower: HashSet<String> = existing_report
            .map(|r| {
                r.criteria_verified
                    .iter()
                    .map(|c| c.trim().to_lowercase())
                    .collect()
            })
            .unwrap_or_default();
        let criteria_checked: Vec<bool> = quest
            .success_criteria
            .iter()
            .map(|crit| {
                let lc = crit.trim().to_lowercase();
                verified_lower.is_empty()
                    || verified_lower
                        .iter()
                        .any(|v| v == &lc || v.contains(&lc) || lc.contains(v))
            })
            .collect();

        let extract_memory = self.config.memory.is_project_enabled(&quest.project_id);
        self.quest_board_ui.clear_draft = Some(QuestClearDraft {
            quest_id: quest.id.clone(),
            criteria_checked,
            extract_memory,
        });
        self.quest_board_ui
            .clear_summary_input
            .update(cx, |s, cx| {
                s.set_value(initial_summary, window, cx);
            });
        self.quest_board_ui.overlay = QuestBoardOverlay::ClearConfirmation;
        cx.notify();
    }

    /// Confirms Quest Clear using the user-reviewed final report, checked success criteria,
    /// and Project Memory extraction toggle.
    pub(super) fn submit_quest_clear_confirmation(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.quest_board_ui.clear_draft.clone() else {
            return;
        };
        let Some(quest) = self
            .quest_board_ui
            .quests
            .iter()
            .find(|q| q.id == draft.quest_id)
            .cloned()
        else {
            return;
        };
        let existing_report = self
            .quest_board_ui
            .latest_run
            .as_ref()
            .and_then(|r| r.completion_report.as_ref());
        let edited_summary = self
            .quest_board_ui
            .clear_summary_input
            .read(cx)
            .value()
            .to_string();
        let fallback_artifacts: Vec<TaskArtifact> = self
            .quest_board_ui
            .run_tasks
            .iter()
            .flat_map(|t| t.artifacts.iter().cloned())
            .collect();
        let report_input = build_completion_report_input_from_draft(
            &quest,
            existing_report,
            &edited_summary,
            &draft.criteria_checked,
            &fallback_artifacts,
        );

        self.complete_quest_execution_with_report(
            &quest.id,
            Some(report_input),
            draft.extract_memory,
            cx,
        );
        self.quest_board_ui.overlay = QuestBoardOverlay::None;
        self.quest_board_ui.clear_draft = None;
        self.refresh_quest_board_state();
        cx.notify();
    }

    /// Opens the Selective Checkbox Quest Inheritance creation UI for `parent_quest_id`.
    pub(super) fn open_quest_inherit_modal(
        &mut self,
        parent_quest_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        if self.active_view != MainView::QuestBoard {
            self.open_quest_board(Some(parent_quest_id.to_string()), None);
        }
        let Some(pid) = self.quest_board_viewing_project_id() else {
            return;
        };
        match self
            .storage
            .extract_quest_inheritable_snapshot(parent_quest_id, &pid)
        {
            Ok(snapshot) => {
                let suggested_title = match lang {
                    Language::Ja => format!("{}（続き）", snapshot.parent_quest_title),
                    Language::En => format!("{} (Follow-up)", snapshot.parent_quest_title),
                };
                let draft = QuestInheritDraft::from_snapshot(snapshot);
                self.quest_board_ui.inherit_draft = Some(draft);
                self.quest_board_ui
                    .inherit_title_input
                    .update(cx, |s, cx| {
                        s.set_value(suggested_title, window, cx);
                        s.focus(window, cx);
                    });
                self.quest_board_ui
                    .inherit_request_input
                    .update(cx, |s, cx| {
                        s.set_value("", window, cx);
                    });
                self.quest_board_ui.overlay = QuestBoardOverlay::InheritQuest;
                cx.notify();
            }
            Err(err) => {
                self.note(NoteKind::Warning, format!("{err:#}"));
                cx.notify();
            }
        }
    }

    /// Creates a new `Clarifying` child Quest from the selective inheritance draft, binds a
    /// fresh Party Leader session, prefills a kickoff prompt, and switches to it.
    pub(super) fn submit_inherited_quest(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        let Some(pid) = self.quest_board_viewing_project_id() else {
            return;
        };
        let Some(draft) = self.quest_board_ui.inherit_draft.clone() else {
            return;
        };
        let title = self
            .quest_board_ui
            .inherit_title_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let initial_request = self
            .quest_board_ui
            .inherit_request_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if title.is_empty() {
            if let Some(ref mut d) = self.quest_board_ui.inherit_draft {
                d.error = Some(
                    t(
                        lang,
                        "新しいクエスト名を入力してください",
                        "Please enter a title for the new Quest",
                    )
                    .to_string(),
                );
            }
            cx.notify();
            return;
        }

        let request = build_inheritance_request_from_draft(&draft, &title, &initial_request);
        match self.storage.create_inherited_quest(&pid, request) {
            Ok(child) => {
                // Ensure Chat's selected project matches the target project before creating the Leader session.
                if self.selected_project_id.as_deref() != Some(pid.as_str()) {
                    self.select_project(pid.clone(), window, cx);
                }
                if self
                    .create_quest_leader_session(&pid, &child, None, window, cx)
                    .is_some()
                {
                    self.quest_board_ui.overlay = QuestBoardOverlay::None;
                    self.quest_board_ui.inherit_draft = None;
                    self.quest_board_ui.selected_quest_id = Some(child.id.clone());
                    self.active_view = MainView::Chat;
                    self.focus_board_root = false;
                    self.quest_ui.expanded = true;

                    let fields_str = if child.inherited_fields.is_empty() {
                        t(lang, "なし", "none").to_string()
                    } else {
                        child.inherited_fields.join(", ")
                    };
                    let kickoff = match lang {
                        Language::Ja => format!(
                            "親クエスト「{}」から引き継いだ項目（{fields_str}）とプロジェクトの現状を確認したうえで、新クエスト「{}」の本来の意図・優先事項・制約について認識を合わせてください。方向性が揃ったら実行計画案（quest_propose_plan）を作成してください。",
                            draft.snapshot.parent_quest_title, child.title
                        ),
                        Language::En => format!(
                            "Review the items inherited from parent Quest '{}' ({fields_str}) and current project context, then align with me on the intent, priorities, and constraints for the new Quest '{}'. Once aligned, propose an execution plan (quest_propose_plan).",
                            draft.snapshot.parent_quest_title, child.title
                        ),
                    };
                    self.prefill_prompt_input(kickoff, window, cx);
                    self.note(
                        NoteKind::Success,
                        match lang {
                            Language::Ja => {
                                format!("継承クエスト「{}」を作成しました", child.title)
                            }
                            Language::En => {
                                format!("Created inherited Quest '{}'", child.title)
                            }
                        },
                    );
                    self.refresh_active_quest_state();
                    self.refresh_quest_board_state();
                    cx.notify();
                } else {
                    let _ = self.storage.delete_quest(&child.id);
                    if let Some(ref mut d) = self.quest_board_ui.inherit_draft {
                        d.error = Some(
                            t(
                                lang,
                                "Party Leader セッションの作成に失敗しました",
                                "Failed to create Party Leader session",
                            )
                            .to_string(),
                        );
                    }
                    cx.notify();
                }
            }
            Err(err) => {
                if let Some(ref mut d) = self.quest_board_ui.inherit_draft {
                    d.error = Some(format!("{err:#}"));
                }
                cx.notify();
            }
        }
    }

    pub(super) fn close_quest_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_view = MainView::Chat;
        self.focus_board_root = false;
        self.quest_board_ui.overlay = QuestBoardOverlay::None;
        if self.current_session().is_some() {
            self.prompt_input.update(cx, |ta, cx| ta.focus(window, cx));
        } else {
            window.focus(&self.focus_handle, cx);
        }
    }

    pub(super) fn refresh_quest_board_state(&mut self) {
        let Some(pid) = self.quest_board_viewing_project_id() else {
            self.quest_board_ui.viewing_project_id = None;
            self.quest_board_ui.quests.clear();
            self.quest_board_ui.selected_quest_id = None;
            self.quest_board_ui.pending_memory_proposals_count = 0;
            self.quest_board_ui.clear_quest_details();
            return;
        };
        self.quest_board_ui.viewing_project_id = Some(pid.clone());
        self.quest_board_ui.quests = self.storage.list_quests(&pid).unwrap_or_default();
        self.quest_board_ui.pending_memory_proposals_count = self
            .storage
            .count_pending_memory_proposals(Some(&pid))
            .unwrap_or(0);

        let valid_sel = self
            .quest_board_ui
            .selected_quest_id
            .as_deref()
            .is_some_and(|qid| self.quest_board_ui.quests.iter().any(|q| q.id == qid));
        if !valid_sel {
            self.quest_board_ui.selected_quest_id = self
                .quest_board_ui
                .quests
                .first()
                .map(|q| q.id.clone());
            self.quest_board_ui.selected_task_id = None;
        }

        let Some(qid) = self.quest_board_ui.selected_quest_id.clone() else {
            self.quest_board_ui.clear_quest_details();
            return;
        };

        let latest_plan = self
            .storage
            .get_latest_quest_plan(&qid, &pid)
            .ok()
            .flatten();
        if let Some(ref plan) = latest_plan {
            if plan.status == QuestPlanStatus::Proposed {
                self.quest_ui
                    .draft_members_by_plan
                    .entry(plan.id.clone())
                    .or_insert_with(|| plan.party_members.clone());
            } else {
                self.quest_ui.draft_members_by_plan.remove(&plan.id);
            }
        }
        let questions = self
            .storage
            .list_quest_questions(&qid, &pid)
            .unwrap_or_default();
        let latest_run = self
            .storage
            .get_latest_quest_run(&qid, &pid)
            .ok()
            .flatten();
        let (run_members, run_tasks, run_attempts, leader_events, run_instructions) =
            if let Some(ref run) = latest_run {
                (
                    self.storage.list_party_members(&run.id).unwrap_or_default(),
                    self.storage.list_quest_tasks(&run.id).unwrap_or_default(),
                    self.storage.list_task_attempts(&run.id).unwrap_or_default(),
                    self.storage.list_leader_events(&run.id).unwrap_or_default(),
                    self.storage
                        .list_run_member_instructions(&run.id, true)
                        .unwrap_or_default(),
                )
            } else {
                (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new())
            };
        let pending_leader_events: Vec<LeaderEvent> = leader_events
            .iter()
            .filter(|ev| !ev.delivered)
            .cloned()
            .collect();

        let leader_messages = self
            .quest_board_ui
            .quests
            .iter()
            .find(|q| q.id == qid)
            .and_then(|q| q.leader_session_id.as_deref())
            .and_then(|lsid| self.storage.list_messages(lsid).ok())
            .map(|mut msgs| {
                if msgs.len() > 30 {
                    msgs.drain(0..msgs.len() - 30);
                }
                msgs
            })
            .unwrap_or_default();

        self.quest_board_ui.latest_plan = latest_plan;
        self.quest_board_ui.questions = questions;
        self.quest_board_ui.latest_run = latest_run;
        self.quest_board_ui.run_members = run_members;
        self.quest_board_ui.run_tasks = run_tasks;
        self.quest_board_ui.run_attempts = run_attempts;
        self.quest_board_ui.leader_events = leader_events;
        self.quest_board_ui.pending_leader_events = pending_leader_events;
        self.quest_board_ui.run_instructions = run_instructions;
        self.quest_board_ui.leader_messages = leader_messages;
    }

    pub(super) fn quest_board_selected_quest(&self) -> Option<&Quest> {
        let qid = self.quest_board_ui.selected_quest_id.as_deref()?;
        self.quest_board_ui.quests.iter().find(|q| q.id == qid)
    }

    fn open_quest_session_from_board(
        &mut self,
        project_id: &str,
        quest_id: &str,
        session_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_project_id.as_deref() != Some(project_id) {
            self.select_project(project_id.to_string(), window, cx);
        }
        self.selected_quest_filter = Some(quest_id.to_string());
        self.active_view = MainView::Chat;
        self.focus_board_root = false;
        self.quest_board_ui.overlay = QuestBoardOverlay::None;

        let target_sid = session_id.filter(|sid| self.sessions.iter().any(|s| &s.id == sid)).or_else(
            || {
                self.sessions
                    .iter()
                    .find(|s| s.quest_id.as_deref() == Some(quest_id))
                    .map(|s| s.id.clone())
            },
        );
        if let Some(sid) = target_sid {
            self.select_session(sid, window, cx);
        } else {
            self.refresh_active_quest_state();
        }
    }

    fn build_board_tasks(&self) -> Vec<BoardTaskItem> {
        if let Some(ref run) = self.quest_board_ui.latest_run {
            let member_by_id: HashMap<&str, &PartyMemberRuntime> = self
                .quest_board_ui
                .run_members
                .iter()
                .map(|m| (m.id.as_str(), m))
                .collect();
            let run_can_retry = matches!(
                run.status,
                QuestRunStatus::Running | QuestRunStatus::Paused
            );
            let run_can_cancel_task = matches!(
                run.status,
                QuestRunStatus::Running | QuestRunStatus::Pausing | QuestRunStatus::Paused
            );
            let run_is_running = run.status == QuestRunStatus::Running;
            let tasks = &self.quest_board_ui.run_tasks;

            tasks
                .iter()
                .map(|t| {
                    let member = member_by_id.get(t.assigned_party_member_id.as_str()).copied();
                    let assignee_label = member
                        .map(|m| format!("{} [{}]", m.name, m.role))
                        .unwrap_or_else(|| t.assigned_party_member_id.clone());
                    let can_retry_task = run_can_retry
                        && matches!(t.status, QuestTaskStatus::Failed | QuestTaskStatus::Blocked)
                        && t.active_attempt_id.is_none()
                        && (t.attempt_count <= t.max_retries
                            || t.failure_kind == Some(TaskFailureKind::QuotaExhausted))
                        && !same_core::is_dependency_blocked(t, tasks);
                    let can_dispatch_ready = run_is_running
                        && t.status == QuestTaskStatus::Ready
                        && t.active_attempt_id.is_none();
                    let can_cancel_task = run_can_cancel_task
                        && !matches!(
                            t.status,
                            QuestTaskStatus::Completed | QuestTaskStatus::Cancelled
                        );

                    BoardTaskItem {
                        planned_id: t.planned_task_id.clone(),
                        runtime_id: Some(t.id.clone()),
                        title: t.title.clone(),
                        description: t.description.clone(),
                        assigned_party_member_id: Some(t.assigned_party_member_id.clone()),
                        assignee_label,
                        assignee_session_id: member.and_then(|m| m.session_id.clone()),
                        depends_on: t.depends_on.clone(),
                        can_run_parallel: t.can_run_parallel,
                        acceptance_criteria: t.acceptance_criteria.clone(),
                        status: Some(t.status),
                        failure_kind: t.failure_kind,
                        attempt_count: t.attempt_count,
                        max_retries: t.max_retries,
                        artifact_count: t.artifacts.len(),
                        result_summary: t.result_summary.clone(),
                        blocker_reason: t.blocker_reason.clone(),
                        error: t.error.clone(),
                        progress_notes: t.progress_notes.clone(),
                        can_dispatch_ready,
                        can_retry_task,
                        can_cancel_task,
                    }
                })
                .collect()
        } else if let Some(ref plan) = self.quest_board_ui.latest_plan {
            let member_by_id: HashMap<&str, &PlannedPartyMember> = plan
                .party_members
                .iter()
                .map(|m| (m.id.as_str(), m))
                .collect();
            plan.tasks
                .iter()
                .map(|t| {
                    let assignee_label = member_by_id
                        .get(t.assigned_member_id.as_str())
                        .map(|m| format!("{} [{}]", m.name, m.role))
                        .unwrap_or_else(|| t.assigned_member_id.clone());
                    BoardTaskItem {
                        planned_id: t.id.clone(),
                        runtime_id: None,
                        title: t.title.clone(),
                        description: t.description.clone(),
                        assigned_party_member_id: None,
                        assignee_label,
                        assignee_session_id: None,
                        depends_on: t.depends_on.clone(),
                        can_run_parallel: t.can_run_parallel,
                        acceptance_criteria: t.acceptance_criteria.clone(),
                        status: None,
                        failure_kind: None,
                        attempt_count: 0,
                        max_retries: 0,
                        artifact_count: 0,
                        result_summary: None,
                        blocker_reason: None,
                        error: None,
                        progress_notes: Vec::new(),
                        can_dispatch_ready: false,
                        can_retry_task: false,
                        can_cancel_task: false,
                    }
                })
                .collect()
        } else {
            Vec::new()
        }
    }

    pub(super) fn render_quest_board_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let viewing_project_id = self.quest_board_viewing_project_id();
        let selected_quest = self.quest_board_selected_quest().cloned();

        let left_rail = self.render_quest_board_rail(viewing_project_id.as_deref(), &theme, lang, cx);

        let main_area: AnyElement = match self.quest_board_ui.overlay {
            QuestBoardOverlay::ClearConfirmation => {
                if let (Some(quest), Some(draft)) = (
                    selected_quest.as_ref(),
                    self.quest_board_ui.clear_draft.as_ref(),
                ) {
                    if draft.quest_id == quest.id {
                        self.render_quest_clear_overlay(quest, draft, &theme, lang, cx)
                            .into_any_element()
                    } else {
                        self.render_quest_board_main(quest, &theme, lang, cx)
                            .into_any_element()
                    }
                } else if let Some(ref quest) = selected_quest {
                    self.render_quest_board_main(quest, &theme, lang, cx)
                        .into_any_element()
                } else {
                    self.render_quest_board_empty(&theme, lang, cx)
                        .into_any_element()
                }
            }
            QuestBoardOverlay::InheritQuest => {
                if let Some(draft) = self.quest_board_ui.inherit_draft.as_ref() {
                    self.render_quest_inherit_overlay(draft, &theme, lang, cx)
                        .into_any_element()
                } else if let Some(ref quest) = selected_quest {
                    self.render_quest_board_main(quest, &theme, lang, cx)
                        .into_any_element()
                } else {
                    self.render_quest_board_empty(&theme, lang, cx)
                        .into_any_element()
                }
            }
            QuestBoardOverlay::None => {
                if let Some(ref quest) = selected_quest {
                    self.render_quest_board_main(quest, &theme, lang, cx)
                        .into_any_element()
                } else {
                    self.render_quest_board_empty(&theme, lang, cx)
                        .into_any_element()
                }
            }
        };

        let right_leader_pane: Option<AnyElement> =
            if self.quest_board_ui.overlay == QuestBoardOverlay::None
                && self.quest_board_ui.leader_pane_open
            {
                selected_quest.as_ref().map(|q| {
                    self.render_quest_leader_side_pane(q, &theme, lang, cx)
                        .into_any_element()
                })
            } else {
                None
            };

        div()
            .h_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(theme.background)
            .child(left_rail)
            .child(main_area)
            .when_some(right_leader_pane, |el, pane| el.child(pane))
    }

    /// Collapsible right-hand Party Leader live chat pane (Reference Layout #1).
    /// Allows users to read Party Leader updates and converse with the Leader without leaving
    /// the Quest Board, or collapse it to maximize horizontal space.
    fn render_quest_leader_side_pane(
        &self,
        quest: &Quest,
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let leader_sid = quest.leader_session_id.clone();
        let leader_running = leader_sid
            .as_deref()
            .is_some_and(|sid| self.is_session_running(sid));
        let leader_session_meta = leader_sid
            .as_deref()
            .and_then(|sid| self.sessions.iter().find(|s| s.id == sid));
        let provider_label = leader_session_meta
            .map(|s| {
                let p = self
                    .config
                    .find_provider(&s.provider_id)
                    .map(|p| p.name.as_str())
                    .unwrap_or(s.provider_id.as_str());
                match s.model.as_deref() {
                    Some(m) if !m.is_empty() => format!("{p} · {m}"),
                    _ => p.to_string(),
                }
            })
            .unwrap_or_else(|| "Party Leader".to_string());
        let status_label = if leader_running {
            t(lang, "応答中", "Working")
        } else if quest.status == QuestStatus::Running {
            t(lang, "監視中", "Monitoring")
        } else {
            t(lang, "待機中", "Ready")
        };

        let live_text = leader_sid
            .as_deref()
            .and_then(|sid| self.live_drafts.get(sid))
            .map(|d| d.content.clone())
            .filter(|s| !s.trim().is_empty());

        let q_pid_full = quest.project_id.clone();
        let q_id_full = quest.id.clone();
        let q_sid_full = leader_sid.clone();
        let q_id_send = quest.id.clone();
        let q_pid_send = quest.project_id.clone();
        let q_sid_send = leader_sid.clone();

        div()
            .v_flex()
            .w(px(330.0))
            .min_w(px(280.0))
            .flex_shrink_0()
            .h_full()
            .bg(theme.sidebar)
            .border_l_1()
            .border_color(theme.border)
            // Pane Header
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_2p5()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .w(px(28.0))
                                    .h(px(28.0))
                                    .rounded_full()
                                    .bg(accent().opacity(0.18))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_sm()
                                    .child("🦈"),
                            )
                            .child(
                                div()
                                    .v_flex()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(theme.foreground)
                                            .child("Party Leader"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(if leader_running {
                                                Hsla::from(accent_text())
                                            } else {
                                                theme.muted_foreground
                                            })
                                            .truncate()
                                            .child(format!("{provider_label} · {status_label}")),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("qb-leader-pane-full-chat")
                                    .xsmall()
                                    .ghost()
                                    .label("↗")
                                    .tooltip(t(lang, "フルチャットを開く", "Open full chat"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_quest_session_from_board(
                                            &q_pid_full,
                                            &q_id_full,
                                            q_sid_full.clone(),
                                            window,
                                            cx,
                                        );
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("qb-leader-pane-collapse")
                                    .xsmall()
                                    .ghost()
                                    .label("⟩")
                                    .tooltip(t(
                                        lang,
                                        "Party Leader パネルを折りたたむ",
                                        "Collapse Party Leader pane",
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.quest_board_ui.leader_pane_open = false;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            // Scrollable Leader Conversation Feed
            .child(
                div()
                    .id("qb-leader-pane-messages")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_3()
                    .gap_2()
                    .when(
                        self.quest_board_ui.leader_messages.is_empty() && live_text.is_none(),
                        |el| {
                            el.child(
                                div()
                                    .p_3()
                                    .rounded(px(8.0))
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(t(
                                        lang,
                                        "Party Leader との対話履歴がここに表示されます。下の入力欄から直接メッセージや方針を送れます。",
                                        "Party Leader conversation appears here. Send guidance or questions below.",
                                    )),
                            )
                        },
                    )
                    .children(self.quest_board_ui.leader_messages.iter().map(|m| {
                        let is_user = m.role == same_core::MessageRole::User;
                        let snippet: String = if m.content.chars().count() > 500 {
                            format!("{}…", m.content.chars().take(500).collect::<String>())
                        } else {
                            m.content.clone()
                        };
                        div()
                            .v_flex()
                            .w_full()
                            .when(is_user, |d| d.items_end())
                            .when(!is_user, |d| d.items_start())
                            .child(
                                div()
                                    .max_w(px(280.0))
                                    .px_2p5()
                                    .py_2()
                                    .rounded(px(8.0))
                                    .bg(if is_user {
                                        Hsla::from(accent()).opacity(0.20)
                                    } else {
                                        theme.background
                                    })
                                    .border_1()
                                    .border_color(if is_user {
                                        Hsla::from(accent()).opacity(0.45)
                                    } else {
                                        theme.border
                                    })
                                    .text_xs()
                                    .text_color(theme.foreground)
                                    .child(snippet),
                            )
                    }))
                    .when_some(live_text, |el, streaming| {
                        let snippet: String = if streaming.chars().count() > 500 {
                            format!("{}…", streaming.chars().take(500).collect::<String>())
                        } else {
                            streaming
                        };
                        el.child(
                            div()
                                .max_w(px(280.0))
                                .px_2p5()
                                .py_2()
                                .rounded(px(8.0))
                                .bg(theme.background)
                                .border_1()
                                .border_color(accent().opacity(0.6))
                                .text_xs()
                                .text_color(theme.foreground)
                                .child(snippet),
                        )
                    }),
            )
            // Bottom Message Composer
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_1p5()
                    .p_2p5()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.quest_board_ui.leader_chat_input).small()),
                    )
                    .child(
                        Button::new("qb-leader-pane-send")
                            .small()
                            .primary()
                            .label("↑")
                            .tooltip(t(lang, "Party Leader に送信", "Send to Party Leader"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let text = this
                                    .quest_board_ui
                                    .leader_chat_input
                                    .read(cx)
                                    .value()
                                    .to_string();
                                let trimmed = text.trim().to_string();
                                if trimmed.is_empty() {
                                    return;
                                }
                                let sent = this.send_additional_instruction_to_leader(
                                    &q_id_send,
                                    &trimmed,
                                    cx,
                                );
                                if sent {
                                    this.quest_board_ui.leader_chat_input.update(cx, |inp, cx| {
                                        inp.set_value("", window, cx);
                                    });
                                    this.refresh_quest_board_state();
                                    cx.notify();
                                } else {
                                    // Fallback: jump to Leader chat with the session selected.
                                    this.open_quest_session_from_board(
                                        &q_pid_send,
                                        &q_id_send,
                                        q_sid_send.clone(),
                                        window,
                                        cx,
                                    );
                                }
                            })),
                    ),
            )
    }

    fn render_quest_board_rail(
        &self,
        viewing_project_id: Option<&str>,
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let back_button = Button::new("quest-board-back-to-chat")
            .ghost()
            .small()
            .w_full()
            .h(px(30.0))
            .accessibility_label(t(lang, "チャットに戻る", "Back to chat"))
            .tooltip(t(
                lang,
                "ワークスペースに戻る (Esc)",
                "Back to workspace (Esc)",
            ))
            .child(
                div()
                    .h_flex()
                    .w_full()
                    .items_center()
                    .justify_start()
                    .gap_2()
                    .child(t(lang, "← チャットに戻る", "← Back to chat")),
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.close_quest_board(window, cx);
                cx.notify();
            }));

        div()
            .v_flex()
            .w(px(244.0))
            .h_full()
            .flex_shrink_0()
            .bg(theme.sidebar)
            .p_3()
            .gap_3()
            .border_r_1()
            .border_color(theme.border)
            .child(back_button)
            .child(div().h(px(1.0)).bg(theme.border))
            .when(self.projects.len() > 1, |el| {
                el.child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(
                            div()
                                .px_1()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.muted_foreground)
                                .child(t(lang, "プロジェクト", "PROJECT")),
                        )
                        .child(div().h_flex().flex_wrap().gap_1().children(
                            self.projects.iter().map(|proj| {
                                let is_active = viewing_project_id == Some(proj.id.as_str());
                                let pid = proj.id.clone();
                                Button::new(SharedString::from(format!("qb-proj-{}", proj.id)))
                                    .xsmall()
                                    .when(is_active, |b| b.primary())
                                    .when(!is_active, |b| b.ghost())
                                    .label(proj.name.clone())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.quest_board_ui.viewing_project_id = Some(pid.clone());
                                        this.quest_board_ui.selected_quest_id = None;
                                        this.quest_board_ui.overlay = QuestBoardOverlay::None;
                                        this.refresh_quest_board_state();
                                        cx.notify();
                                    }))
                            }),
                        )),
                )
            })
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_1()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .px_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "{} ({})",
                                        t(lang, "クエスト一覧", "QUESTS"),
                                        self.quest_board_ui.quests.len()
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .id("quest-board-rail-list")
                            .v_flex()
                            .flex_1()
                            .min_h_0()
                            .gap_1()
                            .overflow_y_scroll()
                            .when(self.quest_board_ui.quests.is_empty(), |el| {
                                el.child(
                                    div()
                                        .px_2()
                                        .py_3()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(t(
                                            lang,
                                            "このプロジェクトにクエストはありません",
                                            "No quests in this project",
                                        )),
                                )
                            })
                            .children(self.quest_board_ui.quests.iter().map(|q| {
                                let selected = self.quest_board_ui.selected_quest_id.as_deref()
                                    == Some(q.id.as_str());
                                let s_color = quest_status_color(q.status, theme);
                                let qid = q.id.clone();
                                let has_parent = q.parent_quest_id.is_some();
                                div()
                                    .id(SharedString::from(format!("qb-quest-row-{}", q.id)))
                                    .v_flex()
                                    .gap_0p5()
                                    .px_2()
                                    .py_1p5()
                                    .rounded(px(6.0))
                                    .cursor_pointer()
                                    .border_1()
                                    .border_color(if selected {
                                        Hsla::from(accent()).opacity(0.6)
                                    } else {
                                        gpui::transparent_black()
                                    })
                                    .bg(if selected {
                                        theme.background
                                    } else {
                                        gpui::transparent_black()
                                    })
                                    .hover(|s| s.bg(theme.background.opacity(0.7)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.quest_board_ui.selected_quest_id = Some(qid.clone());
                                        this.quest_board_ui.selected_task_id = None;
                                        this.quest_board_ui.overlay = QuestBoardOverlay::None;
                                        this.quest_board_ui.instruction_target = None;
                                        this.quest_board_ui.editing_member_model_id = None;
                                        this.quest_board_ui.answering_question_id = None;
                                        this.refresh_quest_board_state();
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .w(px(7.0))
                                                    .h(px(7.0))
                                                    .rounded_full()
                                                    .flex_shrink_0()
                                                    .bg(s_color),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(if selected {
                                                        FontWeight::SEMIBOLD
                                                    } else {
                                                        FontWeight::MEDIUM
                                                    })
                                                    .text_color(theme.foreground)
                                                    .truncate()
                                                    .child(if has_parent {
                                                        format!("↳ {}", q.title)
                                                    } else {
                                                        q.title.clone()
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .pl_3()
                                            .text_xs()
                                            .text_color(s_color)
                                            .truncate()
                                            .child(quest_status_badge_label(q.status, lang)),
                                    )
                            })),
                    ),
            )
    }

    fn render_quest_board_empty(
        &self,
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .v_flex()
            .flex_1()
            .h_full()
            .items_center()
            .justify_center()
            .gap_3()
            .p_6()
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.foreground)
                    .child(t(lang, "クエストボード", "Quest Board")),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(t(
                        lang,
                        "チャット画面のサイドバー「クエスト」の + ボタン、またはセッション上部の「クエスト化」からクエストを作成できます。",
                        "Create a Quest from the sidebar Quests + button or promote an existing session from the chat header.",
                    )),
            )
            .child(
                Button::new("qb-empty-back-btn")
                    .primary()
                    .small()
                    .label(t(lang, "チャットに戻る", "Back to chat"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_quest_board(window, cx);
                        cx.notify();
                    })),
            )
    }

    fn render_quest_board_main(
        &self,
        quest: &Quest,
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let board_tasks = self.build_board_tasks();
        let dag_layers = compute_dag_layers(&board_tasks);
        let run = self.quest_board_ui.latest_run.as_ref();
        let artifacts = collect_board_artifacts(
            &self.quest_board_ui.run_tasks,
            &self.quest_board_ui.run_attempts,
            &self.quest_board_ui.run_members,
            run.and_then(|r| r.completion_report.as_ref()),
            quest.leader_session_id.as_deref(),
        );
        let timeline_entries = compute_timeline_entries(
            quest,
            self.quest_board_ui.latest_plan.as_ref(),
            run,
            &self.quest_board_ui.run_tasks,
            &self.quest_board_ui.run_members,
            &self.quest_board_ui.run_attempts,
            &self.quest_board_ui.leader_events,
            &self.quest_board_ui.run_instructions,
            &self.quest_board_ui.questions,
            lang,
        );
        let priority = compute_quest_priority_summary(
            quest,
            &self.quest_board_ui.questions,
            self.quest_board_ui.latest_plan.as_ref(),
        );

        let total_tasks = board_tasks.len();
        let completed_tasks = board_tasks
            .iter()
            .filter(|t| t.status == Some(QuestTaskStatus::Completed))
            .count();
        let progress_ratio = if total_tasks > 0 {
            (completed_tasks as f32 / total_tasks as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };

        let member_count = if !self.quest_board_ui.run_members.is_empty() {
            self.quest_board_ui.run_members.len()
        } else {
            self.quest_board_ui
                .latest_plan
                .as_ref()
                .map(|p| p.party_members.len())
                .unwrap_or(0)
        };

        let status_color = quest_status_color(quest.status, theme);
        let any_quest_session_running = self
            .sessions
            .iter()
            .any(|s| s.quest_id.as_deref() == Some(quest.id.as_str()) && self.is_session_running(&s.id));

        let parent_quest_info: Option<(String, String)> =
            quest.parent_quest_id.as_deref().and_then(|parent_id| {
                self.quest_board_ui
                    .quests
                    .iter()
                    .find(|q| q.id == parent_id)
                    .map(|q| (q.id.clone(), q.title.clone()))
            });
        let child_quest_count = self
            .quest_board_ui
            .quests
            .iter()
            .filter(|q| q.parent_quest_id.as_deref() == Some(quest.id.as_str()))
            .count();

        let q_pid_chat = quest.project_id.clone();
        let q_id_chat = quest.id.clone();
        let q_leader_sid = quest.leader_session_id.clone();
        let q_id_inherit = quest.id.clone();
        let is_extracting_memory = self
            .quest_ui
            .consolidating_quest_ids
            .contains(&quest.id);

        // Top Header Band
        let header = div()
            .v_flex()
            .gap_2()
            .px_5()
            .py_3()
            .bg(theme.sidebar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .v_flex()
                            .gap_1()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap_2()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_base()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(theme.foreground)
                                            .truncate()
                                            .child(quest.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(status_color.opacity(0.16))
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(status_color)
                                            .child(quest_status_badge_label(quest.status, lang)),
                                    )
                                    .when_some(
                                        self.quest_board_ui.latest_plan.as_ref(),
                                        |el, plan| {
                                            el.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .bg(theme.background)
                                                    .border_1()
                                                    .border_color(theme.border)
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child(format!(
                                                        "Plan v{} [{}]",
                                                        plan.revision,
                                                        plan.status.as_str()
                                                    )),
                                            )
                                        },
                                    )
                                    .when_some(run, |el, r| {
                                        let base = r
                                            .base_commit
                                            .as_deref()
                                            .map(|c| format!(" · {}", &c[..c.len().min(7)]))
                                            .unwrap_or_default();
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child(format!("Run [{}]{base}", r.status.as_str())),
                                        )
                                    })
                                    .when_some(parent_quest_info, |el, (parent_id, parent_title)| {
                                        let fields_tag = if quest.inherited_fields.is_empty() {
                                            String::new()
                                        } else {
                                            format!(" [{}]", quest.inherited_fields.join(", "))
                                        };
                                        el.child(
                                            Button::new("qb-parent-lineage-btn")
                                                .xsmall()
                                                .ghost()
                                                .label(format!(
                                                    "↳ {}: {parent_title}{fields_tag}",
                                                    t(lang, "継承元", "Inherited from")
                                                ))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.quest_board_ui.selected_quest_id =
                                                        Some(parent_id.clone());
                                                    this.quest_board_ui.selected_task_id = None;
                                                    this.refresh_quest_board_state();
                                                    cx.notify();
                                                })),
                                        )
                                    })
                                    .when(child_quest_count > 0, |el| {
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(theme.background)
                                                .border_1()
                                                .border_color(theme.border)
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child(match lang {
                                                    Language::Ja => {
                                                        format!("派生 {child_quest_count}件")
                                                    }
                                                    Language::En => {
                                                        format!("{child_quest_count} follow-up(s)")
                                                    }
                                                }),
                                        )
                                    }),
                            )
                            .when(!quest.goal.is_empty() || !quest.initial_request.is_empty(), |el| {
                                let subtitle = if !quest.goal.is_empty() {
                                    quest.goal.clone()
                                } else {
                                    quest.initial_request.clone()
                                };
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .truncate()
                                        .child(subtitle),
                                )
                            }),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .flex_wrap()
                            .gap_1p5()
                            .flex_shrink_0()
                            .when(
                                quest.status == QuestStatus::Approved
                                    && quest.approved_plan_id.is_some()
                                    && run.is_none_or(|r| !r.status.is_active()),
                                |el| {
                                    let qid_start = quest.id.clone();
                                    el.child(
                                        Button::new("qb-start-run-btn")
                                            .xsmall()
                                            .primary()
                                            .disabled(any_quest_session_running)
                                            .label(t(lang, "▶ 実行開始", "▶ Start Quest"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.start_quest_execution(&qid_start, cx);
                                                this.refresh_quest_board_state();
                                                cx.notify();
                                            })),
                                    )
                                },
                            )
                            .when_some(
                                run.filter(|r| r.status == QuestRunStatus::Running),
                                |el, r| {
                                    let rid = r.id.clone();
                                    el.child(
                                        Button::new("qb-pause-run-btn")
                                            .xsmall()
                                            .outline()
                                            .label(t(lang, "⏸ 一時停止", "⏸ Pause"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.pause_quest_execution(&rid, cx);
                                                this.refresh_quest_board_state();
                                                cx.notify();
                                            })),
                                    )
                                },
                            )
                            .when(
                                run.is_some_and(|r| r.status == QuestRunStatus::Pausing),
                                |el| {
                                    el.child(
                                        Button::new("qb-pausing-run-btn")
                                            .xsmall()
                                            .outline()
                                            .disabled(true)
                                            .label(t(lang, "⏸ 停止中...", "⏸ Pausing...")),
                                    )
                                },
                            )
                            .when_some(
                                run.filter(|r| r.status == QuestRunStatus::Paused),
                                |el, r| {
                                    let rid = r.id.clone();
                                    el.child(
                                        Button::new("qb-resume-run-btn")
                                            .xsmall()
                                            .primary()
                                            .label(t(lang, "▶ 再開", "▶ Resume"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.resume_quest_execution(&rid, cx);
                                                this.refresh_quest_board_state();
                                                cx.notify();
                                            })),
                                    )
                                },
                            )
                            .when_some(
                                run.filter(|r| {
                                    matches!(
                                        r.status,
                                        QuestRunStatus::Running
                                            | QuestRunStatus::Pausing
                                            | QuestRunStatus::Paused
                                            | QuestRunStatus::AwaitingCompletion
                                    )
                                }),
                                |el, r| {
                                    let rid_cancel = r.id.clone();
                                    el.child(
                                        Button::new("qb-cancel-run-btn")
                                            .xsmall()
                                            .ghost()
                                            .label(t(lang, "✕ 実行中止", "✕ Cancel Run"))
                                            .tooltip(t(
                                                lang,
                                                "実行中のメンバーを停止してクエスト実行を中止します（Worktree は保持されます）",
                                                "Stop active members and cancel this Quest run (worktrees are preserved)",
                                            ))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.cancel_quest_run_execution(
                                                    &rid_cancel,
                                                    None,
                                                    cx,
                                                );
                                                this.refresh_quest_board_state();
                                                cx.notify();
                                            })),
                                    )
                                },
                            )
                            .when(quest.status == QuestStatus::AwaitingCompletion, |el| {
                                let qid_clear = quest.id.clone();
                                el.child(
                                    Button::new("qb-review-clear-btn")
                                        .xsmall()
                                        .primary()
                                        .disabled(any_quest_session_running)
                                        .label(t(lang, "✓ 完了確認…", "✓ Review & Clear…"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_quest_clear_confirmation(
                                                &qid_clear, window, cx,
                                            );
                                        })),
                                )
                            })
                            .when(
                                quest.status == QuestStatus::Completed
                                    && self.config.memory.is_project_enabled(&quest.project_id),
                                |el| {
                                    let qid_extract = quest.id.clone();
                                    let pid_extract = quest.project_id.clone();
                                    el.child(
                                        Button::new("qb-extract-memory-btn")
                                            .xsmall()
                                            .outline()
                                            .disabled(is_extracting_memory)
                                            .label(if is_extracting_memory {
                                                t(lang, "メモリー抽出中…", "Extracting…")
                                            } else {
                                                t(lang, "メモリー抽出", "Extract Memory")
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.start_quest_memory_consolidation(
                                                    pid_extract.clone(),
                                                    qid_extract.clone(),
                                                    false,
                                                    cx,
                                                );
                                            })),
                                    )
                                },
                            )
                            .child(
                                Button::new("qb-inherit-quest-btn")
                                    .xsmall()
                                    .outline()
                                    .label(t(lang, "継承して作成", "Inherit"))
                                    .tooltip(t(
                                        lang,
                                        "このクエストから引き継ぐ項目を選択して新しいクエストを作成します",
                                        "Create a new Quest by selectively inheriting context, artifacts, and decisions",
                                    ))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_quest_inherit_modal(&q_id_inherit, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("qb-toggle-leader-pane")
                                    .xsmall()
                                    .when(self.quest_board_ui.leader_pane_open, |b| b.primary())
                                    .when(!self.quest_board_ui.leader_pane_open, |b| b.outline())
                                    .label(if self.quest_board_ui.leader_pane_open {
                                        t(lang, "🦈 Leader ▸", "🦈 Leader ▸")
                                    } else {
                                        t(lang, "🦈 Leader ◂", "🦈 Leader ◂")
                                    })
                                    .tooltip(t(
                                        lang,
                                        "右側の Party Leader 対話パネルを表示/折りたたみします",
                                        "Show or collapse the right-hand Party Leader chat pane",
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.quest_board_ui.leader_pane_open =
                                            !this.quest_board_ui.leader_pane_open;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("qb-open-leader-chat")
                                    .xsmall()
                                    .outline()
                                    .label(t(lang, "フルチャット", "Full Chat"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_quest_session_from_board(
                                            &q_pid_chat,
                                            &q_id_chat,
                                            q_leader_sid.clone(),
                                            window,
                                            cx,
                                        );
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("qb-refresh-btn")
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(IconName::RefreshCw).small())
                                    .tooltip(t(lang, "最新状態に更新", "Refresh"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_quest_board_state();
                                        this.refresh_quotas(Duration::ZERO, None);
                                        this.refresh_stats(Duration::ZERO);
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            // 4-step Quest Stage Stepper (Reference Layout #2: 目的整理 -> 編成 -> 実行 -> 報告)
            .child({
                let active_stage: usize = match quest.status {
                    QuestStatus::Clarifying => 0,
                    QuestStatus::Planning | QuestStatus::AwaitingApproval | QuestStatus::Approved => 1,
                    QuestStatus::Running | QuestStatus::Paused | QuestStatus::Active => 2,
                    QuestStatus::AwaitingCompletion
                    | QuestStatus::Completed
                    | QuestStatus::Archived => 3,
                };
                let stages = [
                    t(lang, "1. 目的整理", "1. Clarify"),
                    t(lang, "2. 編成", "2. Plan"),
                    t(lang, "3. 実行", "3. Run"),
                    t(lang, "4. 報告", "4. Report"),
                ];
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .children(stages.into_iter().enumerate().map(|(idx, label)| {
                        let is_current = idx == active_stage;
                        let is_done = idx < active_stage;
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(if is_current {
                                Hsla::from(accent()).opacity(0.18)
                            } else {
                                theme.background
                            })
                            .border_1()
                            .border_color(if is_current {
                                Hsla::from(accent()).opacity(0.55)
                            } else {
                                theme.border
                            })
                            .text_xs()
                            .font_weight(if is_current {
                                FontWeight::BOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if is_current {
                                Hsla::from(accent_text())
                            } else if is_done {
                                Hsla::from(status_green())
                            } else {
                                theme.muted_foreground
                            })
                            .child(if is_done {
                                format!("✓ {label}")
                            } else {
                                label.to_string()
                            })
                    }))
            })
            // 3-Question At-a-Glance Summary Strip:
            // (1) What are the sharks doing now? (2) What do I need to decide? (3) What remains to finish?
            .child({
                let quest_session_ids: HashSet<&str> = self
                    .sessions
                    .iter()
                    .filter(|s| s.quest_id.as_deref() == Some(quest.id.as_str()))
                    .map(|s| s.id.as_str())
                    .collect();
                let escalated_perm_count = self
                    .pending_permissions
                    .iter()
                    .filter(|p| quest_session_ids.contains(p.session_id.as_str()))
                    .count();
                let decision_count = escalated_perm_count
                    + priority.open_question_count
                    + usize::from(priority.has_pending_plan_approval)
                    + usize::from(priority.needs_completion_confirmation);

                let active_sharks: Vec<String> = board_tasks
                    .iter()
                    .filter(|t| {
                        matches!(
                            t.status,
                            Some(QuestTaskStatus::Running)
                                | Some(QuestTaskStatus::CompletionReported)
                        )
                    })
                    .take(3)
                    .map(|t| format!("🦈 {}: {}", t.assignee_label, t.title))
                    .collect();
                let q1_text = if !active_sharks.is_empty() {
                    active_sharks.join(" · ")
                } else if any_quest_session_running {
                    t(lang, "🦈 Party Leader が対応中", "🦈 Party Leader is active").to_string()
                } else if quest.status == QuestStatus::Completed {
                    t(lang, "✓ クエスト完了", "✓ Quest completed").to_string()
                } else {
                    t(lang, "待機中（稼働タスクなし）", "Idle (no active tasks)").to_string()
                };

                let q2_text = if decision_count > 0 {
                    match lang {
                        Language::Ja => format!("⚠ {decision_count} 件の判断が必要です"),
                        Language::En => format!("⚠ {decision_count} decision(s) needed"),
                    }
                } else {
                    t(lang, "✓ 現在の判断待ちなし", "✓ No decisions needed").to_string()
                };

                let remaining_tasks = total_tasks.saturating_sub(completed_tasks);
                let q3_text = if total_tasks == 0 {
                    if quest.status == QuestStatus::Clarifying {
                        t(lang, "目的・成功条件の整理中", "Clarifying objective & criteria")
                            .to_string()
                    } else {
                        t(lang, "実行計画の策定待ち", "Waiting for execution plan").to_string()
                    }
                } else if remaining_tasks == 0 {
                    if quest.status == QuestStatus::Completed {
                        t(lang, "すべてのタスク完了済み", "All tasks completed").to_string()
                    } else {
                        t(
                            lang,
                            "全タスク完了 · Quest Clear 確認待ち",
                            "All tasks done · awaiting Quest Clear",
                        )
                        .to_string()
                    }
                } else {
                    match lang {
                        Language::Ja => {
                            format!("残り {remaining_tasks} タスク ({completed_tasks}/{total_tasks} 完了)")
                        }
                        Language::En => {
                            format!("{remaining_tasks} task(s) left ({completed_tasks}/{total_tasks} done)")
                        }
                    }
                };

                div()
                    .h_flex()
                    .flex_wrap()
                    .gap_2()
                    // Q1: Now
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w(px(200.0))
                            .px_2p5()
                            .py_1p5()
                            .rounded(px(6.0))
                            .bg(theme.background)
                            .border_1()
                            .border_color(if !active_sharks.is_empty() {
                                Hsla::from(accent()).opacity(0.45)
                            } else {
                                theme.border
                            })
                            .gap_0p5()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(t(lang, "今、サメたちは何をしているか", "What sharks are doing")),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if !active_sharks.is_empty() {
                                        Hsla::from(accent_text())
                                    } else {
                                        theme.foreground
                                    })
                                    .truncate()
                                    .child(q1_text),
                            ),
                    )
                    // Q2: Decisions
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w(px(180.0))
                            .px_2p5()
                            .py_1p5()
                            .rounded(px(6.0))
                            .bg(if decision_count > 0 {
                                Hsla::from(status_amber()).opacity(0.12)
                            } else {
                                theme.background
                            })
                            .border_1()
                            .border_color(if decision_count > 0 {
                                Hsla::from(status_amber()).opacity(0.55)
                            } else {
                                theme.border
                            })
                            .gap_0p5()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(t(lang, "自分が判断すること", "Decisions for you")),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(if decision_count > 0 {
                                        Hsla::from(status_amber())
                                    } else {
                                        Hsla::from(status_green())
                                    })
                                    .truncate()
                                    .child(q2_text),
                            ),
                    )
                    // Q3: Remaining + Progress bar
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w(px(200.0))
                            .px_2p5()
                            .py_1p5()
                            .rounded(px(6.0))
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .gap_1()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(t(lang, "達成まであと何が必要か", "Remaining to goal")),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.foreground)
                                            .child(q3_text),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(5.0))
                                    .rounded_full()
                                    .bg(theme.border)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(progress_ratio))
                                            .bg(if completed_tasks == total_tasks && total_tasks > 0
                                            {
                                                status_green()
                                            } else {
                                                accent()
                                            }),
                                    ),
                            ),
                    )
            });

        // Operational Banners (Startup Recovery / QuotaExceeded / Completed Memory / Priority Approvals & Questions)
        let recovery_banners = self.render_board_operational_banners(
            quest,
            run,
            &priority,
            any_quest_session_running,
            theme,
            lang,
            cx,
        );

        // Global Inline Instruction Composer (when open from any tab)
        let instruction_bar = self.render_board_instruction_composer(quest, run, theme, lang, cx);

        // 5-View Tab Bar
        let tab_bar = div()
            .h_flex()
            .items_center()
            .gap_1()
            .px_5()
            .py_2()
            .bg(theme.background)
            .border_b_1()
            .border_color(theme.border)
            .children(QuestBoardTab::ALL.into_iter().map(|tab| {
                let active = self.quest_board_ui.active_tab == tab;
                let count_badge = match tab {
                    QuestBoardTab::Kanban => Some(total_tasks),
                    QuestBoardTab::Dag => Some(dag_layers.len()),
                    QuestBoardTab::Timeline => Some(timeline_entries.len()),
                    QuestBoardTab::Artifacts => Some(artifacts.len()),
                    QuestBoardTab::PartyQuota => Some(member_count),
                };
                let label = match count_badge {
                    Some(n) => format!("{} ({n})", tab.label(lang)),
                    None => tab.label(lang).to_string(),
                };
                Button::new(SharedString::from(format!("qb-tab-{}", tab.id_suffix())))
                    .small()
                    .when(active, |b| b.primary())
                    .when(!active, |b| b.ghost())
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.quest_board_ui.active_tab = tab;
                        if tab == QuestBoardTab::PartyQuota {
                            this.refresh_quotas(QUOTA_REFRESH_SOON, None);
                            this.refresh_stats(QUOTA_REFRESH_SOON);
                        }
                        cx.notify();
                    }))
            }));

        // Active View Body
        let body: AnyElement = match self.quest_board_ui.active_tab {
            QuestBoardTab::Kanban => self
                .render_board_kanban(quest, &board_tasks, theme, lang, cx)
                .into_any_element(),
            QuestBoardTab::Dag => self
                .render_board_dag(quest, &dag_layers, &board_tasks, theme, lang, cx)
                .into_any_element(),
            QuestBoardTab::Timeline => self
                .render_board_timeline(quest, &timeline_entries, theme, lang, cx)
                .into_any_element(),
            QuestBoardTab::Artifacts => self
                .render_board_artifacts(quest, &artifacts, theme, lang, cx)
                .into_any_element(),
            QuestBoardTab::PartyQuota => self
                .render_board_party_quota(quest, &board_tasks, theme, lang, cx)
                .into_any_element(),
        };

        div()
            .v_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(theme.background)
            .child(header)
            .when_some(recovery_banners, |el, b| el.child(b))
            .when_some(instruction_bar, |el, bar| el.child(bar))
            .child(tab_bar)
            .child(body)
    }

    /// Operational & Priority Action Banners rendered directly beneath the Quest Board header:
    /// - Startup Crash Recovery notice
    /// - QuotaExceeded safe-pause guidance + quick recovery action
    /// - Completed Quest summary & Project Memory consolidation / pending review CTA
    /// - Priority actions: AwaitingCompletion CTA, Inline Open Questions, and Pending Plan / Member Proposal approval!
    #[allow(clippy::too_many_arguments)]
    fn render_board_operational_banners(
        &self,
        quest: &Quest,
        run: Option<&QuestRun>,
        priority: &super::quest::QuestPrioritySummary,
        any_quest_session_running: bool,
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let mut items: Vec<AnyElement> = Vec::new();

        // 0. Escalated Permission Requests ("ユーザーの判断が必要です") & Leader Triage Status
        let quest_session_ids: HashSet<&str> = self
            .sessions
            .iter()
            .filter(|s| s.quest_id.as_deref() == Some(quest.id.as_str()))
            .map(|s| s.id.as_str())
            .collect();
        let triaging_count = self
            .quest_ui
            .triaging_permissions
            .values()
            .filter(|p| quest_session_ids.contains(p.session_id.as_str()))
            .count();
        if triaging_count > 0 {
            items.push(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_1p5()
                    .bg(accent().opacity(0.08))
                    .border_b_1()
                    .border_color(accent().opacity(0.3))
                    .text_xs()
                    .text_color(accent_text())
                    .child(match lang {
                        Language::Ja => format!(
                            "🦈 Party Leader がメンバーの権限要求（{triaging_count} 件）を一次確認中です…"
                        ),
                        Language::En => format!(
                            "🦈 Party Leader is triaging {triaging_count} member permission request(s)…"
                        ),
                    })
                    .into_any_element(),
            );
        }
        for perm in self
            .pending_permissions
            .iter()
            .filter(|p| quest_session_ids.contains(p.session_id.as_str()))
        {
            let rid_allow = perm.request_id.clone();
            let rid_deny = perm.request_id.clone();
            let allow_opt = super::runtime::pick_permission_option_id(&perm.options, true);
            let deny_opt = super::runtime::pick_permission_option_id(&perm.options, false);
            let sid_open = perm.session_id.clone();
            let pid_open = quest.project_id.clone();
            let qid_open = quest.id.clone();
            let session_title = self.session_title_by_id(&perm.session_id);
            let desc_preview = if perm.description.chars().count() > 200 {
                format!(
                    "{}…",
                    perm.description.chars().take(200).collect::<String>()
                )
            } else {
                perm.description.clone()
            };
            items.push(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .bg(status_amber().opacity(0.14))
                    .border_b_1()
                    .border_color(status_amber().opacity(0.5))
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(status_amber())
                                            .child(t(
                                                lang,
                                                "⚠ ユーザーの判断が必要です",
                                                "⚠ User decision required",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(format!("[{session_title}] {}", perm.title)),
                                    ),
                            )
                            .when(!desc_preview.trim().is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.foreground)
                                        .child(desc_preview),
                                )
                            }),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .when_some(allow_opt, |el, opt_id| {
                                el.child(
                                    Button::new(SharedString::from(format!(
                                        "qb-perm-allow-{}",
                                        perm.request_id
                                    )))
                                    .xsmall()
                                    .primary()
                                    .label(t(lang, "許可", "Allow"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.answer_permission(
                                            &rid_allow,
                                            Some(opt_id.clone()),
                                            window,
                                            cx,
                                        );
                                    })),
                                )
                            })
                            .child(
                                Button::new(SharedString::from(format!(
                                    "qb-perm-deny-{}",
                                    perm.request_id
                                )))
                                .xsmall()
                                .outline()
                                .label(t(lang, "拒否", "Deny"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.answer_permission(
                                        &rid_deny,
                                        deny_opt.clone(),
                                        window,
                                        cx,
                                    );
                                })),
                            )
                            .child(
                                Button::new(SharedString::from(format!(
                                    "qb-perm-jump-{}",
                                    perm.request_id
                                )))
                                .xsmall()
                                .ghost()
                                .label("↗")
                                .tooltip(t(lang, "セッションを開く", "Open session"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_quest_session_from_board(
                                        &pid_open,
                                        &qid_open,
                                        Some(sid_open.clone()),
                                        window,
                                        cx,
                                    );
                                    cx.notify();
                                })),
                            ),
                    )
                    .into_any_element(),
            );
        }

        // 1. Startup recovery banner
        if let (Some(r), Some(ref rec_report)) = (run, &self.quest_ui.startup_recovery_report) {
            if let Some(rec) = rec_report.recovered_runs.iter().find(|rr| rr.run_id == r.id) {
                let interrupted_label = if rec.interrupted_planned_task_ids.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", rec.interrupted_planned_task_ids.join(", "))
                };
                let rid_resume = r.id.clone();
                items.push(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_4()
                        .py_2()
                        .bg(status_amber().opacity(0.12))
                        .border_b_1()
                        .border_color(status_amber().opacity(0.4))
                        .child(
                            div()
                                .text_xs()
                                .flex_1()
                                .text_color(theme.foreground)
                                .child(match lang {
                                    Language::Ja => format!(
                                        "前回の未完了実行{interrupted_label}を安全に一時停止状態で復元しました。内容を確認してから再開できます。"
                                    ),
                                    Language::En => format!(
                                        "Safely paused interrupted run{interrupted_label} on startup. Review and click Resume to continue."
                                    ),
                                }),
                        )
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1()
                                .when(r.status == QuestRunStatus::Paused, |el| {
                                    el.child(
                                        Button::new("qb-recovery-resume-btn")
                                            .xsmall()
                                            .primary()
                                            .label(t(lang, "▶ 再開", "▶ Resume"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.resume_quest_execution(&rid_resume, cx);
                                                this.refresh_quest_board_state();
                                                cx.notify();
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("qb-recovery-dismiss-btn")
                                        .xsmall()
                                        .ghost()
                                        .label(t(lang, "閉じる", "Dismiss"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.dismiss_startup_recovery_report(cx);
                                        })),
                                ),
                        )
                        .into_any_element(),
                );
            }
        }

        // 2. QuotaExceeded safe-pause banner
        if let Some(r) = run {
            if let Some(guidance) = self.quest_ui.quota_pause_guidance.get(&r.id).cloned() {
                let quota_failed_task_id = self
                    .quest_board_ui
                    .run_tasks
                    .iter()
                    .find(|t| t.failure_kind == Some(TaskFailureKind::QuotaExhausted))
                    .map(|t| t.id.clone());
                items.push(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .px_4()
                        .py_2()
                        .bg(status_red().opacity(0.10))
                        .border_b_1()
                        .border_color(status_red().opacity(0.4))
                        .child(
                            div()
                                .text_xs()
                                .flex_1()
                                .text_color(theme.foreground)
                                .child(guidance),
                        )
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1()
                                .flex_shrink_0()
                                .child(
                                    Button::new("qb-quota-switch-provider-btn")
                                        .xsmall()
                                        .outline()
                                        .label(t(lang, "モデル/プロバイダ変更", "Switch Provider"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.quest_board_ui.active_tab =
                                                QuestBoardTab::PartyQuota;
                                            this.refresh_quotas(Duration::ZERO, None);
                                            cx.notify();
                                        })),
                                )
                                .when_some(quota_failed_task_id, |el, tid| {
                                    el.child(
                                        Button::new("qb-quota-retry-task-btn")
                                            .xsmall()
                                            .primary()
                                            .label(t(lang, "復旧して再試行", "Recover & Retry"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.retry_quest_task_execution(&tid, cx);
                                                this.refresh_quest_board_state();
                                                cx.notify();
                                            })),
                                    )
                                }),
                        )
                        .into_any_element(),
                );
            }
        }

        // 3. Completed Quest & Memory Consolidation Banner
        if quest.status == QuestStatus::Completed {
            let pid_mem = quest.project_id.clone();
            let qid_extract = quest.id.clone();
            let qid_inherit = quest.id.clone();
            let pid_extract = quest.project_id.clone();
            let pending_mem = self.quest_board_ui.pending_memory_proposals_count;
            let mem_enabled = self.config.memory.is_project_enabled(&quest.project_id);
            let is_extracting = self.quest_ui.consolidating_quest_ids.contains(&quest.id);
            let summary_preview = run
                .and_then(|r| {
                    r.completion_report
                        .as_ref()
                        .map(|rep| rep.summary.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .or(r.leader_summary.as_deref())
                })
                .map(str::to_string);

            items.push(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .bg(status_green().opacity(0.08))
                    .border_b_1()
                    .border_color(status_green().opacity(0.35))
                    .child(
                        div()
                            .v_flex()
                            .gap_0p5()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(status_green())
                                    .child(t(
                                        lang,
                                        "✓ クエスト完了済み — 知識のメモリー還元・後継クエスト作成が可能です",
                                        "✓ Quest Completed — Review extracted memory proposals or create a follow-up Quest",
                                    )),
                            )
                            .when_some(summary_preview, |el, s| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .truncate()
                                        .child(s),
                                )
                            }),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1p5()
                            .flex_shrink_0()
                            .when(mem_enabled && pending_mem > 0, |el| {
                                el.child(
                                    Button::new("qb-completed-review-memory-btn")
                                        .xsmall()
                                        .primary()
                                        .label(match lang {
                                            Language::Ja => {
                                                format!("承認待ちメモリーを確認 ({pending_mem}) →")
                                            }
                                            Language::En => {
                                                format!("Review Pending Memory ({pending_mem}) →")
                                            }
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.open_project_pending_memory(&pid_mem);
                                            cx.notify();
                                        })),
                                )
                            })
                            .when(mem_enabled, |el| {
                                el.child(
                                    Button::new("qb-completed-extract-memory-btn")
                                        .xsmall()
                                        .outline()
                                        .disabled(is_extracting)
                                        .label(if is_extracting {
                                            t(lang, "メモリー抽出中…", "Extracting…")
                                        } else {
                                            t(lang, "メモリー候補を抽出", "Extract Memory")
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.start_quest_memory_consolidation(
                                                pid_extract.clone(),
                                                qid_extract.clone(),
                                                false,
                                                cx,
                                            );
                                        })),
                                )
                            })
                            .child(
                                Button::new("qb-completed-inherit-btn")
                                    .xsmall()
                                    .outline()
                                    .label(t(lang, "継承して新規作成…", "Inherit & Create…"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_quest_inherit_modal(&qid_inherit, window, cx);
                                    })),
                            ),
                    )
                    .into_any_element(),
            );
        }

        // 4. Completion Confirmation Banner
        if priority.needs_completion_confirmation {
            let qid_clear = quest.id.clone();
            let eval_summary = run
                .and_then(|r| {
                    r.completion_report
                        .as_ref()
                        .map(|rep| rep.summary.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .or(r.leader_summary.as_deref())
                })
                .map(str::to_string);
            items.push(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .bg(status_green().opacity(0.10))
                    .border_b_1()
                    .border_color(status_green().opacity(0.45))
                    .child(
                        div()
                            .v_flex()
                            .gap_0p5()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(status_green())
                                    .child(t(
                                        lang,
                                        "⚡ 完了確認待ち — 最終報告と成功条件を確認してクエスト完了を確定してください",
                                        "⚡ Awaiting Completion — Review final report and success criteria to confirm Quest Clear",
                                    )),
                            )
                            .when_some(eval_summary, |el, s| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.foreground)
                                        .truncate()
                                        .child(s),
                                )
                            }),
                    )
                    .child(
                        Button::new("qb-banner-open-clear-btn")
                            .xsmall()
                            .primary()
                            .disabled(any_quest_session_running)
                            .label(t(lang, "✓ 完了確認ビューを開く", "✓ Open Clear Review"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_quest_clear_confirmation(&qid_clear, window, cx);
                            })),
                    )
                    .into_any_element(),
            );
        }

        // 5. Pending Plan / New Member Proposal Approval Card (directly actionable on Quest Board!)
        if priority.has_pending_plan_approval {
            if let Some(plan) = self.quest_board_ui.latest_plan.as_ref() {
                if plan.status == QuestPlanStatus::Proposed {
                    items.push(self.render_board_plan_approval_banner(
                        quest,
                        plan,
                        run,
                        any_quest_session_running,
                        theme,
                        lang,
                        cx,
                    ));
                }
            }
        }

        // 6. Inline Open Questions (answerable directly on Quest Board!)
        let open_questions: Vec<&QuestQuestion> = self
            .quest_board_ui
            .questions
            .iter()
            .filter(|q| q.status == QuestQuestionStatus::Open)
            .collect();
        if !open_questions.is_empty() {
            items.push(self.render_board_open_questions_banner(
                quest,
                &open_questions,
                theme,
                lang,
                cx,
            ));
        }

        if items.is_empty() {
            None
        } else {
            Some(
                div()
                    .id("qb-operational-banners")
                    .v_flex()
                    .max_h(px(280.0))
                    .overflow_y_scroll()
                    .children(items)
                    .into_any_element(),
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_board_plan_approval_banner(
        &self,
        quest: &Quest,
        plan: &QuestPlan,
        run: Option<&QuestRun>,
        any_quest_session_running: bool,
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_member_prop = is_member_proposal_plan(plan);
        let members_to_show = self
            .quest_ui
            .draft_members_by_plan
            .get(&plan.id)
            .filter(|m| !m.is_empty())
            .map(Vec::as_slice)
            .unwrap_or(&plan.party_members);
        let is_running_quest = quest.status == QuestStatus::Running
            && run.is_some_and(|r| r.status == QuestRunStatus::Running);
        let qid_approve = quest.id.clone();
        let pid_approve = plan.id.clone();
        let rev_approve = plan.revision;
        let rid_pause = run.map(|r| r.id.clone());
        let qid_reject = quest.id.clone();
        let pid_reject = plan.id.clone();
        let qid_revise = quest.id.clone();
        let proj_revise = quest.project_id.clone();
        let leader_revise = quest.leader_session_id.clone();

        let title_str = if is_member_prop {
            format!(
                "⚡ {} (v{})",
                t(
                    lang,
                    "新規メンバー / 権限変更提案（承認待ち）",
                    "New Member / Permission Proposal (Approval Required)",
                ),
                plan.revision
            )
        } else {
            format!(
                "⚡ {} (v{})",
                t(lang, "承認待ちの実行計画案", "Pending Execution Plan Approval"),
                plan.revision
            )
        };

        div()
            .v_flex()
            .gap_1p5()
            .px_4()
            .py_2p5()
            .bg(status_amber().opacity(0.09))
            .border_b_1()
            .border_color(status_amber().opacity(0.45))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .v_flex()
                            .gap_0p5()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(status_amber())
                                    .child(title_str),
                            )
                            .when(!plan.summary.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.foreground)
                                        .child(plan.summary.clone()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1p5()
                            .flex_shrink_0()
                            .child(
                                Button::new("qb-proposal-reject-btn")
                                    .xsmall()
                                    .ghost()
                                    .label(t(lang, "却下", "Reject"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.reject_quest_plan_proposal(
                                            &qid_reject,
                                            &pid_reject,
                                            cx,
                                        );
                                        this.refresh_quest_board_state();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("qb-proposal-revise-btn")
                                    .xsmall()
                                    .outline()
                                    .label(t(lang, "チャットで修正依頼", "Request Revision"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_quest_session_from_board(
                                            &proj_revise,
                                            &qid_revise,
                                            leader_revise.clone(),
                                            window,
                                            cx,
                                        );
                                        this.request_plan_revision(&qid_revise, window, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(if is_running_quest {
                                let rid_p = rid_pause.unwrap_or_default();
                                Button::new("qb-proposal-pause-approve-btn")
                                    .xsmall()
                                    .primary()
                                    .label(format!(
                                        "{} (v{rev_approve})",
                                        t(lang, "一時停止して承認", "Pause & Approve")
                                    ))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.pause_and_approve_quest_plan(
                                            &qid_approve,
                                            &rid_p,
                                            &pid_approve,
                                            rev_approve,
                                            cx,
                                        );
                                        this.refresh_quest_board_state();
                                        cx.notify();
                                    }))
                            } else {
                                Button::new("qb-proposal-approve-btn")
                                    .xsmall()
                                    .primary()
                                    .disabled(
                                        any_quest_session_running
                                            && quest.status == QuestStatus::Running,
                                    )
                                    .label(format!(
                                        "{} (v{rev_approve})",
                                        t(lang, "計画を承認", "Approve")
                                    ))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.approve_active_quest_plan(
                                            &qid_approve,
                                            &pid_approve,
                                            rev_approve,
                                            cx,
                                        );
                                        this.refresh_quest_board_state();
                                        cx.notify();
                                    }))
                            })
                            .when(!members_to_show.is_empty(), |el| {
                                let pid_all_fa = plan.id.clone();
                                el.child(
                                    Button::new(SharedString::from(format!(
                                        "qb-plan-all-fa-{}",
                                        plan.id
                                    )))
                                    .xsmall()
                                    .ghost()
                                    .label(t(lang, "⚡ 全員 Full Access", "⚡ All Full Access"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.set_all_draft_members_full_access(&pid_all_fa);
                                        cx.notify();
                                    })),
                                )
                            }),
                    ),
            )
            // Editable party roster chips (highlight Added / Modified members)
            .child(
                div()
                    .h_flex()
                    .flex_wrap()
                    .gap_1p5()
                    .children(members_to_show.iter().enumerate().map(|(m_idx, m)| {
                        let diff = diff_proposed_member(m, &self.quest_board_ui.run_members);
                        let prov_label = m.provider_id.as_deref().unwrap_or("default");
                        let mode_label = approval_mode_short(m.approval_mode);
                        let pid_cycle_p = plan.id.clone();
                        let pid_cycle_m = plan.id.clone();
                        let border_c: Hsla = match diff {
                            ProposedMemberDiff::Added => status_green().into(),
                            ProposedMemberDiff::Modified => status_amber().into(),
                            ProposedMemberDiff::Unchanged => theme.border,
                        };
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1p5()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .bg(theme.background)
                            .border_1()
                            .border_color(border_c)
                            .when(diff == ProposedMemberDiff::Added, |el| {
                                el.child(
                                    div()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(status_green().opacity(0.18))
                                        .text_xs()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(status_green())
                                        .child(t(lang, "新規", "NEW")),
                                )
                            })
                            .when(diff == ProposedMemberDiff::Modified, |el| {
                                el.child(
                                    div()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(status_amber().opacity(0.18))
                                        .text_xs()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(status_amber())
                                        .child(t(lang, "変更", "MOD")),
                                )
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(format!("{} [{}]", m.name, m.role)),
                            )
                            .child(
                                Button::new(("qb-prop-member-prov", m_idx))
                                    .xsmall()
                                    .outline()
                                    .label(prov_label.to_string())
                                    .tooltip(t(
                                        lang,
                                        "クリックでプロバイダを切り替え",
                                        "Click to cycle provider",
                                    ))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.cycle_draft_member_provider(&pid_cycle_p, m_idx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(("qb-prop-member-mode", m_idx))
                                    .xsmall()
                                    .ghost()
                                    .label(mode_label)
                                    .tooltip(t(
                                        lang,
                                        "クリックで権限モードを切り替え",
                                        "Click to cycle permission mode",
                                    ))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.cycle_draft_member_approval_mode(&pid_cycle_m, m_idx);
                                        cx.notify();
                                    })),
                            )
                    })),
            )
            .into_any_element()
    }

    fn render_board_open_questions_banner(
        &self,
        quest: &Quest,
        open_questions: &[&QuestQuestion],
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pid_chat = quest.project_id.clone();
        let qid_chat = quest.id.clone();
        let leader_chat = quest.leader_session_id.clone();

        let mut card = div()
            .v_flex()
            .gap_1p5()
            .px_4()
            .py_2()
            .bg(status_amber().opacity(0.07))
            .border_b_1()
            .border_color(status_amber().opacity(0.35))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(status_amber())
                            .child(format!(
                                "❓ {} ({})",
                                t(lang, "未回答の確認事項", "Open Questions"),
                                open_questions.len()
                            )),
                    )
                    .child(
                        Button::new("qb-questions-jump-chat")
                            .xsmall()
                            .ghost()
                            .label(t(lang, "チャットで回答", "Open Leader Chat"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_quest_session_from_board(
                                    &pid_chat,
                                    &qid_chat,
                                    leader_chat.clone(),
                                    window,
                                    cx,
                                );
                                cx.notify();
                            })),
                    ),
            );

        for (idx, q) in open_questions.iter().enumerate() {
            let is_answering =
                self.quest_board_ui.answering_question_id.as_deref() == Some(q.id.as_str());
            let qid_toggle = q.id.clone();
            let qid_dismiss = q.id.clone();
            let qid_submit = q.id.clone();

            let mut row = div()
                .v_flex()
                .gap_1()
                .p_2()
                .rounded_sm()
                .bg(theme.background)
                .border_1()
                .border_color(theme.border)
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .flex_1()
                                .text_color(theme.foreground)
                                .child(q.question.clone()),
                        )
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1()
                                .flex_shrink_0()
                                .child(
                                    Button::new(("qb-q-reply-toggle", idx))
                                        .xsmall()
                                        .outline()
                                        .label(t(lang, "自由回答", "Reply"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            if this
                                                .quest_board_ui
                                                .answering_question_id
                                                .as_deref()
                                                == Some(qid_toggle.as_str())
                                            {
                                                this.quest_board_ui.answering_question_id = None;
                                            } else {
                                                this.quest_board_ui.answering_question_id =
                                                    Some(qid_toggle.clone());
                                                this.quest_board_ui
                                                    .question_answer_input
                                                    .update(cx, |s, cx| {
                                                        s.set_value("", window, cx);
                                                        s.focus(window, cx);
                                                    });
                                            }
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new(("qb-q-dismiss", idx))
                                        .xsmall()
                                        .ghost()
                                        .label(t(lang, "スキップ", "Dismiss"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.dismiss_quest_question_ui(&qid_dismiss, cx);
                                            this.refresh_quest_board_state();
                                            cx.notify();
                                        })),
                                ),
                        ),
                );

            if !q.options.is_empty() {
                row = row.child(div().h_flex().flex_wrap().gap_1().children(
                    q.options.iter().enumerate().map(|(opt_idx, opt)| {
                        let qid_opt = q.id.clone();
                        let opt_val = opt.clone();
                        Button::new(("qb-q-opt", idx * 32 + opt_idx))
                            .xsmall()
                            .outline()
                            .label(opt.clone())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.answer_quest_question_ui(&qid_opt, opt_val.clone(), cx);
                                this.refresh_quest_board_state();
                                cx.notify();
                            }))
                    }),
                ));
            }

            if is_answering {
                row = row.child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div().flex_1().child(
                                Input::new(&self.quest_board_ui.question_answer_input).xsmall(),
                            ),
                        )
                        .child(
                            Button::new(("qb-q-submit", idx))
                                .xsmall()
                                .primary()
                                .label(t(lang, "送信", "Send"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let val = this
                                        .quest_board_ui
                                        .question_answer_input
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .to_string();
                                    if !val.is_empty() {
                                        this.answer_quest_question_ui(&qid_submit, val, cx);
                                        this.refresh_quest_board_state();
                                        cx.notify();
                                    }
                                })),
                        ),
                );
            }

            card = card.child(row);
        }

        card.into_any_element()
    }

    fn render_board_instruction_composer(
        &self,
        quest: &Quest,
        run: Option<&QuestRun>,
        _theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let target = self.quest_board_ui.instruction_target.as_ref()?;
        let task_suffix = self
            .quest_board_ui
            .instruction_task_id
            .as_deref()
            .and_then(|tid| {
                self.quest_board_ui
                    .run_tasks
                    .iter()
                    .find(|t| t.id == tid)
                    .map(|t| format!(" ([{}])", t.planned_task_id))
            })
            .unwrap_or_default();

        let target_label = match target {
            None => t(
                lang,
                "Party Leader への追加指示",
                "Additional instruction for Party Leader",
            )
            .to_string(),
            Some(mid) => {
                let m_name = self
                    .quest_board_ui
                    .run_members
                    .iter()
                    .find(|m| &m.id == mid)
                    .map(|m| m.name.as_str())
                    .unwrap_or("Member");
                match lang {
                    Language::Ja => format!("{m_name} への追加指示{task_suffix}"),
                    Language::En => format!("Additional instruction for {m_name}{task_suffix}"),
                }
            }
        };

        let target_clone = target.clone();
        let qid_send = quest.id.clone();
        let rid_send = run.map(|r| r.id.clone());
        let tid_send = self.quest_board_ui.instruction_task_id.clone();

        Some(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .px_5()
                .py_2()
                .bg(accent().opacity(0.08))
                .border_b_1()
                .border_color(accent().opacity(0.4))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(accent_text())
                        .flex_shrink_0()
                        .child(target_label),
                )
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(&self.quest_board_ui.instruction_input).xsmall()),
                )
                .child(
                    Button::new("qb-send-instruction-btn")
                        .xsmall()
                        .primary()
                        .label(t(lang, "送信", "Send"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let text = this
                                .quest_board_ui
                                .instruction_input
                                .read(cx)
                                .value()
                                .to_string();
                            let ok = match (&target_clone, &rid_send) {
                                (None, _) => this.send_additional_instruction_to_leader(
                                    &qid_send, &text, cx,
                                ),
                                (Some(mid), Some(rid)) => this
                                    .send_additional_instruction_to_member(
                                        rid,
                                        mid,
                                        tid_send.as_deref(),
                                        &text,
                                        cx,
                                    ),
                                (Some(_), None) => false,
                            };
                            if ok {
                                this.quest_board_ui.instruction_target = None;
                                this.quest_board_ui.instruction_task_id = None;
                                this.quest_board_ui
                                    .instruction_input
                                    .update(cx, |s, cx| s.set_value("", window, cx));
                                this.refresh_quest_board_state();
                                cx.notify();
                            }
                        })),
                )
                .child(
                    Button::new("qb-cancel-instruction-btn")
                        .xsmall()
                        .ghost()
                        .label(t(lang, "閉じる", "Close"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.quest_board_ui.instruction_target = None;
                            this.quest_board_ui.instruction_task_id = None;
                            cx.notify();
                        })),
                ),
        )
    }

    /// 1. Kanban View (6 distinct status columns: Pending / Ready / Running / Blocked / Completed / Failed)
    fn render_board_kanban(
        &self,
        quest: &Quest,
        tasks: &[BoardTaskItem],
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_planned_only = self.quest_board_ui.latest_run.is_none();
        let selected_task = self
            .quest_board_ui
            .selected_task_id
            .as_deref()
            .and_then(|pid| tasks.iter().find(|t| t.planned_id == pid));

        let columns_row = div()
            .id("qb-kanban-columns")
            .h_flex()
            .flex_1()
            .min_h_0()
            .gap_2p5()
            .overflow_x_scroll()
            .children(KanbanColumn::ALL.into_iter().map(|col| {
                let col_tasks: Vec<&BoardTaskItem> = tasks
                    .iter()
                    .filter(|t| KanbanColumn::from_status(t.status) == col)
                    .collect();
                let col_color = col.color(theme);

                div()
                    .v_flex()
                    .w(px(228.0))
                    .min_w(px(210.0))
                    .flex_1()
                    .h_full()
                    .rounded(px(8.0))
                    .bg(theme.sidebar)
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .px_2p5()
                            .py_2()
                            .border_b_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .w(px(8.0))
                                            .h(px(8.0))
                                            .rounded_full()
                                            .bg(col_color),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(theme.foreground)
                                            .child(col.title(lang)),
                                    ),
                            )
                            .child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(theme.background)
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.muted_foreground)
                                    .child(col_tasks.len().to_string()),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("qb-kanban-col-{col:?}")))
                            .v_flex()
                            .flex_1()
                            .min_h_0()
                            .gap_2()
                            .p_2()
                            .overflow_y_scroll()
                            .when(col_tasks.is_empty(), |el| {
                                el.child(
                                    div()
                                        .py_4()
                                        .px_2()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(t(lang, "タスクなし", "No tasks")),
                                )
                            })
                            .children(col_tasks.into_iter().map(|task| {
                                let is_sel = self.quest_board_ui.selected_task_id.as_deref()
                                    == Some(task.planned_id.as_str());
                                let tid_click = task.planned_id.clone();
                                let s_color = task_status_color(task.status, theme);
                                let pid_jump = quest.project_id.clone();
                                let qid_jump = quest.id.clone();
                                let sid_jump = task.assignee_session_id.clone();
                                let is_quota_fail =
                                    task.failure_kind == Some(TaskFailureKind::QuotaExhausted);

                                div()
                                    .id(SharedString::from(format!(
                                        "qb-kanban-card-{}",
                                        task.planned_id
                                    )))
                                    .v_flex()
                                    .gap_1()
                                    .p_2p5()
                                    .rounded(px(6.0))
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(if is_sel {
                                        Hsla::from(accent())
                                    } else {
                                        theme.border
                                    })
                                    .cursor_pointer()
                                    .hover(|s| s.border_color(accent().opacity(0.6)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if this.quest_board_ui.selected_task_id.as_deref()
                                            == Some(tid_click.as_str())
                                        {
                                            this.quest_board_ui.selected_task_id = None;
                                        } else {
                                            this.quest_board_ui.selected_task_id =
                                                Some(tid_click.clone());
                                        }
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .px_1()
                                                            .py_0p5()
                                                            .rounded_sm()
                                                            .bg(s_color.opacity(0.14))
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(s_color)
                                                            .child(task.planned_id.clone()),
                                                    )
                                                    .when(is_quota_fail, |el| {
                                                        el.child(
                                                            div()
                                                                .px_1()
                                                                .py_0p5()
                                                                .rounded_sm()
                                                                .bg(status_red().opacity(0.16))
                                                                .text_xs()
                                                                .font_weight(FontWeight::BOLD)
                                                                .text_color(status_red())
                                                                .child(t(lang, "利用枠超過", "Quota")),
                                                        )
                                                    }),
                                            )
                                            .when(task.can_run_parallel, |el| {
                                                el.child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(theme.muted_foreground)
                                                        .child(t(lang, "並列", "Parallel")),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.foreground)
                                            .child(task.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .truncate()
                                                    .child(format!("@{}", task.assignee_label)),
                                            )
                                            .when_some(sid_jump, |el, sid| {
                                                let card_pid = task.planned_id.clone();
                                                el.child(
                                                    Button::new(SharedString::from(format!(
                                                        "qb-kanban-card-sess-{card_pid}"
                                                    )))
                                                    .xsmall()
                                                    .ghost()
                                                    .label("↗")
                                                    .tooltip(t(
                                                        lang,
                                                        "担当メンバーのセッションを開く",
                                                        "Open assigned member session",
                                                    ))
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.open_quest_session_from_board(
                                                                &pid_jump,
                                                                &qid_jump,
                                                                Some(sid.clone()),
                                                                window,
                                                                cx,
                                                            );
                                                            cx.notify();
                                                        },
                                                    )),
                                                )
                                            }),
                                    )
                                    .when(!task.depends_on.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child(format!(
                                                    "← {}",
                                                    task.depends_on.join(", ")
                                                )),
                                        )
                                    })
                                    .when(task.attempt_count > 0 || task.artifact_count > 0, |el| {
                                        let mut meta = Vec::new();
                                        if task.attempt_count > 0 {
                                            meta.push(format!(
                                                "#{} / {}",
                                                task.attempt_count,
                                                task.max_retries + 1
                                            ));
                                        }
                                        if task.artifact_count > 0 {
                                            meta.push(format!("📎 {}", task.artifact_count));
                                        }
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child(meta.join(" · ")),
                                        )
                                    })
                                    .when_some(task.blocker_reason.as_ref(), |el, reason| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(status_amber())
                                                .truncate()
                                                .child(format!("⚠ {reason}")),
                                        )
                                    })
                                    .when_some(task.error.as_ref(), |el, err| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(status_red())
                                                .truncate()
                                                .child(format!("✖ {err}")),
                                        )
                                    })
                                    .when_some(task.result_summary.as_ref(), |el, res| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(status_green())
                                                .truncate()
                                                .child(format!("✓ {res}")),
                                        )
                                    })
                            })),
                    )
            }));

        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .p_4()
            .when(is_planned_only && !tasks.is_empty(), |el| {
                el.child(
                    div()
                        .px_3()
                        .py_1p5()
                        .rounded(px(6.0))
                        .bg(theme.sidebar)
                        .border_1()
                        .border_color(theme.border)
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(t(
                            lang,
                            "実行開始前のため、最新の実行計画タスクをプレビュー表示しています。",
                            "Showing tasks from the latest plan (execution has not started yet).",
                        )),
                )
            })
            .when(tasks.is_empty(), |el| {
                // Reference Layout #2: during Clarifying, show a live Quest Definition card
                // alongside the right-hand Party Leader chat instead of a bare empty box.
                let mem_enabled = self.config.memory.is_project_enabled(&quest.project_id);
                el.child(
                    div()
                        .v_flex()
                        .gap_3()
                        .p_4()
                        .rounded(px(10.0))
                        .bg(theme.sidebar)
                        .border_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .justify_between()
                                .pb_2()
                                .border_b_1()
                                .border_color(theme.border)
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(theme.foreground)
                                        .child(t(lang, "Quest Definition（目的整理）", "Quest Definition")),
                                )
                                .when(mem_enabled, |el| {
                                    el.child(
                                        div()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(status_green().opacity(0.14))
                                            .text_xs()
                                            .text_color(status_green())
                                            .child("✓ Project Memory"),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .v_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .v_flex()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.muted_foreground)
                                                .child(t(lang, "目的", "Objective")),
                                        )
                                        .child(
                                            div()
                                                .text_sm()
                                                .text_color(theme.foreground)
                                                .child(if quest.goal.trim().is_empty() {
                                                    t(lang, "Party Leader と対話して整理中…", "Clarifying with Party Leader…")
                                                        .to_string()
                                                } else {
                                                    quest.goal.clone()
                                                }),
                                        ),
                                )
                                .when(!quest.background.trim().is_empty(), |el| {
                                    el.child(
                                        div()
                                            .v_flex()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme.muted_foreground)
                                                    .child(t(lang, "背景", "Background")),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.foreground)
                                                    .child(quest.background.clone()),
                                            ),
                                    )
                                })
                                .child(
                                    div()
                                        .v_flex()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.muted_foreground)
                                                .child(t(lang, "成功条件", "Success Criteria")),
                                        )
                                        .when(quest.success_criteria.is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child(t(lang, "未確定", "Not finalized yet")),
                                            )
                                        })
                                        .children(quest.success_criteria.iter().map(|c| {
                                            div()
                                                .text_xs()
                                                .text_color(theme.foreground)
                                                .child(format!("• {c}"))
                                        })),
                                )
                                .when(!quest.constraints.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .v_flex()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme.muted_foreground)
                                                    .child(t(lang, "制約", "Constraints")),
                                            )
                                            .children(quest.constraints.iter().map(|c| {
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.foreground)
                                                    .child(format!("• {c}"))
                                            })),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(t(
                                    lang,
                                    "右側の Party Leader と対話して目的が固まると、実行計画とタスクが自動的にここに展開されます。",
                                    "Chat with Party Leader on the right; once aligned, the execution plan and tasks will appear here.",
                                )),
                        ),
                )
            })
            .when(!tasks.is_empty(), |el| el.child(columns_row))
            // Reference Layout #1: Bottom live PARTY shark avatar strip
            .when(
                !self.quest_board_ui.run_members.is_empty()
                    || self
                        .quest_board_ui
                        .latest_plan
                        .as_ref()
                        .is_some_and(|p| !p.party_members.is_empty()),
                |el| {
                    let q_pid_strip = quest.project_id.clone();
                    let q_id_strip = quest.id.clone();
                    let leader_sid_strip = quest.leader_session_id.clone();
                    let leader_active = leader_sid_strip
                        .as_deref()
                        .is_some_and(|sid| self.is_session_running(sid));
                    let total_party = 1
                        + if !self.quest_board_ui.run_members.is_empty() {
                            self.quest_board_ui.run_members.len()
                        } else {
                            self.quest_board_ui
                                .latest_plan
                                .as_ref()
                                .map(|p| p.party_members.len())
                                .unwrap_or(0)
                        };
                    let mut strip = div()
                        .h_flex()
                        .items_center()
                        .flex_wrap()
                        .gap_3()
                        .px_3()
                        .py_2()
                        .rounded(px(8.0))
                        .bg(theme.sidebar)
                        .border_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme.muted_foreground)
                                .child(format!("PARTY · {total_party}")),
                        )
                        // Party Leader avatar pill
                        .child({
                            let pid_l = q_pid_strip.clone();
                            let qid_l = q_id_strip.clone();
                            div()
                                .id("qb-party-strip-leader")
                                .h_flex()
                                .items_center()
                                .gap_1p5()
                                .px_2()
                                .py_1()
                                .rounded_full()
                                .bg(theme.background)
                                .border_1()
                                .border_color(if leader_active {
                                    Hsla::from(accent()).opacity(0.6)
                                } else {
                                    theme.border
                                })
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_quest_session_from_board(
                                        &pid_l,
                                        &qid_l,
                                        leader_sid_strip.clone(),
                                        window,
                                        cx,
                                    );
                                    cx.notify();
                                }))
                                .child(div().text_xs().child("🦈"))
                                .child(
                                    div()
                                        .w(px(7.0))
                                        .h(px(7.0))
                                        .rounded_full()
                                        .bg(if leader_active {
                                            Hsla::from(accent_text())
                                        } else {
                                            Hsla::from(status_green())
                                        }),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child("Leader"),
                                )
                        });

                    if !self.quest_board_ui.run_members.is_empty() {
                        for (idx, m) in self.quest_board_ui.run_members.iter().enumerate() {
                            let dot_color: Hsla = match m.status {
                                PartyMemberStatus::Working => accent_text().into(),
                                PartyMemberStatus::Completed => status_green().into(),
                                PartyMemberStatus::Blocked
                                | PartyMemberStatus::Paused
                                | PartyMemberStatus::WaitingApproval => status_amber().into(),
                                PartyMemberStatus::Failed => status_red().into(),
                                PartyMemberStatus::Idle => theme.muted_foreground,
                            };
                            let pid_m = q_pid_strip.clone();
                            let qid_m = q_id_strip.clone();
                            let sid_m = m.session_id.clone();
                            strip = strip.child(
                                div()
                                    .id(SharedString::from(format!("qb-party-strip-m-{idx}")))
                                    .h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .px_2()
                                    .py_1()
                                    .rounded_full()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(if m.status == PartyMemberStatus::Working {
                                        Hsla::from(accent()).opacity(0.6)
                                    } else {
                                        theme.border
                                    })
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if sid_m.is_some() {
                                            this.open_quest_session_from_board(
                                                &pid_m,
                                                &qid_m,
                                                sid_m.clone(),
                                                window,
                                                cx,
                                            );
                                        } else {
                                            this.quest_board_ui.active_tab =
                                                QuestBoardTab::PartyQuota;
                                        }
                                        cx.notify();
                                    }))
                                    .child(div().text_xs().child("🦈"))
                                    .child(
                                        div()
                                            .w(px(7.0))
                                            .h(px(7.0))
                                            .rounded_full()
                                            .bg(dot_color),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.foreground)
                                            .child(m.role.clone()),
                                    ),
                            );
                        }
                    } else if let Some(ref plan) = self.quest_board_ui.latest_plan {
                        for (idx, m) in plan.party_members.iter().enumerate() {
                            strip = strip.child(
                                div()
                                    .id(SharedString::from(format!("qb-party-strip-p-{idx}")))
                                    .h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .px_2()
                                    .py_1()
                                    .rounded_full()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .child(div().text_xs().child("🦈"))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(m.role.clone()),
                                    ),
                            );
                        }
                    }
                    el.child(strip)
                },
            )
            .when_some(selected_task, |el, task| {
                el.child(self.render_selected_task_inspector(quest, task, theme, lang, cx))
            })
    }

    fn render_selected_task_inspector(
        &self,
        quest: &Quest,
        task: &BoardTaskItem,
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let s_color = task_status_color(task.status, theme);
        let status_text = task
            .status
            .map(|s| s.as_str())
            .unwrap_or(t(lang, "計画中", "planned"));
        let pid_open = quest.project_id.clone();
        let qid_open = quest.id.clone();
        let member_sid = task.assignee_session_id.clone();
        let retry_tid = task.runtime_id.clone();
        let cancel_tid = task.runtime_id.clone();
        let inst_member_id = task.assigned_party_member_id.clone();
        let inst_task_id = task.runtime_id.clone();
        let dispatch_rid = self.quest_board_ui.latest_run.as_ref().map(|r| r.id.clone());
        let run_can_instruct = self.quest_board_ui.latest_run.as_ref().is_some_and(|r| {
            matches!(
                r.status,
                QuestRunStatus::Running
                    | QuestRunStatus::Paused
                    | QuestRunStatus::AwaitingCompletion
            )
        });
        let is_quota_failure = task.failure_kind == Some(TaskFailureKind::QuotaExhausted);

        div()
            .v_flex()
            .gap_1p5()
            .p_3()
            .rounded(px(8.0))
            .bg(theme.sidebar)
            .border_1()
            .border_color(accent().opacity(0.5))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(format!("[{}] {}", task.planned_id, task.title)),
                            )
                            .child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(s_color.opacity(0.15))
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(s_color)
                                    .child(status_text),
                            )
                            .when_some(task.failure_kind, |el, fk| {
                                el.child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(status_red().opacity(0.14))
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(status_red())
                                        .child(fk.as_str()),
                                )
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("@{}", task.assignee_label)),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .flex_wrap()
                            .gap_1()
                            .flex_shrink_0()
                            .when_some(
                                dispatch_rid.filter(|_| task.can_dispatch_ready),
                                |el, rid| {
                                    el.child(
                                        Button::new("qb-inspector-dispatch-btn")
                                            .xsmall()
                                            .primary()
                                            .label(t(lang, "実行", "Dispatch"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.dispatch_ready_quest_tasks(&rid, cx);
                                                this.refresh_quest_board_state();
                                                cx.notify();
                                            })),
                                    )
                                },
                            )
                            .when_some(
                                retry_tid.filter(|_| task.can_retry_task),
                                |el, tid| {
                                    el.child(
                                        Button::new("qb-inspector-retry-btn")
                                            .xsmall()
                                            .when(is_quota_failure, |b| b.primary())
                                            .when(!is_quota_failure, |b| b.outline())
                                            .label(if is_quota_failure {
                                                t(lang, "復旧して再試行", "Recover & Retry")
                                            } else {
                                                t(lang, "再試行", "Retry")
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.retry_quest_task_execution(&tid, cx);
                                                this.refresh_quest_board_state();
                                                cx.notify();
                                            })),
                                    )
                                },
                            )
                            .when_some(
                                cancel_tid.filter(|_| task.can_cancel_task),
                                |el, tid| {
                                    el.child(
                                        Button::new("qb-inspector-cancel-task-btn")
                                            .xsmall()
                                            .ghost()
                                            .label(t(lang, "タスク中止", "Cancel Task"))
                                            .tooltip(t(
                                                lang,
                                                "このタスクを中止し、実行中ならメンバーセッションを停止します",
                                                "Cancel this task and stop its active member turn if running",
                                            ))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.cancel_quest_task_execution(&tid, None, cx);
                                                this.refresh_quest_board_state();
                                                cx.notify();
                                            })),
                                    )
                                },
                            )
                            .when_some(
                                inst_member_id.filter(|_| run_can_instruct),
                                |el, mid| {
                                    el.child(
                                        Button::new("qb-inspector-instruct-btn")
                                            .xsmall()
                                            .ghost()
                                            .label(t(lang, "担当へ指示", "Instruct"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.quest_board_ui.instruction_target =
                                                    Some(Some(mid.clone()));
                                                this.quest_board_ui.instruction_task_id =
                                                    inst_task_id.clone();
                                                this.quest_board_ui.instruction_input.update(
                                                    cx,
                                                    |s, cx| {
                                                        s.set_value("", window, cx);
                                                        s.focus(window, cx);
                                                    },
                                                );
                                                cx.notify();
                                            })),
                                    )
                                },
                            )
                            .when_some(member_sid, |el, sid| {
                                el.child(
                                    Button::new("qb-inspector-open-session-btn")
                                        .xsmall()
                                        .outline()
                                        .label(t(lang, "メンバーセッション", "Open Session"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_quest_session_from_board(
                                                &pid_open,
                                                &qid_open,
                                                Some(sid.clone()),
                                                window,
                                                cx,
                                            );
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(
                                Button::new("qb-inspector-close-btn")
                                    .xsmall()
                                    .ghost()
                                    .label("×")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.quest_board_ui.selected_task_id = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .when(!task.description.is_empty(), |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(task.description.clone()),
                )
            })
            .when(!task.acceptance_criteria.is_empty(), |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(format!(
                            "{}: {}",
                            t(lang, "受入条件", "Acceptance Criteria"),
                            task.acceptance_criteria.join(" / ")
                        )),
                )
            })
            .when_some(task.result_summary.as_ref(), |el, res| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(status_green())
                        .child(format!("✓ {res}")),
                )
            })
            .when_some(task.blocker_reason.as_ref(), |el, reason| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(status_amber())
                        .child(format!("⚠ {reason}")),
                )
            })
            .when_some(task.error.as_ref(), |el, err| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(status_red())
                        .child(format!("✖ {err}")),
                )
            })
            .when(!task.progress_notes.is_empty(), |el| {
                let recent: Vec<String> = task
                    .progress_notes
                    .iter()
                    .rev()
                    .take(3)
                    .cloned()
                    .collect();
                el.child(
                    div()
                        .v_flex()
                        .gap_0p5()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.muted_foreground)
                                .child(format!(
                                    "{} ({})",
                                    t(lang, "進捗メモ", "Progress Notes"),
                                    task.progress_notes.len()
                                )),
                        )
                        .children(recent.into_iter().map(|note| {
                            div()
                                .pl_2()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!("• {note}"))
                        })),
                )
            })
    }

    /// 2. DAG Dependency Graph View (with shared Selected Task Inspector)
    fn render_board_dag(
        &self,
        quest: &Quest,
        layers: &[Vec<DagNode>],
        tasks: &[BoardTaskItem],
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let selected_id = self.quest_board_ui.selected_task_id.as_deref();
        let selected_task =
            selected_id.and_then(|pid| tasks.iter().find(|t| t.planned_id == pid));
        let selected_node = selected_id.and_then(|sid| {
            layers
                .iter()
                .flatten()
                .find(|n| n.task.planned_id == sid)
        });
        let upstream_set: HashSet<&str> = selected_node
            .map(|n| n.task.depends_on.iter().map(String::as_str).collect())
            .unwrap_or_default();
        let downstream_set: HashSet<&str> = selected_node
            .map(|n| n.dependents.iter().map(String::as_str).collect())
            .unwrap_or_default();

        let total_edges: usize = layers
            .iter()
            .flatten()
            .map(|n| n.task.depends_on.len())
            .sum();

        // Reference Layout #5: Top-down layered DAG flow (centered stages with vertical connectors)
        let graph = div()
            .id("qb-dag-scroll")
            .v_flex()
            .flex_1()
            .min_h_0()
            .items_center()
            .gap_2()
            .py_2()
            .overflow_y_scroll()
            .children(layers.iter().enumerate().flat_map(|(stage_idx, nodes)| {
                let mut elems: Vec<AnyElement> = Vec::new();
                if stage_idx > 0 {
                    elems.push(
                        div()
                            .v_flex()
                            .items_center()
                            .justify_center()
                            .py_0p5()
                            .child(div().w(px(2.0)).h(px(14.0)).bg(theme.border))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.muted_foreground)
                                    .child("↓"),
                            )
                            .into_any_element(),
                    );
                }

                let stage_col = div()
                    .h_flex()
                    .flex_wrap()
                    .items_stretch()
                    .justify_center()
                    .gap_3()
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded(px(8.0))
                    .bg(theme.sidebar.opacity(0.45))
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .w_full()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .pb_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "{} {}",
                                        t(lang, "ステージ", "Stage"),
                                        stage_idx + 1
                                    )),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "{} {}",
                                        nodes.len(),
                                        t(lang, "タスク", "task(s)")
                                    )),
                            ),
                    )
                    .children(nodes.iter().map(|node| {
                        let pid = node.task.planned_id.as_str();
                        let is_selected = selected_id == Some(pid);
                        let is_upstream = upstream_set.contains(pid);
                        let is_downstream = downstream_set.contains(pid);
                        let s_color = task_status_color(node.task.status, theme);
                        let border_color: Hsla = if is_selected {
                            accent().into()
                        } else if is_upstream {
                            status_amber().into()
                        } else if is_downstream {
                            status_green().into()
                        } else {
                            s_color.opacity(0.45)
                        };
                        let relation_tag = if is_selected {
                            Some((t(lang, "選択中", "Selected"), accent_text()))
                        } else if is_upstream {
                            Some((t(lang, "前提タスク", "Prerequisite"), status_amber()))
                        } else if is_downstream {
                            Some((t(lang, "後続タスク", "Downstream"), status_green()))
                        } else {
                            None
                        };
                        let click_pid = node.task.planned_id.clone();
                        let pid_jump = quest.project_id.clone();
                        let qid_jump = quest.id.clone();
                        let sid_jump = node.task.assignee_session_id.clone();

                        div()
                            .id(SharedString::from(format!("qb-dag-node-{pid}")))
                            .v_flex()
                            .gap_1()
                            .p_2p5()
                            .rounded(px(6.0))
                            .bg(theme.background)
                            .border_1()
                            .border_color(border_color)
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.quest_board_ui.selected_task_id.as_deref()
                                    == Some(click_pid.as_str())
                                {
                                    this.quest_board_ui.selected_task_id = None;
                                } else {
                                    this.quest_board_ui.selected_task_id = Some(click_pid.clone());
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_1()
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .px_1()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .bg(s_color.opacity(0.15))
                                                    .text_xs()
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(s_color)
                                                    .child(node.task.planned_id.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(s_color)
                                                    .child(
                                                        node.task
                                                            .status
                                                            .map(|s| s.as_str())
                                                            .unwrap_or("planned"),
                                                    ),
                                            ),
                                    )
                                    .when_some(relation_tag, |el, (lbl, col)| {
                                        el.child(
                                            div()
                                                .px_1()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(col.opacity(0.14))
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(col)
                                                .child(lbl),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(node.task.title.clone()),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .truncate()
                                            .child(format!("@{}", node.task.assignee_label)),
                                    )
                                    .when_some(sid_jump, |el, sid| {
                                        let node_pid = node.task.planned_id.clone();
                                        el.child(
                                            Button::new(SharedString::from(format!(
                                                "qb-dag-sess-{node_pid}"
                                            )))
                                            .xsmall()
                                            .ghost()
                                            .label("↗")
                                            .tooltip(t(
                                                lang,
                                                "担当メンバーのセッションを開く",
                                                "Open assigned member session",
                                            ))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.open_quest_session_from_board(
                                                    &pid_jump,
                                                    &qid_jump,
                                                    Some(sid.clone()),
                                                    window,
                                                    cx,
                                                );
                                                cx.notify();
                                            })),
                                        )
                                    }),
                            )
                            .when(!node.task.depends_on.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(format!(
                                            "{}: {}",
                                            t(lang, "依存", "Depends on"),
                                            node.task.depends_on.join(", ")
                                        )),
                                )
                            })
                            .when(!node.dependents.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(format!(
                                            "{}: {}",
                                            t(lang, "後続", "Unlocks"),
                                            node.dependents.join(", ")
                                        )),
                                )
                            })
                    }))
                    .into_any_element();

                elems.push(stage_col);
                elems
            }));

        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .p_4()
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "{} {} · {} {} — {}",
                                layers.len(),
                                t(lang, "ステージ", "stage(s)"),
                                total_edges,
                                t(lang, "依存エッジ", "dependency edge(s)"),
                                t(
                                    lang,
                                    "ノードをクリックすると前提・後続タスクを強調表示し詳細操作できます",
                                    "Click a node to highlight prerequisites, downstream tasks, and actions",
                                )
                            )),
                    ),
            )
            .when(layers.is_empty(), |el| {
                el.child(board_empty_card(
                    t(lang, "依存関係グラフがありません", "No dependency graph yet"),
                    t(
                        lang,
                        "タスクを含む実行計画が作成されると、トポロジカル順のステージ別 DAG が表示されます。",
                        "A stage-layered DAG will appear once a plan with tasks is available.",
                    ),
                    theme,
                ))
            })
            .when(!layers.is_empty(), |el| el.child(graph))
            .when_some(selected_task, |el, task| {
                el.child(self.render_selected_task_inspector(quest, task, theme, lang, cx))
            })
    }

    /// 3. Execution Timeline View (clickable attempt spans + filterable event/instruction stream + session jump)
    fn render_board_timeline(
        &self,
        quest: &Quest,
        entries: &[TimelineEntry],
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let spans = self
            .quest_board_ui
            .latest_run
            .as_ref()
            .map(|run| {
                compute_attempt_spans(
                    run,
                    &self.quest_board_ui.run_tasks,
                    &self.quest_board_ui.run_members,
                    &self.quest_board_ui.run_attempts,
                    Utc::now(),
                )
            })
            .unwrap_or_default();

        let active_cat = self.quest_board_ui.timeline_category_filter;
        let filtered_entries: Vec<&TimelineEntry> = entries
            .iter()
            .filter(|e| active_cat.is_none_or(|c| e.category == c))
            .collect();

        let cats: [Option<TimelineCategory>; 6] = [
            None,
            Some(TimelineCategory::Attempt),
            Some(TimelineCategory::LeaderEvent),
            Some(TimelineCategory::Instruction),
            Some(TimelineCategory::Milestone),
            Some(TimelineCategory::Question),
        ];

        div()
            .id("qb-timeline-scroll")
            .v_flex()
            .flex_1()
            .min_h_0()
            .gap_4()
            .p_4()
            .overflow_y_scroll()
            .when(!spans.is_empty(), |el| {
                el.child(
                    div()
                        .v_flex()
                        .gap_2()
                        .p_3()
                        .rounded(px(8.0))
                        .bg(theme.sidebar)
                        .border_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme.foreground)
                                .child(t(
                                    lang,
                                    "並列実行スパン (Attempt タイムライン)",
                                    "Parallel Execution Spans (Attempt Timeline)",
                                )),
                        )
                        .children(spans.into_iter().enumerate().map(|(s_idx, span)| {
                            let bar_color = match span.status {
                                TaskAttemptStatus::Completed => status_green(),
                                TaskAttemptStatus::Running
                                | TaskAttemptStatus::CompletionReported => accent(),
                                TaskAttemptStatus::Blocked | TaskAttemptStatus::Interrupted => {
                                    status_amber()
                                }
                                TaskAttemptStatus::Failed | TaskAttemptStatus::Cancelled => {
                                    status_red()
                                }
                            };
                            let pid_span = quest.project_id.clone();
                            let qid_span = quest.id.clone();
                            let sid_span = span.session_id.clone();

                            div()
                                .h_flex()
                                .items_center()
                                .gap_3()
                                .child(
                                    div()
                                        .w(px(210.0))
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(theme.foreground)
                                        .truncate()
                                        .child(format!(
                                            "{} #{} ({})",
                                            span.task_label,
                                            span.attempt_number,
                                            span.member_label
                                        )),
                                )
                                .child(
                                    div()
                                        .relative()
                                        .flex_1()
                                        .h(px(14.0))
                                        .rounded_sm()
                                        .bg(theme.background)
                                        .border_1()
                                        .border_color(theme.border)
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .absolute()
                                                .top_0()
                                                .bottom_0()
                                                .left(relative(span.start_ratio))
                                                .w(relative(span.width_ratio))
                                                .bg(bar_color.opacity(0.85)),
                                        ),
                                )
                                .child(
                                    div()
                                        .w(px(64.0))
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(fmt_elapsed_duration(span.duration_secs, lang)),
                                )
                                .child(
                                    Button::new(("qb-span-open-sess", s_idx))
                                        .xsmall()
                                        .ghost()
                                        .label(t(lang, "セッション", "Session"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_quest_session_from_board(
                                                &pid_span,
                                                &qid_span,
                                                Some(sid_span.clone()),
                                                window,
                                                cx,
                                            );
                                            cx.notify();
                                        })),
                                )
                        })),
                )
            })
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "{} ({})",
                                        t(
                                            lang,
                                            "イベント履歴 (新しい順)",
                                            "Event Stream (Newest First)",
                                        ),
                                        filtered_entries.len()
                                    )),
                            )
                            .child(div().h_flex().flex_wrap().gap_1().children(
                                cats.into_iter().enumerate().map(|(c_idx, cat)| {
                                    let selected = active_cat == cat;
                                    let count = entries
                                        .iter()
                                        .filter(|e| cat.is_none_or(|c| e.category == c))
                                        .count();
                                    let label = match cat {
                                        None => format!("{} ({count})", t(lang, "すべて", "All")),
                                        Some(TimelineCategory::Attempt) => {
                                            format!("{} ({count})", t(lang, "試行", "Attempts"))
                                        }
                                        Some(TimelineCategory::LeaderEvent) => {
                                            format!(
                                                "{} ({count})",
                                                t(lang, "Leader 通知", "Leader")
                                            )
                                        }
                                        Some(TimelineCategory::Instruction) => {
                                            format!(
                                                "{} ({count})",
                                                t(lang, "追加指示", "Instructions")
                                            )
                                        }
                                        Some(TimelineCategory::Milestone) => {
                                            format!(
                                                "{} ({count})",
                                                t(lang, "節目", "Milestones")
                                            )
                                        }
                                        Some(TimelineCategory::Question) => {
                                            format!("{} ({count})", t(lang, "質問", "Questions"))
                                        }
                                    };
                                    Button::new(("qb-tl-cat", c_idx))
                                        .xsmall()
                                        .when(selected, |b| b.primary())
                                        .when(!selected, |b| b.ghost())
                                        .label(label)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.quest_board_ui.timeline_category_filter = cat;
                                            cx.notify();
                                        }))
                                }),
                            )),
                    )
                    .when(filtered_entries.is_empty(), |el| {
                        el.child(board_empty_card(
                            t(
                                lang,
                                "該当するタイムラインイベントはまだありません",
                                "No matching timeline events yet",
                            ),
                            t(
                                lang,
                                "計画提案・承認・タスク実行・追加指示・Leader 通知の履歴が時系列で記録されます。",
                                "Plan proposals, approvals, attempts, additional instructions, and leader events appear chronologically here.",
                            ),
                            theme,
                        ))
                    })
                    .children(filtered_entries.into_iter().enumerate().map(|(e_idx, entry)| {
                        let tone_color: Hsla = match entry.tone {
                            TimelineTone::Neutral => theme.muted_foreground,
                            TimelineTone::Accent => accent_text().into(),
                            TimelineTone::Success => status_green().into(),
                            TimelineTone::Warning => status_amber().into(),
                            TimelineTone::Danger => status_red().into(),
                        };
                        let cat_label = match entry.category {
                            TimelineCategory::Milestone => t(lang, "マイルストーン", "Milestone"),
                            TimelineCategory::Attempt => t(lang, "タスク実行", "Attempt"),
                            TimelineCategory::LeaderEvent => t(lang, "Leader 通知", "Leader Event"),
                            TimelineCategory::Instruction => t(lang, "追加指示", "Instruction"),
                            TimelineCategory::Question => t(lang, "質問", "Question"),
                        };
                        let pid_ev = quest.project_id.clone();
                        let qid_ev = quest.id.clone();
                        let sid_ev = entry.session_id.clone();

                        div()
                            .h_flex()
                            .items_start()
                            .gap_3()
                            .p_2p5()
                            .rounded(px(6.0))
                            .bg(theme.sidebar)
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .w(px(72.0))
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(local_time(entry.at)),
                            )
                            .child(
                                div()
                                    .mt(px(4.0))
                                    .w(px(8.0))
                                    .h(px(8.0))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(tone_color),
                            )
                            .child(
                                div()
                                    .v_flex()
                                    .gap_0p5()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .px_1()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .bg(theme.background)
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child(cat_label),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme.foreground)
                                                    .truncate()
                                                    .child(entry.title.clone()),
                                            ),
                                    )
                                    .when_some(entry.detail.as_ref(), |el, detail| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child(detail.clone()),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .flex_shrink_0()
                                    .when_some(entry.duration_secs, |el, secs| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child(fmt_elapsed_duration(secs, lang)),
                                        )
                                    })
                                    .child(
                                        div()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(tone_color.opacity(0.14))
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(tone_color)
                                            .child(entry.status_label.clone()),
                                    )
                                    .when_some(sid_ev, |el, sid| {
                                        el.child(
                                            Button::new(("qb-tl-open-sess", e_idx))
                                                .xsmall()
                                                .ghost()
                                                .label("↗")
                                                .tooltip(t(
                                                    lang,
                                                    "関連セッションを開く",
                                                    "Open related session",
                                                ))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.open_quest_session_from_board(
                                                            &pid_ev,
                                                            &qid_ev,
                                                            Some(sid.clone()),
                                                            window,
                                                            cx,
                                                        );
                                                        cx.notify();
                                                    },
                                                )),
                                        )
                                    }),
                            )
                    })),
            )
    }

    /// 4. Artifacts View (with one-click session jump, reveal in file manager, and copy)
    fn render_board_artifacts(
        &self,
        quest: &Quest,
        artifacts: &[BoardArtifactEntry],
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_filter = self.quest_board_ui.artifact_kind_filter;
        let filtered: Vec<&BoardArtifactEntry> = artifacts
            .iter()
            .filter(|a| active_filter.is_none_or(|k| a.kind == k))
            .collect();
        let project_root = self
            .projects
            .iter()
            .find(|p| p.id == quest.project_id)
            .map(|p| PathBuf::from(&p.workdir));

        let kinds: [Option<TaskArtifactKind>; 6] = [
            None,
            Some(TaskArtifactKind::File),
            Some(TaskArtifactKind::Diff),
            Some(TaskArtifactKind::Commit),
            Some(TaskArtifactKind::Text),
            Some(TaskArtifactKind::Url),
        ];

        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .p_4()
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .flex_wrap()
                    .gap_1()
                    .children(kinds.into_iter().enumerate().map(|(idx, kind)| {
                        let selected = active_filter == kind;
                        let count = artifacts
                            .iter()
                            .filter(|a| kind.is_none_or(|k| a.kind == k))
                            .count();
                        let label = match kind {
                            None => format!("{} ({count})", t(lang, "すべて", "All")),
                            Some(k) => format!("{} ({count})", artifact_kind_label(k, lang)),
                        };
                        Button::new(("qb-art-filter", idx))
                            .xsmall()
                            .when(selected, |b| b.primary())
                            .when(!selected, |b| b.ghost())
                            .label(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.quest_board_ui.artifact_kind_filter = kind;
                                cx.notify();
                            }))
                    })),
            )
            .child(
                div()
                    .id("qb-artifacts-scroll")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_2()
                    .overflow_y_scroll()
                    .when(filtered.is_empty(), |el| {
                        el.child(board_empty_card(
                            t(lang, "成果物はまだありません", "No artifacts yet"),
                            t(
                                lang,
                                "パーティメンバーがタスクの進捗・完了報告（task_complete / task_report_progress）で成果物を登録するとここに集約されます。",
                                "Deliverables reported by party members via task_complete or task_report_progress are aggregated here.",
                            ),
                            theme,
                        ))
                    })
                    .children(filtered.into_iter().enumerate().map(|(idx, art)| {
                        let copy_val = art.value.clone();
                        let pid_art = quest.project_id.clone();
                        let qid_art = quest.id.clone();
                        let sid_art = art.session_id.clone();
                        let reveal_path = if art.kind == TaskArtifactKind::File {
                            let candidate = PathBuf::from(&art.value);
                            if candidate.exists() {
                                Some(candidate)
                            } else if let Some(ref wd) = art.workdir_path {
                                let joined = PathBuf::from(wd).join(&art.value);
                                joined.exists().then_some(joined)
                            } else if let Some(ref root) = project_root {
                                let joined = root.join(&art.value);
                                joined.exists().then_some(joined)
                            } else {
                                None
                            }
                        } else {
                            None
                        };

                        div()
                            .v_flex()
                            .gap_1p5()
                            .p_3()
                            .rounded(px(8.0))
                            .bg(theme.sidebar)
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .gap_2()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .bg(accent().opacity(0.16))
                                                    .text_xs()
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(accent_text())
                                                    .child(artifact_kind_label(art.kind, lang)),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme.foreground)
                                                    .truncate()
                                                    .child(art.label.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .gap_1()
                                            .flex_shrink_0()
                                            .when_some(sid_art, |el, sid| {
                                                el.child(
                                                    Button::new(("qb-art-open-session", idx))
                                                        .xsmall()
                                                        .outline()
                                                        .label(t(
                                                            lang,
                                                            "セッションを開く",
                                                            "Open Session",
                                                        ))
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.open_quest_session_from_board(
                                                                    &pid_art,
                                                                    &qid_art,
                                                                    Some(sid.clone()),
                                                                    window,
                                                                    cx,
                                                                );
                                                                cx.notify();
                                                            },
                                                        )),
                                                )
                                            })
                                            .when_some(reveal_path, |el, path| {
                                                el.child(
                                                    Button::new(("qb-art-reveal", idx))
                                                        .xsmall()
                                                        .ghost()
                                                        .label(t(lang, "場所を開く", "Reveal"))
                                                        .on_click(cx.listener(
                                                            move |_this, _, _, _cx| {
                                                                reveal_in_file_manager(
                                                                    &path,
                                                                    path.is_dir(),
                                                                );
                                                            },
                                                        )),
                                                )
                                            })
                                            .child(
                                                Button::new(("qb-art-copy", idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .label(t(lang, "コピー", "Copy"))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        cx.write_to_clipboard(
                                                            ClipboardItem::new_string(
                                                                copy_val.clone(),
                                                            ),
                                                        );
                                                        this.note(
                                                            NoteKind::Info,
                                                            t(
                                                                this.config.language,
                                                                "クリップボードにコピーしました",
                                                                "Copied to clipboard",
                                                            ),
                                                        );
                                                        cx.notify();
                                                    })),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .p_2()
                                    .rounded_sm()
                                    .bg(theme.background)
                                    .text_xs()
                                    .text_color(theme.foreground)
                                    .child(art.value.clone()),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap_2()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "[{}] {}",
                                        art.task_planned_id, art.task_title
                                    ))
                                    .child(format!("@{}", art.member_label))
                                    .when_some(art.branch_name.as_ref(), |el, branch| {
                                        el.child(format!("branch: {branch}"))
                                    }),
                            )
                    })),
            )
    }

    /// 5. Party Members Workload, Live Interventions, Provider Quota & Token Usage Summary View
    fn render_board_party_quota(
        &self,
        quest: &Quest,
        tasks: &[BoardTaskItem],
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let leader_running = quest
            .leader_session_id
            .as_deref()
            .is_some_and(|lid| self.is_session_running(lid));
        let pending_events = self.quest_board_ui.pending_leader_events.len();
        let pending_leader_insts = quest
            .leader_session_id
            .as_deref()
            .and_then(|lid| self.quest_ui.pending_leader_instructions.get(lid))
            .map(Vec::len)
            .unwrap_or(0);
        let pid_leader = quest.project_id.clone();
        let qid_leader = quest.id.clone();
        let leader_sid = quest.leader_session_id.clone();
        let run = self.quest_board_ui.latest_run.as_ref();
        let run_can_intervene = run.is_some_and(|r| {
            matches!(
                r.status,
                QuestRunStatus::Running
                    | QuestRunStatus::Paused
                    | QuestRunStatus::AwaitingCompletion
            )
        });
        let rid_deliver = run.map(|r| r.id.clone());

        // Collect providers referenced by party members so we highlight them in Quota & Stats sections.
        let mut assigned_providers: HashSet<String> = HashSet::new();
        for m in &self.quest_board_ui.run_members {
            if let Some(ref pid) = m.provider_id {
                assigned_providers.insert(pid.clone());
            }
        }
        if assigned_providers.is_empty() {
            if let Some(ref plan) = self.quest_board_ui.latest_plan {
                for m in &plan.party_members {
                    if let Some(ref pid) = m.provider_id {
                        assigned_providers.insert(pid.clone());
                    }
                }
            }
        }

        let enabled_providers: Vec<_> = self
            .config
            .providers
            .iter()
            .filter(|p| p.enabled)
            .collect();

        let compact = self.quest_board_ui.party_compact_mode;
        let mut roster_section = div()
            .v_flex()
            .gap_2()
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.muted_foreground)
                            .child(t(
                                lang,
                                "パーティメンバー稼働状況・ライブ介入",
                                "PARTY ROSTER, LIVE WORKLOAD & INTERVENTIONS",
                            )),
                    )
                    .child(
                        Button::new("qb-party-compact-toggle")
                            .xsmall()
                            .when(compact, |b| b.primary())
                            .when(!compact, |b| b.ghost())
                            .label(t(lang, "コンパクト表示", "Compact"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.quest_board_ui.party_compact_mode =
                                    !this.quest_board_ui.party_compact_mode;
                                cx.notify();
                            })),
                    ),
            )
            // Party Leader card
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .p_3()
                    .rounded(px(8.0))
                    .bg(theme.sidebar)
                    .border_1()
                    .border_color(accent().opacity(0.4))
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2p5()
                            .min_w_0()
                            .child(
                                div()
                                    .w(px(32.0))
                                    .h(px(32.0))
                                    .rounded(px(8.0))
                                    .bg(accent().opacity(0.18))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_base()
                                    .child("🦈"),
                            )
                            .child(
                                div()
                                    .v_flex()
                                    .gap_0p5()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .flex_wrap()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(accent_text())
                                                    .child("PARTY LEADER"),
                                            )
                                            .child(
                                                div()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .bg(if leader_running {
                                                        Hsla::from(accent()).opacity(0.18)
                                                    } else {
                                                        theme.background
                                                    })
                                                    .text_xs()
                                                    .text_color(if leader_running {
                                                        Hsla::from(accent_text())
                                                    } else {
                                                        theme.muted_foreground
                                                    })
                                                    .child(if leader_running {
                                                        t(lang, "応答中", "Working")
                                                    } else if quest.status == QuestStatus::Running {
                                                        t(lang, "メンバーからの報告を監視中", "Monitoring reports")
                                                    } else {
                                                        t(lang, "待機中", "Idle")
                                                    }),
                                            )
                                    .when(pending_events > 0, |el| {
                                        el.child(
                                            div()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(status_amber().opacity(0.16))
                                                .text_xs()
                                                .text_color(status_amber())
                                                .child(format!(
                                                    "{pending_events} {}",
                                                    t(lang, "件イベント待機", "queued event(s)")
                                                )),
                                        )
                                    })
                                    .when(pending_leader_insts > 0, |el| {
                                        el.child(
                                            div()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(accent().opacity(0.14))
                                                .text_xs()
                                                .text_color(accent_text())
                                                .child(format!(
                                                    "{pending_leader_insts} {}",
                                                    t(lang, "件追加指示待機", "queued instruction(s)")
                                                )),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(t(
                                        lang,
                                        "要件の明確化・計画策定・結果評価と再計画の調整を担当",
                                        "Coordinates alignment, planning, task evaluation, and replanning",
                                    )),
                            ),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .when_some(
                                rid_deliver.filter(|_| pending_events > 0 && !leader_running),
                                |el, rid| {
                                    el.child(
                                        Button::new("qb-party-deliver-leader-btn")
                                            .xsmall()
                                            .ghost()
                                            .label(t(lang, "イベント配信", "Deliver Events"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.deliver_pending_leader_events(&rid, cx);
                                                this.refresh_quest_board_state();
                                                cx.notify();
                                            })),
                                    )
                                },
                            )
                            .when(quest.leader_session_id.is_some(), |el| {
                                el.child(
                                    Button::new("qb-party-instruct-leader-btn")
                                        .xsmall()
                                        .outline()
                                        .label(t(lang, "追加指示", "Instruct"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.quest_board_ui.instruction_target = Some(None);
                                            this.quest_board_ui.instruction_task_id = None;
                                            this.quest_board_ui.instruction_input.update(
                                                cx,
                                                |s, cx| {
                                                    s.set_value("", window, cx);
                                                    s.focus(window, cx);
                                                },
                                            );
                                            cx.notify();
                                        })),
                                )
                            })
                            .when_some(leader_sid, |el, sid| {
                                el.child(
                                    Button::new("qb-party-open-leader-btn")
                                        .xsmall()
                                        .outline()
                                        .label(t(lang, "セッションを開く", "Open Session"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_quest_session_from_board(
                                                &pid_leader,
                                                &qid_leader,
                                                Some(sid.clone()),
                                                window,
                                                cx,
                                            );
                                            cx.notify();
                                        })),
                                )
                            }),
                    ),
            );

        if !self.quest_board_ui.run_members.is_empty() {
            let run_id_owned = run.map(|r| r.id.clone()).unwrap_or_default();
            for (idx, member) in self.quest_board_ui.run_members.iter().enumerate() {
                let m_color: Hsla = match member.status {
                    PartyMemberStatus::Working => accent_text().into(),
                    PartyMemberStatus::Completed => status_green().into(),
                    PartyMemberStatus::Blocked
                    | PartyMemberStatus::Paused
                    | PartyMemberStatus::WaitingApproval => status_amber().into(),
                    PartyMemberStatus::Failed => status_red().into(),
                    PartyMemberStatus::Idle => theme.muted_foreground,
                };
                let assigned_tasks: Vec<&QuestTaskRuntime> = self
                    .quest_board_ui
                    .run_tasks
                    .iter()
                    .filter(|t| t.assigned_party_member_id == member.id)
                    .collect();
                let done_count = assigned_tasks
                    .iter()
                    .filter(|t| t.status == QuestTaskStatus::Completed)
                    .count();
                let active_task = member.current_task_id.as_deref().and_then(|ctid| {
                    assigned_tasks
                        .iter()
                        .find(|t| t.id == ctid)
                        .map(|t| format!("[{}] {}", t.planned_task_id, t.title))
                });
                let pending_inst_count = self
                    .quest_board_ui
                    .run_instructions
                    .iter()
                    .filter(|i| i.party_member_id == member.id && !i.delivered)
                    .count();
                let prov_id = member
                    .provider_id
                    .as_deref()
                    .unwrap_or(self.config.default_provider_id.as_str());
                let quota_info = self.provider_quota_summary(prov_id).map(|q| {
                    let rem = fmt_pct(q.remaining_percent);
                    let ratio = (q.remaining_percent as f32 / 100.0).clamp(0.0, 1.0);
                    let col = if q.exhausted || q.remaining_percent <= 5.0 {
                        status_red()
                    } else if q.remaining_percent <= 20.0 {
                        status_amber()
                    } else {
                        status_green()
                    };
                    (
                        match lang {
                            Language::Ja => format!("残枠 {rem}%"),
                            Language::En => format!("{rem}% left"),
                        },
                        col,
                        ratio,
                    )
                });
                let quota_badge = quota_info.as_ref().map(|(label, col, _)| (label.clone(), *col));
                let quota_bar = quota_info.map(|(label, col, ratio)| (label, col, ratio));
                let pid_m = quest.project_id.clone();
                let qid_m = quest.id.clone();
                let m_sid = member.session_id.clone();
                let m_running = m_sid
                    .as_deref()
                    .is_some_and(|sid| self.is_session_running(sid));
                let m_is_wt = member.is_worktree && member.workdir_path.is_some();
                let is_editing_model = self
                    .quest_board_ui
                    .editing_member_model_id
                    .as_deref()
                    == Some(member.id.as_str());

                let mid_model = member.id.clone();
                let cur_model_str = member.model.clone().unwrap_or_default();
                let mid_inst = member.id.clone();
                let mid_merge = member.id.clone();
                let rid_merge = run_id_owned.clone();
                let member_for_open = member.clone();

                let mut member_card = div()
                    .v_flex()
                    .gap_1p5()
                    .when(compact, |el| el.px_2p5().py_1p5())
                    .when(!compact, |el| el.p_3())
                    .rounded(px(8.0))
                    .bg(theme.sidebar)
                    .border_1()
                    .border_color(if is_editing_model {
                        Hsla::from(accent()).opacity(0.6)
                    } else {
                        theme.border
                    })
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_2()
                                    .flex_wrap()
                                    .min_w_0()
                                    .child(div().text_xs().child("🦈"))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(theme.foreground)
                                            .child(format!("{} [{}]", member.name, member.role)),
                                    )
                                    .child(
                                        div()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(m_color.opacity(0.15))
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(m_color)
                                            .child(member.status.as_str()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(format!(
                                                "{}{} · {}",
                                                prov_id,
                                                member
                                                    .model
                                                    .as_deref()
                                                    .map(|m| format!("/{m}"))
                                                    .unwrap_or_default(),
                                                approval_mode_short(member.approval_mode)
                                            )),
                                    )
                                    .when_some(quota_badge, |el, (lbl, col)| {
                                        el.child(
                                            div()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(col.opacity(0.15))
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(col)
                                                .child(lbl),
                                        )
                                    })
                                    .when(pending_inst_count > 0, |el| {
                                        el.child(
                                            div()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(status_amber().opacity(0.15))
                                                .text_xs()
                                                .text_color(status_amber())
                                                .child(format!(
                                                    "{pending_inst_count} {}",
                                                    t(lang, "件指示待機", "inst. queued")
                                                )),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap_1()
                                    .flex_shrink_0()
                                    .when(run_can_intervene, |el| {
                                        el.child(
                                            Button::new(("qb-party-member-model", idx))
                                                .xsmall()
                                                .outline()
                                                .label(t(lang, "モデル変更", "Model"))
                                                .tooltip(t(
                                                    lang,
                                                    "承認済み権限を維持したままプロバイダ/モデルを変更",
                                                    "Switch provider/model while preserving approved permissions",
                                                ))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        if this
                                                            .quest_board_ui
                                                            .editing_member_model_id
                                                            .as_deref()
                                                            == Some(mid_model.as_str())
                                                        {
                                                            this.quest_board_ui
                                                                .editing_member_model_id = None;
                                                        } else {
                                                            this.quest_board_ui
                                                                .editing_member_model_id =
                                                                Some(mid_model.clone());
                                                            let init_val = cur_model_str.clone();
                                                            this.quest_board_ui
                                                                .member_model_input
                                                                .update(cx, |s, cx| {
                                                                    s.set_value(
                                                                        init_val, window, cx,
                                                                    );
                                                                    s.focus(window, cx);
                                                                });
                                                        }
                                                        cx.notify();
                                                    },
                                                )),
                                        )
                                        .child(
                                            Button::new(("qb-party-member-instruct", idx))
                                                .xsmall()
                                                .outline()
                                                .label(t(lang, "追加指示", "Instruct"))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.quest_board_ui.instruction_target =
                                                            Some(Some(mid_inst.clone()));
                                                        this.quest_board_ui.instruction_task_id =
                                                            None;
                                                        this.quest_board_ui
                                                            .instruction_input
                                                            .update(cx, |s, cx| {
                                                                s.set_value("", window, cx);
                                                                s.focus(window, cx);
                                                            });
                                                        cx.notify();
                                                    },
                                                )),
                                        )
                                    })
                                    .when(m_is_wt, |el| {
                                        el.child(
                                            Button::new(("qb-party-member-wt-folder", idx))
                                                .xsmall()
                                                .ghost()
                                                .label(t(lang, "フォルダ", "Folder"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.open_member_worktree_in_file_manager(
                                                        &member_for_open,
                                                    );
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new(("qb-party-member-wt-merge", idx))
                                                .xsmall()
                                                .outline()
                                                .disabled(m_running)
                                                .label(t(lang, "マージ…", "Merge…"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.request_merge_member_worktree(
                                                        &rid_merge, &mid_merge, cx,
                                                    );
                                                })),
                                        )
                                    })
                                    .when_some(m_sid, |el, sid| {
                                        el.child(
                                            Button::new(("qb-party-member-open", idx))
                                                .xsmall()
                                                .ghost()
                                                .label(t(lang, "セッションを開く", "Open Session"))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.open_quest_session_from_board(
                                                            &pid_m,
                                                            &qid_m,
                                                            Some(sid.clone()),
                                                            window,
                                                            cx,
                                                        );
                                                        cx.notify();
                                                    },
                                                )),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .flex_wrap()
                            .gap_3()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "{}: {done_count}/{}",
                                t(lang, "担当タスク完了", "Assigned tasks done"),
                                assigned_tasks.len()
                            ))
                            .when_some(member.branch_name.as_ref(), |el, branch| {
                                el.child(format!("worktree: {branch}"))
                            })
                            .when_some(active_task, |el, active| {
                                el.child(
                                    div()
                                        .text_color(accent_text())
                                        .child(format!(
                                            "{}: {active}",
                                            t(lang, "実行中", "Current")
                                        )),
                                )
                            }),
                    );

                // Inline provider/model override bar for this member (preserves approved permissions!)
                if is_editing_model {
                    let enabled_ids: Vec<String> = self
                        .config
                        .providers
                        .iter()
                        .filter(|p| p.enabled)
                        .map(|p| p.id.clone())
                        .collect();
                    let next_provider: Option<String> = if enabled_ids.is_empty() {
                        None
                    } else {
                        let cur_idx = member
                            .provider_id
                            .as_deref()
                            .and_then(|cp| enabled_ids.iter().position(|id| id == cp));
                        match cur_idx {
                            Some(i) => Some(enabled_ids[(i + 1) % enabled_ids.len()].clone()),
                            None => enabled_ids.first().cloned(),
                        }
                    };
                    let rid_p = run_id_owned.clone();
                    let mid_p = member.id.clone();
                    let rid_m = run_id_owned.clone();
                    let mid_m = member.id.clone();
                    member_card = member_card.child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1p5()
                            .pt_1()
                            .border_t_1()
                            .border_color(theme.border)
                            .when_some(next_provider, |el, np| {
                                el.child(
                                    Button::new(("qb-member-cycle-prov", idx))
                                        .xsmall()
                                        .outline()
                                        .label(format!(
                                            "{}: {prov_id} → {np}",
                                            t(lang, "プロバイダ切替", "Provider")
                                        ))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.override_quest_member_model(
                                                &rid_p,
                                                &mid_p,
                                                Some(Some(np.clone())),
                                                None,
                                                cx,
                                            );
                                            this.refresh_quest_board_state();
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(
                                div().flex_1().child(
                                    Input::new(&self.quest_board_ui.member_model_input).xsmall(),
                                ),
                            )
                            .child(
                                Button::new(("qb-member-apply-model", idx))
                                    .xsmall()
                                    .primary()
                                    .label(t(lang, "適用", "Apply"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let val = this
                                            .quest_board_ui
                                            .member_model_input
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_string();
                                        let model_opt = if val.is_empty() { None } else { Some(val) };
                                        this.override_quest_member_model(
                                            &rid_m,
                                            &mid_m,
                                            None,
                                            Some(model_opt),
                                            cx,
                                        );
                                        this.quest_board_ui.editing_member_model_id = None;
                                        this.refresh_quest_board_state();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(("qb-member-close-model", idx))
                                    .xsmall()
                                    .ghost()
                                    .label(t(lang, "閉じる", "Close"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.quest_board_ui.editing_member_model_id = None;
                                        cx.notify();
                                    })),
                            ),
                    );
                }

                if !compact {
                    if let Some((q_label, q_col, q_ratio)) = quota_bar {
                        member_card = member_card.child(
                            div()
                                .v_flex()
                                .gap_1()
                                .pt_1()
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .justify_between()
                                        .text_xs()
                                        .child(
                                            div()
                                                .text_color(theme.muted_foreground)
                                                .child(t(lang, "利用枠残量", "Quota Remaining")),
                                        )
                                        .child(
                                            div()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(q_col)
                                                .child(q_label),
                                        ),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(4.0))
                                        .rounded_full()
                                        .bg(theme.border)
                                        .overflow_hidden()
                                        .child(div().h_full().w(relative(q_ratio)).bg(q_col)),
                                ),
                        );
                    }
                }

                roster_section = roster_section.child(member_card);
            }
        } else if let Some(ref plan) = self.quest_board_ui.latest_plan {
            for member in &plan.party_members {
                let assigned_count = tasks
                    .iter()
                    .filter(|t| t.assignee_label.starts_with(&member.name))
                    .count();
                let prov_id = member
                    .provider_id
                    .as_deref()
                    .unwrap_or(self.config.default_provider_id.as_str());
                roster_section = roster_section.child(
                    div()
                        .v_flex()
                        .gap_1()
                        .p_3()
                        .rounded(px(8.0))
                        .bg(theme.sidebar)
                        .border_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(theme.foreground)
                                        .child(format!(
                                            "{} [{}] ({})",
                                            member.name, member.role, member.id
                                        )),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(format!(
                                            "{prov_id} · {} · {assigned_count} {}",
                                            approval_mode_short(member.approval_mode),
                                            t(lang, "タスク", "task(s)")
                                        )),
                                ),
                        )
                        .when(!member.description.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(member.description.clone()),
                            )
                        }),
                );
            }
        } else {
            roster_section = roster_section.child(board_empty_card(
                t(lang, "パーティメンバーはまだ編成されていません", "No party members planned yet"),
                t(
                    lang,
                    "計画が提案・承認されると、各メンバーの稼働状況と担当タスクがここに表示されます。",
                    "Party members, worktrees, and workloads appear here once a plan is proposed.",
                ),
                theme,
            ));
        }

        // Provider Quota Summary Section (reusing existing `self.quotas` state)
        let context = self.exec_label();
        let quota_section = div()
            .v_flex()
            .gap_2()
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.muted_foreground)
                            .child(t(
                                lang,
                                "プロバイダ利用枠サマリー",
                                "PROVIDER QUOTA SUMMARY",
                            )),
                    )
                    .child(
                        Button::new("qb-open-usage-dashboard")
                            .xsmall()
                            .ghost()
                            .label(t(
                                lang,
                                "使用量ダッシュボードを開く →",
                                "Open Usage Dashboard →",
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_usage();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .flex_wrap()
                    .gap_2()
                    .children(enabled_providers.into_iter().map(|provider| {
                        let used_in_party = assigned_providers.contains(&provider.id);
                        let summary = self.provider_quota_summary(&provider.id);
                        let fetching = self.quotas_fetching.contains(&provider.id);
                        let entry = self
                            .quotas
                            .get(&provider.id)
                            .filter(|e| e.context == context);
                        let (status_text, bar_ratio, tone_color) = if let Some(ref s) = summary {
                            let rem = fmt_pct(s.remaining_percent);
                            let reset_str = s
                                .resets_at
                                .map(|r| {
                                    let secs = (r - Utc::now()).num_seconds();
                                    if secs > 0 {
                                        match lang {
                                            Language::Ja => {
                                                format!(" · リセット {}", fmt_duration(secs, lang))
                                            }
                                            Language::En => {
                                                format!(" · resets {}", fmt_duration(secs, lang))
                                            }
                                        }
                                    } else {
                                        String::new()
                                    }
                                })
                                .unwrap_or_default();
                            let col: Hsla = if s.exhausted || s.remaining_percent <= 5.0 {
                                status_red().into()
                            } else if s.remaining_percent <= 20.0 {
                                status_amber().into()
                            } else {
                                status_green().into()
                            };
                            (
                                match lang {
                                    Language::Ja => format!("残量 {rem}%{reset_str}"),
                                    Language::En => format!("{rem}% remaining{reset_str}"),
                                },
                                Some((s.remaining_percent / 100.0).clamp(0.0, 1.0) as f32),
                                col,
                            )
                        } else if fetching {
                            (
                                t(lang, "利用枠を取得中…", "Fetching quota…").to_string(),
                                None,
                                theme.muted_foreground,
                            )
                        } else if entry
                            .and_then(|e| e.report.as_ref())
                            .is_some_and(|r| matches!(r, QuotaReport::Unavailable(_)))
                        {
                            (
                                t(lang, "利用枠レポート非対応", "Quota reporting unavailable")
                                    .to_string(),
                                None,
                                theme.muted_foreground,
                            )
                        } else {
                            (
                                t(lang, "未取得", "Not fetched yet").to_string(),
                                None,
                                theme.muted_foreground,
                            )
                        };

                        div()
                            .v_flex()
                            .gap_1p5()
                            .w(px(260.0))
                            .p_3()
                            .rounded(px(8.0))
                            .bg(theme.sidebar)
                            .border_1()
                            .border_color(if used_in_party {
                                Hsla::from(accent()).opacity(0.45)
                            } else {
                                theme.border
                            })
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(theme.foreground)
                                            .truncate()
                                            .child(provider.name.clone()),
                                    )
                                    .when(used_in_party, |el| {
                                        el.child(
                                            div()
                                                .px_1()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(accent().opacity(0.16))
                                                .text_xs()
                                                .text_color(accent_text())
                                                .child(t(lang, "パーティ割当", "Assigned")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(tone_color)
                                    .child(status_text),
                            )
                            .when_some(bar_ratio, |el, ratio| {
                                el.child(
                                    div()
                                        .w_full()
                                        .h(px(5.0))
                                        .rounded_full()
                                        .bg(theme.border)
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .h_full()
                                                .w(relative(ratio))
                                                .bg(tone_color),
                                        ),
                                )
                            })
                    })),
            );

        // Token Usage Summary Section (reusing existing `self.stats` & `token_stats` helpers)
        let stats_providers = self.stats_providers();
        let token_usage_section = div()
            .v_flex()
            .gap_2()
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.muted_foreground)
                            .child(t(
                                lang,
                                "トークン使用量サマリー（既存 CLI 集計データ）",
                                "TOKEN USAGE SUMMARY (CLI STATS)",
                            )),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .children(STATS_PERIODS.into_iter().map(|days| {
                                let active = self.stats_days == days;
                                Button::new(SharedString::from(format!("qb-stats-days-{days}")))
                                    .xsmall()
                                    .when(active, |b| b.primary())
                                    .when(!active, |b| b.ghost())
                                    .label(period_label(days, lang))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.stats_days = days;
                                        this.refresh_stats(Duration::ZERO);
                                        cx.notify();
                                    }))
                            }))
                            .child(
                                Button::new("qb-stats-cache-toggle")
                                    .xsmall()
                                    .when(self.stats_include_cache, |b| b.primary())
                                    .when(!self.stats_include_cache, |b| b.ghost())
                                    .label(t(lang, "キャッシュ含む", "Include cache"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.stats_include_cache = !this.stats_include_cache;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .when(stats_providers.is_empty(), |el| {
                el.child(
                    div()
                        .p_3()
                        .rounded(px(8.0))
                        .bg(theme.sidebar)
                        .border_1()
                        .border_color(theme.border)
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(t(
                            lang,
                            "トークン使用量の集計に対応したプロバイダが有効になっていません。",
                            "No enabled provider currently reports local CLI token usage statistics.",
                        )),
                )
            })
            .when(!stats_providers.is_empty(), |el| {
                el.child(div().h_flex().flex_wrap().gap_2().children(
                    stats_providers.into_iter().map(|(provider, _source)| {
                        let used_in_party = assigned_providers.contains(&provider.id);
                        let entry = self
                            .stats
                            .get(&provider.id)
                            .filter(|e| e.days == self.stats_days && e.context == context);
                        let fetching = self.stats_fetching.contains(&provider.id);
                        let (total_str, breakdown) = match entry.and_then(|e| e.report.as_ref()) {
                            Some(StatsReport::Available(s)) => {
                                let c = &s.total;
                                let mut parts = match lang {
                                    Language::Ja => vec![
                                        format!("入力 {}", fmt_tokens(c.input)),
                                        format!("出力 {}", fmt_tokens(c.output)),
                                        format!("キャッシュ読 {}", fmt_tokens(c.cache_read)),
                                    ],
                                    Language::En => vec![
                                        format!("In {}", fmt_tokens(c.input)),
                                        format!("Out {}", fmt_tokens(c.output)),
                                        format!("Cache {}", fmt_tokens(c.cache_read)),
                                    ],
                                };
                                if let Some(cost) = s.cost_usd {
                                    parts.push(format!("${cost:.2}"));
                                }
                                (
                                    fmt_tokens(self.stats_metric(c)),
                                    parts.join(" · "),
                                )
                            }
                            Some(StatsReport::Unavailable(why)) => (
                                "–".to_string(),
                                match lang {
                                    Language::Ja => format!("取得不可: {why}"),
                                    Language::En => format!("Unavailable: {why}"),
                                },
                            ),
                            None if fetching => (
                                "…".to_string(),
                                t(lang, "集計中…", "Reading…").to_string(),
                            ),
                            None => (
                                "–".to_string(),
                                t(lang, "未集計", "Not fetched yet").to_string(),
                            ),
                        };

                        div()
                            .v_flex()
                            .gap_1()
                            .w(px(260.0))
                            .p_3()
                            .rounded(px(8.0))
                            .bg(theme.sidebar)
                            .border_1()
                            .border_color(if used_in_party {
                                Hsla::from(accent()).opacity(0.45)
                            } else {
                                theme.border
                            })
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(theme.foreground)
                                            .truncate()
                                            .child(provider.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(accent_text())
                                            .child(total_str),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(breakdown),
                            )
                    }),
                ))
            });

        div()
            .id("qb-party-quota-scroll")
            .v_flex()
            .flex_1()
            .min_h_0()
            .gap_5()
            .p_4()
            .overflow_y_scroll()
            .child(roster_section)
            .child(quota_section)
            .child(token_usage_section)
    }

    /// Quest Clear Confirmation View:
    /// Reviews final report, interactive success criteria checklist, deliverables & unmerged
    /// worktree check, explicit completion confirmation, and Project Memory extraction trigger.
    fn render_quest_clear_overlay(
        &self,
        quest: &Quest,
        draft: &QuestClearDraft,
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let run = self.quest_board_ui.latest_run.as_ref();
        let report = run.and_then(|r| r.completion_report.as_ref());
        let artifacts = collect_board_artifacts(
            &self.quest_board_ui.run_tasks,
            &self.quest_board_ui.run_attempts,
            &self.quest_board_ui.run_members,
            report,
            quest.leader_session_id.as_deref(),
        );
        let mem_enabled = self.config.memory.is_project_enabled(&quest.project_id);
        let any_quest_session_running = self
            .sessions
            .iter()
            .any(|s| s.quest_id.as_deref() == Some(quest.id.as_str()) && self.is_session_running(&s.id));

        // Check isolated worktrees for unmerged commits or uncommitted changes
        let base_ref = run.and_then(|r| r.base_commit.as_deref());
        let worktree_warnings: Vec<(&PartyMemberRuntime, super::runtime::MemberWorktreeSummary)> =
            self.quest_board_ui
                .run_members
                .iter()
                .filter_map(|m| {
                    inspect_member_worktree_summary(m, base_ref)
                        .filter(|s| s.ahead_commits > 0 || s.is_dirty)
                        .map(|s| (m, s))
                })
                .collect();

        let checked_count = draft.criteria_checked.iter().filter(|&&c| c).count();
        let total_criteria = quest.success_criteria.len();

        div()
            .v_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(theme.background)
            // Top bar
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_5()
                    .py_3()
                    .bg(theme.sidebar)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("qb-clear-back-btn")
                                    .xsmall()
                                    .ghost()
                                    .label(t(lang, "← ボードに戻る", "← Back to Board"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.quest_board_ui.overlay = QuestBoardOverlay::None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(status_green())
                                    .child(format!(
                                        "✓ {} — {}",
                                        t(lang, "クエスト完了確認", "Quest Clear Confirmation"),
                                        quest.title
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(t(
                                lang,
                                "明示的に確定するまでクエストは完了になりません",
                                "Quest remains Awaiting Completion until you explicitly confirm",
                            )),
                    ),
            )
            // Scrollable body
            .child(
                div()
                    .id("qb-clear-scroll")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_4()
                    .p_5()
                    .overflow_y_scroll()
                    // 1. Objective & Success Criteria Checklist
                    .child(
                        div()
                            .v_flex()
                            .gap_2()
                            .p_4()
                            .rounded(px(8.0))
                            .bg(theme.sidebar)
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(theme.foreground)
                                            .child(t(
                                                lang,
                                                "1. 目的と成功条件の確認",
                                                "1. Objective & Success Criteria Verification",
                                            )),
                                    )
                                    .when(total_criteria > 0, |el| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(if checked_count == total_criteria {
                                                    status_green()
                                                } else {
                                                    status_amber()
                                                })
                                                .child(format!("{checked_count}/{total_criteria}")),
                                        )
                                    }),
                            )
                            .when(!quest.goal.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(format!(
                                            "{}: {}",
                                            t(lang, "目的", "Objective"),
                                            quest.goal
                                        )),
                                )
                            })
                            .when(quest.success_criteria.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(t(
                                            lang,
                                            "明示的な成功条件リストは未設定です。",
                                            "No explicit success criteria items were defined.",
                                        )),
                                )
                            })
                            .children(quest.success_criteria.iter().enumerate().map(
                                |(c_idx, crit)| {
                                    let checked = draft
                                        .criteria_checked
                                        .get(c_idx)
                                        .copied()
                                        .unwrap_or(false);
                                    checkbox_row(
                                        SharedString::from(format!("qb-clear-crit-{c_idx}")),
                                        checked,
                                        crit.clone(),
                                        None,
                                        theme,
                                        cx.listener(move |this, _, _, cx| {
                                            if let Some(ref mut d) =
                                                this.quest_board_ui.clear_draft
                                            {
                                                if let Some(slot) =
                                                    d.criteria_checked.get_mut(c_idx)
                                                {
                                                    *slot = !*slot;
                                                }
                                            }
                                            cx.notify();
                                        }),
                                    )
                                },
                            )),
                    )
                    // 2. Final Report Summary & Structured Outcomes
                    .child(
                        div()
                            .v_flex()
                            .gap_2()
                            .p_4()
                            .rounded(px(8.0))
                            .bg(theme.sidebar)
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.foreground)
                                    .child(t(
                                        lang,
                                        "2. 最終報告・成果サマリー（編集可）",
                                        "2. Final Report & Outcomes (Editable Summary)",
                                    )),
                            )
                            .child(Input::new(&self.quest_board_ui.clear_summary_input).small())
                            .when_some(report, |el, rep| {
                                el.when(!rep.outcomes.is_empty(), |el| {
                                    el.child(clear_report_bullet_block(
                                        t(lang, "主な成果", "Outcomes"),
                                        &rep.outcomes,
                                        status_green().into(),
                                        theme,
                                    ))
                                })
                                .when(!rep.decisions.is_empty(), |el| {
                                    el.child(clear_report_bullet_block(
                                        t(lang, "重要な決定事項", "Key Decisions"),
                                        &rep.decisions,
                                        accent_text().into(),
                                        theme,
                                    ))
                                })
                                .when(!rep.lessons_learned.is_empty(), |el| {
                                    el.child(clear_report_bullet_block(
                                        t(lang, "得られた知見・教訓", "Lessons Learned"),
                                        &rep.lessons_learned,
                                        theme.foreground,
                                        theme,
                                    ))
                                })
                                .when(!rep.unresolved_items.is_empty(), |el| {
                                    el.child(clear_report_bullet_block(
                                        t(lang, "残課題・申し送り事項", "Unresolved / Follow-up Items"),
                                        &rep.unresolved_items,
                                        status_amber().into(),
                                        theme,
                                    ))
                                })
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "{}: {} {}",
                                        t(lang, "集約された成果物", "Aggregated Deliverables"),
                                        artifacts.len(),
                                        t(lang, "件", "item(s)")
                                    )),
                            ),
                    )
                    // 3. Unmerged Isolated Worktree Reminder (if any)
                    .when(!worktree_warnings.is_empty(), |el| {
                        let rid_wt = run.map(|r| r.id.clone()).unwrap_or_default();
                        el.child(
                            div()
                                .v_flex()
                                .gap_1p5()
                                .p_3()
                                .rounded(px(8.0))
                                .bg(status_amber().opacity(0.09))
                                .border_1()
                                .border_color(status_amber().opacity(0.45))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(status_amber())
                                        .child(t(
                                            lang,
                                            "⚠ 未マージ / 未コミットの Worktree があります",
                                            "⚠ Unmerged / Dirty Isolated Worktrees Detected",
                                        )),
                                )
                                .children(worktree_warnings.into_iter().enumerate().map(
                                    |(w_idx, (m, wt))| {
                                        let m_open = m.clone();
                                        let rid_m = rid_wt.clone();
                                        let mid_m = m.id.clone();
                                        let dirty_tag = if wt.is_dirty {
                                            t(lang, "・未コミット変更あり", " · uncommitted edits")
                                        } else {
                                            ""
                                        };
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.foreground)
                                                    .child(match lang {
                                                        Language::Ja => format!(
                                                            "{} [{}] — 未マージ {} コミット{dirty_tag}",
                                                            m.name, wt.branch, wt.ahead_commits
                                                        ),
                                                        Language::En => format!(
                                                            "{} [{}] — {} commit(s) ahead{dirty_tag}",
                                                            m.name, wt.branch, wt.ahead_commits
                                                        ),
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .child(
                                                        Button::new(("qb-clear-wt-open", w_idx))
                                                            .xsmall()
                                                            .ghost()
                                                            .label(t(lang, "フォルダ", "Folder"))
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.open_member_worktree_in_file_manager(&m_open);
                                                                    cx.notify();
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new(("qb-clear-wt-merge", w_idx))
                                                            .xsmall()
                                                            .outline()
                                                            .label(t(lang, "マージ…", "Merge…"))
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.request_merge_member_worktree(
                                                                        &rid_m, &mid_m, cx,
                                                                    );
                                                                },
                                                            )),
                                                    ),
                                            )
                                    },
                                )),
                        )
                    })
                    // 4. Project Memory Consolidation Trigger
                    .child(
                        div()
                            .v_flex()
                            .gap_1p5()
                            .p_4()
                            .rounded(px(8.0))
                            .bg(theme.sidebar)
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.foreground)
                                    .child(t(
                                        lang,
                                        "3. プロジェクトメモリーへの知識還元",
                                        "3. Project Memory Knowledge Consolidation",
                                    )),
                            )
                            .when(mem_enabled, |el| {
                                el.child(checkbox_row(
                                    SharedString::from("qb-clear-extract-memory-toggle"),
                                    draft.extract_memory,
                                    t(
                                        lang,
                                        "完了後に設計決定・制約・教訓からプロジェクトメモリー候補（承認待ち）を自動抽出する",
                                        "Automatically extract pending Project Memory proposals (decisions, constraints, lessons) upon completion",
                                    )
                                    .to_string(),
                                    Some(
                                        t(
                                            lang,
                                            "抽出された候補はすべて「承認待ち (Proposed)」として保存され、設定 → メモリーで明示承認するまで有効化されません。",
                                            "All extracted candidates are saved strictly as Pending / Proposed and never activated without your explicit approval in Settings → Memory.",
                                        )
                                        .to_string(),
                                    ),
                                    theme,
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(ref mut d) = this.quest_board_ui.clear_draft {
                                            d.extract_memory = !d.extract_memory;
                                        }
                                        cx.notify();
                                    }),
                                ))
                            })
                            .when(!mem_enabled, |el| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(t(
                                            lang,
                                            "このプロジェクトではプロジェクトメモリーが無効になっています（設定 → メモリーから有効化できます）。",
                                            "Project Memory is currently disabled for this project (enable it in Settings → Memory).",
                                        )),
                                )
                            }),
                    ),
            )
            // Sticky Action Footer
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .px_5()
                    .py_3()
                    .bg(theme.sidebar)
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        Button::new("qb-clear-cancel-btn")
                            .small()
                            .ghost()
                            .label(t(lang, "キャンセル", "Cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.quest_board_ui.overlay = QuestBoardOverlay::None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("qb-clear-confirm-btn")
                            .small()
                            .primary()
                            .disabled(any_quest_session_running)
                            .label(t(lang, "✓ クエスト完了を確定", "✓ Confirm Quest Clear"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit_quest_clear_confirmation(window, cx);
                            })),
                    ),
            )
    }

    /// Selective Checkbox Quest Inheritance Creation View:
    /// Lets the user inspect inheritable fields from an existing Quest and selectively opt in
    /// (by category AND individual artifact/decision/unresolved items) to create a new `Clarifying` Quest.
    fn render_quest_inherit_overlay(
        &self,
        draft: &QuestInheritDraft,
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let snap = &draft.snapshot;
        let has_bg = !snap.background.trim().is_empty();
        let has_ctx = !snap.context_summary.trim().is_empty() || !snap.context_sources.is_empty();
        let has_cons = !snap.constraints.is_empty();
        let has_art = !snap.artifacts.is_empty();
        let has_dec = !snap.decisions.is_empty();
        let has_unres = !snap.unresolved_items.is_empty();

        let selected_art_count = if draft.selection.include_artifacts {
            draft.selected_artifact_flags.iter().filter(|&&f| f).count()
        } else {
            0
        };
        let selected_dec_count = if draft.selection.include_decisions {
            draft.selected_decision_flags.iter().filter(|&&f| f).count()
        } else {
            0
        };
        let selected_unres_count = if draft.selection.include_unresolved_items {
            draft
                .selected_unresolved_flags
                .iter()
                .filter(|&&f| f)
                .count()
        } else {
            0
        };

        div()
            .v_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(theme.background)
            // Top bar
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_5()
                    .py_3()
                    .bg(theme.sidebar)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("qb-inherit-back-btn")
                                    .xsmall()
                                    .ghost()
                                    .label(t(lang, "← ボードに戻る", "← Back to Board"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.quest_board_ui.overlay = QuestBoardOverlay::None;
                                        this.quest_board_ui.inherit_draft = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.foreground)
                                    .child(format!(
                                        "{} — {}",
                                        t(lang, "クエストを継承して新規作成", "Create Inherited Quest"),
                                        snap.parent_quest_title
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("qb-inherit-select-all")
                                    .xsmall()
                                    .outline()
                                    .label(t(lang, "すべて選択", "Select All"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(ref mut d) = this.quest_board_ui.inherit_draft {
                                            d.set_all(true);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("qb-inherit-clear-all")
                                    .xsmall()
                                    .ghost()
                                    .label(t(lang, "すべて解除", "Clear All"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(ref mut d) = this.quest_board_ui.inherit_draft {
                                            d.set_all(false);
                                        }
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            // Scrollable form body
            .child(
                div()
                    .id("qb-inherit-scroll")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_4()
                    .p_5()
                    .overflow_y_scroll()
                    .when_some(draft.error.as_ref(), |el, err| {
                        el.child(
                            div()
                                .p_2p5()
                                .rounded(px(6.0))
                                .bg(status_red().opacity(0.12))
                                .border_1()
                                .border_color(status_red().opacity(0.45))
                                .text_xs()
                                .text_color(status_red())
                                .child(err.clone()),
                        )
                    })
                    // New quest title & initial request
                    .child(
                        div()
                            .v_flex()
                            .gap_2()
                            .p_4()
                            .rounded(px(8.0))
                            .bg(theme.sidebar)
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.foreground)
                                    .child(t(lang, "新しいクエストの基本情報", "New Quest Details")),
                            )
                            .child(
                                div()
                                    .v_flex()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(t(lang, "クエスト名 *", "Title *")),
                                    )
                                    .child(Input::new(&self.quest_board_ui.inherit_title_input).small()),
                            )
                            .child(
                                div()
                                    .v_flex()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(t(
                                                lang,
                                                "今回の初期依頼 / 新たなゴール（任意）",
                                                "Initial Request / New Goal (Optional)",
                                            )),
                                    )
                                    .child(Input::new(&self.quest_board_ui.inherit_request_input).small()),
                            ),
                    )
                    // Selectable Inheritance Checkboxes
                    .child(
                        div()
                            .v_flex()
                            .gap_2p5()
                            .p_4()
                            .rounded(px(8.0))
                            .bg(theme.sidebar)
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .v_flex()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(theme.foreground)
                                            .child(t(
                                                lang,
                                                "引き継ぐ項目を選択（チェックした項目のみコピーされます）",
                                                "Select Items to Inherit (Only checked items are copied)",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(t(
                                                lang,
                                                "すべてのテキストは機密除去（サニタイズ）されます。過去の計画承認や Party Leader 権限は引き継がれず、Clarifying から開始します。",
                                                "All inherited text is sanitized. Previous plan approvals and Party Leader authority are never carried over; the new Quest starts in Clarifying.",
                                            )),
                                    ),
                            )
                            // 1. Background
                            .child(checkbox_row(
                                SharedString::from("qb-inherit-bg"),
                                draft.selection.include_background,
                                format!(
                                    "{}{}",
                                    t(lang, "背景 (Background)", "Background"),
                                    if has_bg {
                                        ""
                                    } else {
                                        t(lang, " — データなし", " — empty")
                                    }
                                ),
                                has_bg.then(|| snap.background.clone()),
                                theme,
                                cx.listener(move |this, _, _, cx| {
                                    if has_bg {
                                        if let Some(ref mut d) = this.quest_board_ui.inherit_draft {
                                            d.selection.include_background =
                                                !d.selection.include_background;
                                        }
                                        cx.notify();
                                    }
                                }),
                            ))
                            // 2. Context & Sources
                            .child(checkbox_row(
                                SharedString::from("qb-inherit-ctx"),
                                draft.selection.include_context,
                                format!(
                                    "{}{}",
                                    t(
                                        lang,
                                        "引き継ぎコンテキスト & 参照元 (Context)",
                                        "Context Summary & Sources"
                                    ),
                                    if has_ctx {
                                        format!(" ({} {})", snap.context_sources.len(), t(lang, "件参照", "source(s)"))
                                    } else {
                                        t(lang, " — データなし", " — empty").to_string()
                                    }
                                ),
                                has_ctx.then(|| {
                                    if !snap.context_summary.is_empty() {
                                        snap.context_summary.clone()
                                    } else {
                                        snap.context_sources.join(", ")
                                    }
                                }),
                                theme,
                                cx.listener(move |this, _, _, cx| {
                                    if has_ctx {
                                        if let Some(ref mut d) = this.quest_board_ui.inherit_draft {
                                            d.selection.include_context =
                                                !d.selection.include_context;
                                        }
                                        cx.notify();
                                    }
                                }),
                            ))
                            // 3. Constraints
                            .child(checkbox_row(
                                SharedString::from("qb-inherit-cons"),
                                draft.selection.include_constraints,
                                format!(
                                    "{} ({})",
                                    t(lang, "制約条件 (Constraints)", "Constraints"),
                                    snap.constraints.len()
                                ),
                                has_cons.then(|| snap.constraints.join(" / ")),
                                theme,
                                cx.listener(move |this, _, _, cx| {
                                    if has_cons {
                                        if let Some(ref mut d) = this.quest_board_ui.inherit_draft {
                                            d.selection.include_constraints =
                                                !d.selection.include_constraints;
                                        }
                                        cx.notify();
                                    }
                                }),
                            ))
                            // 4. Artifacts (Category + per-item checkboxes)
                            .child(
                                div()
                                    .v_flex()
                                    .gap_1()
                                    .child(checkbox_row(
                                        SharedString::from("qb-inherit-art-cat"),
                                        draft.selection.include_artifacts,
                                        format!(
                                            "{} ({selected_art_count}/{})",
                                            t(lang, "成果物 (Artifacts)", "Artifacts"),
                                            snap.artifacts.len()
                                        ),
                                        (!has_art)
                                            .then(|| t(lang, "データなし", "None").to_string()),
                                        theme,
                                        cx.listener(move |this, _, _, cx| {
                                            if has_art {
                                                if let Some(ref mut d) =
                                                    this.quest_board_ui.inherit_draft
                                                {
                                                    d.selection.include_artifacts =
                                                        !d.selection.include_artifacts;
                                                }
                                                cx.notify();
                                            }
                                        }),
                                    ))
                                    .when(has_art && draft.selection.include_artifacts, |el| {
                                        el.child(
                                            div()
                                                .v_flex()
                                                .gap_1()
                                                .pl_5()
                                                .children(snap.artifacts.iter().enumerate().map(
                                                    |(i, art)| {
                                                        let checked = draft
                                                            .selected_artifact_flags
                                                            .get(i)
                                                            .copied()
                                                            .unwrap_or(true);
                                                        checkbox_row(
                                                            SharedString::from(format!(
                                                                "qb-inherit-art-{i}"
                                                            )),
                                                            checked,
                                                            format!(
                                                                "[{}] {}: {}",
                                                                artifact_kind_label(art.kind, lang),
                                                                art.label,
                                                                art.value
                                                            ),
                                                            None,
                                                            theme,
                                                            cx.listener(move |this, _, _, cx| {
                                                                if let Some(ref mut d) =
                                                                    this.quest_board_ui.inherit_draft
                                                                {
                                                                    if let Some(slot) = d
                                                                        .selected_artifact_flags
                                                                        .get_mut(i)
                                                                    {
                                                                        *slot = !*slot;
                                                                    }
                                                                }
                                                                cx.notify();
                                                            }),
                                                        )
                                                    },
                                                )),
                                        )
                                    }),
                            )
                            // 5. Decisions (Category + per-item checkboxes)
                            .child(
                                div()
                                    .v_flex()
                                    .gap_1()
                                    .child(checkbox_row(
                                        SharedString::from("qb-inherit-dec-cat"),
                                        draft.selection.include_decisions,
                                        format!(
                                            "{} ({selected_dec_count}/{})",
                                            t(lang, "決定事項 (Decisions)", "Decisions"),
                                            snap.decisions.len()
                                        ),
                                        (!has_dec)
                                            .then(|| t(lang, "データなし", "None").to_string()),
                                        theme,
                                        cx.listener(move |this, _, _, cx| {
                                            if has_dec {
                                                if let Some(ref mut d) =
                                                    this.quest_board_ui.inherit_draft
                                                {
                                                    d.selection.include_decisions =
                                                        !d.selection.include_decisions;
                                                }
                                                cx.notify();
                                            }
                                        }),
                                    ))
                                    .when(has_dec && draft.selection.include_decisions, |el| {
                                        el.child(
                                            div()
                                                .v_flex()
                                                .gap_1()
                                                .pl_5()
                                                .children(snap.decisions.iter().enumerate().map(
                                                    |(i, dec)| {
                                                        let checked = draft
                                                            .selected_decision_flags
                                                            .get(i)
                                                            .copied()
                                                            .unwrap_or(true);
                                                        checkbox_row(
                                                            SharedString::from(format!(
                                                                "qb-inherit-dec-{i}"
                                                            )),
                                                            checked,
                                                            dec.clone(),
                                                            None,
                                                            theme,
                                                            cx.listener(move |this, _, _, cx| {
                                                                if let Some(ref mut d) =
                                                                    this.quest_board_ui.inherit_draft
                                                                {
                                                                    if let Some(slot) = d
                                                                        .selected_decision_flags
                                                                        .get_mut(i)
                                                                    {
                                                                        *slot = !*slot;
                                                                    }
                                                                }
                                                                cx.notify();
                                                            }),
                                                        )
                                                    },
                                                )),
                                        )
                                    }),
                            )
                            // 6. Unresolved Items (Category + per-item checkboxes)
                            .child(
                                div()
                                    .v_flex()
                                    .gap_1()
                                    .child(checkbox_row(
                                        SharedString::from("qb-inherit-unres-cat"),
                                        draft.selection.include_unresolved_items,
                                        format!(
                                            "{} ({selected_unres_count}/{})",
                                            t(
                                                lang,
                                                "残課題・未解決事項 (Unresolved Items)",
                                                "Unresolved Items"
                                            ),
                                            snap.unresolved_items.len()
                                        ),
                                        (!has_unres)
                                            .then(|| t(lang, "データなし", "None").to_string()),
                                        theme,
                                        cx.listener(move |this, _, _, cx| {
                                            if has_unres {
                                                if let Some(ref mut d) =
                                                    this.quest_board_ui.inherit_draft
                                                {
                                                    d.selection.include_unresolved_items =
                                                        !d.selection.include_unresolved_items;
                                                }
                                                cx.notify();
                                            }
                                        }),
                                    ))
                                    .when(
                                        has_unres && draft.selection.include_unresolved_items,
                                        |el| {
                                            el.child(div().v_flex().gap_1().pl_5().children(
                                                snap.unresolved_items.iter().enumerate().map(
                                                    |(i, unres)| {
                                                        let checked = draft
                                                            .selected_unresolved_flags
                                                            .get(i)
                                                            .copied()
                                                            .unwrap_or(true);
                                                        checkbox_row(
                                                            SharedString::from(format!(
                                                                "qb-inherit-unres-{i}"
                                                            )),
                                                            checked,
                                                            unres.clone(),
                                                            None,
                                                            theme,
                                                            cx.listener(move |this, _, _, cx| {
                                                                if let Some(ref mut d) =
                                                                    this.quest_board_ui.inherit_draft
                                                                {
                                                                    if let Some(slot) = d
                                                                        .selected_unresolved_flags
                                                                        .get_mut(i)
                                                                    {
                                                                        *slot = !*slot;
                                                                    }
                                                                }
                                                                cx.notify();
                                                            }),
                                                        )
                                                    },
                                                ),
                                            ))
                                        },
                                    ),
                            ),
                    ),
            )
            // Sticky Action Footer
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .px_5()
                    .py_3()
                    .bg(theme.sidebar)
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        Button::new("qb-inherit-cancel-btn")
                            .small()
                            .ghost()
                            .label(t(lang, "キャンセル", "Cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.quest_board_ui.overlay = QuestBoardOverlay::None;
                                this.quest_board_ui.inherit_draft = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("qb-inherit-create-btn")
                            .small()
                            .primary()
                            .label(t(
                                lang,
                                "継承クエストを作成して開始",
                                "Create Inherited Quest",
                            ))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit_inherited_quest(window, cx);
                            })),
                    ),
            )
    }
}

fn checkbox_row(
    id: SharedString,
    checked: bool,
    label: String,
    subtitle: Option<String>,
    theme: &Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .h_flex()
        .items_start()
        .gap_2()
        .p_2()
        .rounded(px(6.0))
        .bg(theme.background)
        .border_1()
        .border_color(if checked {
            Hsla::from(accent()).opacity(0.55)
        } else {
            theme.border
        })
        .cursor_pointer()
        .hover(|s| s.border_color(accent().opacity(0.6)))
        .on_click(on_click)
        .child(
            div()
                .mt(px(1.0))
                .w(px(14.0))
                .h(px(14.0))
                .flex_shrink_0()
                .rounded(px(3.0))
                .border_1()
                .border_color(if checked {
                    Hsla::from(accent())
                } else {
                    theme.muted_foreground.opacity(0.6)
                })
                .bg(if checked {
                    Hsla::from(accent())
                } else {
                    gpui::transparent_black()
                })
                .h_flex()
                .items_center()
                .justify_center()
                .text_xs()
                .font_weight(FontWeight::BOLD)
                .text_color(theme.background)
                .child(if checked { "✓" } else { "" }),
        )
        .child(
            div()
                .v_flex()
                .gap_0p5()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(label),
                )
                .when_some(subtitle, |el, sub| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(sub),
                    )
                }),
        )
}

fn clear_report_bullet_block(
    heading: &str,
    items: &[String],
    accent_color: Hsla,
    theme: &Theme,
) -> Div {
    div()
        .v_flex()
        .gap_0p5()
        .p_2()
        .rounded(px(6.0))
        .bg(theme.background)
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::BOLD)
                .text_color(accent_color)
                .child(heading.to_string()),
        )
        .children(items.iter().map(|item| {
            div()
                .pl_2()
                .text_xs()
                .text_color(theme.foreground)
                .child(format!("• {item}"))
        }))
}

fn board_empty_card(title: &str, subtitle: &str, theme: &Theme) -> Div {
    div()
        .v_flex()
        .gap_1()
        .p_5()
        .rounded(px(8.0))
        .bg(theme.sidebar)
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(title.to_string()),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(subtitle.to_string()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as ChronoDuration;
    use same_core::{ApprovalMode, TaskArtifact, TaskArtifactKind};

    fn make_task(id: &str, deps: &[&str], status: Option<QuestTaskStatus>) -> BoardTaskItem {
        BoardTaskItem {
            planned_id: id.into(),
            runtime_id: Some(format!("rt-{id}")),
            title: format!("Task {id}"),
            description: String::new(),
            assigned_party_member_id: Some("pm1".into()),
            assignee_label: "Dev [Developer]".into(),
            assignee_session_id: None,
            depends_on: deps.iter().map(|s| s.to_string()).collect(),
            can_run_parallel: false,
            acceptance_criteria: vec![],
            status,
            failure_kind: None,
            attempt_count: 0,
            max_retries: 1,
            artifact_count: 0,
            result_summary: None,
            blocker_reason: None,
            error: None,
            progress_notes: vec![],
            can_dispatch_ready: false,
            can_retry_task: false,
            can_cancel_task: false,
        }
    }

    #[test]
    fn kanban_columns_cover_all_six_distinct_columns_and_statuses() {
        assert_eq!(KanbanColumn::ALL.len(), 4);
        assert_eq!(KanbanColumn::from_status(None), KanbanColumn::Pending);
        assert_eq!(
            KanbanColumn::from_status(Some(QuestTaskStatus::Pending)),
            KanbanColumn::Pending
        );
        assert_eq!(
            KanbanColumn::from_status(Some(QuestTaskStatus::Ready)),
            KanbanColumn::Pending
        );
        assert_eq!(
            KanbanColumn::from_status(Some(QuestTaskStatus::Running)),
            KanbanColumn::Working
        );
        assert_eq!(
            KanbanColumn::from_status(Some(QuestTaskStatus::CompletionReported)),
            KanbanColumn::Working
        );
        assert_eq!(
            KanbanColumn::from_status(Some(QuestTaskStatus::Blocked)),
            KanbanColumn::Blocked
        );
        assert_eq!(
            KanbanColumn::from_status(Some(QuestTaskStatus::Interrupted)),
            KanbanColumn::Blocked
        );
        assert_eq!(
            KanbanColumn::from_status(Some(QuestTaskStatus::Failed)),
            KanbanColumn::Blocked
        );
        assert_eq!(
            KanbanColumn::from_status(Some(QuestTaskStatus::Completed)),
            KanbanColumn::Done
        );
        assert_eq!(
            KanbanColumn::from_status(Some(QuestTaskStatus::Cancelled)),
            KanbanColumn::Done
        );
    }

    #[test]
    fn dag_layers_topologically_group_diamond_and_handle_cycles_safely() {
        let tasks = vec![
            make_task("t1", &[], Some(QuestTaskStatus::Completed)),
            make_task("t2", &["t1"], Some(QuestTaskStatus::Running)),
            make_task("t3", &["t1"], Some(QuestTaskStatus::Ready)),
            make_task("t4", &["t2", "t3"], Some(QuestTaskStatus::Pending)),
        ];
        let layers = compute_dag_layers(&tasks);
        assert_eq!(layers.len(), 3);
        assert_eq!(layers[0].len(), 1);
        assert_eq!(layers[0][0].task.planned_id, "t1");
        assert_eq!(layers[0][0].dependents, vec!["t2", "t3"]);
        assert_eq!(layers[1].len(), 2);
        assert_eq!(layers[2].len(), 1);
        assert_eq!(layers[2][0].task.planned_id, "t4");

        // Malformed cyclic input must terminate cleanly without panicking.
        let cyclic = vec![
            make_task("a", &["b"], None),
            make_task("b", &["a"], None),
        ];
        let cyclic_layers = compute_dag_layers(&cyclic);
        let total: usize = cyclic_layers.iter().map(Vec::len).sum();
        assert_eq!(total, 2);
    }

    #[test]
    fn collect_artifacts_merges_tasks_attempts_completion_report_and_resolves_sessions() {
        let now = Utc::now();
        let member = PartyMemberRuntime {
            id: "pm1".into(),
            run_id: "r1".into(),
            quest_id: "q1".into(),
            planned_member_id: "dev-1".into(),
            name: "Builder".into(),
            role: "Developer".into(),
            description: String::new(),
            provider_id: Some("claude".into()),
            model: None,
            skills: vec![],
            approval_mode: None,
            constraints: vec![],
            session_id: Some("sess-member-1".into()),
            workdir_path: None,
            branch_name: None,
            is_worktree: false,
            current_task_id: None,
            current_attempt_id: None,
            status: PartyMemberStatus::Completed,
            updated_at: now,
        };
        let task = QuestTaskRuntime {
            id: "rt1".into(),
            run_id: "r1".into(),
            quest_id: "q1".into(),
            planned_task_id: "t1".into(),
            title: "Build UI".into(),
            description: String::new(),
            assigned_party_member_id: "pm1".into(),
            depends_on: vec![],
            can_run_parallel: false,
            acceptance_criteria: vec![],
            status: QuestTaskStatus::Completed,
            active_attempt_id: None,
            attempt_count: 1,
            max_retries: 1,
            result_summary: Some("Done".into()),
            artifacts: vec![
                TaskArtifact {
                    kind: TaskArtifactKind::File,
                    label: "Board module".into(),
                    value: "crates/same-app/src/app/quest_board.rs".into(),
                    workdir_path: None,
                    branch_name: None,
                },
                TaskArtifact {
                    kind: TaskArtifactKind::Commit,
                    label: "Main commit".into(),
                    value: "abc1234".into(),
                    workdir_path: None,
                    branch_name: None,
                },
            ],
            progress_notes: vec![],
            blocker_reason: None,
            failure_kind: None,
            error: None,
            started_at: Some(now - ChronoDuration::seconds(30)),
            finished_at: Some(now),
            updated_at: now,
        };
        let attempts = vec![
            TaskAttempt {
                id: "a1".into(),
                task_id: "rt1".into(),
                run_id: "r1".into(),
                party_member_id: "pm1".into(),
                session_id: "s1".into(),
                attempt_number: 1,
                status: TaskAttemptStatus::Completed,
                workdir_path: None,
                branch_name: Some("feat/board".into()),
                commit_sha: Some("abc1234".into()), // duplicate of task artifact
                result_summary: None,
                error: None,
                failure_kind: None,
                started_at: now - ChronoDuration::seconds(30),
                finished_at: Some(now),
            },
            TaskAttempt {
                id: "a2".into(),
                task_id: "rt1".into(),
                run_id: "r1".into(),
                party_member_id: "pm1".into(),
                session_id: "s2".into(),
                attempt_number: 2,
                status: TaskAttemptStatus::Completed,
                workdir_path: None,
                branch_name: Some("feat/board".into()),
                commit_sha: Some("def5678".into()), // unique commit
                result_summary: None,
                error: None,
                failure_kind: None,
                started_at: now - ChronoDuration::seconds(10),
                finished_at: Some(now),
            },
        ];
        let report = QuestCompletionReport {
            summary: "Final summary".into(),
            outcomes: vec![],
            artifacts: vec![
                // Duplicate of task file artifact -> deduplicated
                TaskArtifact {
                    kind: TaskArtifactKind::File,
                    label: "Board module".into(),
                    value: "crates/same-app/src/app/quest_board.rs".into(),
                    workdir_path: None,
                    branch_name: None,
                },
                // Unique URL artifact from final report -> included with leader session
                TaskArtifact {
                    kind: TaskArtifactKind::Url,
                    label: "Release Notes".into(),
                    value: "https://example.com/release".into(),
                    workdir_path: None,
                    branch_name: None,
                },
            ],
            decisions: vec![],
            lessons_learned: vec![],
            unresolved_items: vec![],
            criteria_verified: vec![],
            ready_for_completion: true,
            submitted_at: now,
        };

        let collected = collect_board_artifacts(
            &[task],
            &attempts,
            &[member],
            Some(&report),
            Some("sess-leader"),
        );
        assert_eq!(collected.len(), 4);
        assert_eq!(collected[0].kind, TaskArtifactKind::File);
        assert_eq!(collected[0].session_id.as_deref(), Some("sess-member-1"));
        assert_eq!(collected[1].value, "abc1234");
        assert_eq!(collected[2].kind, TaskArtifactKind::Commit);
        assert_eq!(collected[2].value, "def5678");
        assert_eq!(collected[2].session_id.as_deref(), Some("s2"));
        assert_eq!(collected[3].kind, TaskArtifactKind::Url);
        assert_eq!(collected[3].session_id.as_deref(), Some("sess-leader"));
    }

    #[test]
    fn elapsed_duration_formats_bilingually() {
        assert_eq!(fmt_elapsed_duration(42, Language::Ja), "42秒");
        assert_eq!(fmt_elapsed_duration(42, Language::En), "42s");
        assert_eq!(fmt_elapsed_duration(125, Language::Ja), "2分5秒");
        assert_eq!(fmt_elapsed_duration(125, Language::En), "2m 5s");
        assert_eq!(fmt_elapsed_duration(3720, Language::Ja), "1時間2分");
        assert_eq!(fmt_elapsed_duration(3720, Language::En), "1h 2m");
    }

    #[test]
    fn board_tabs_have_distinct_non_empty_bilingual_labels() {
        let mut ja_labels = HashSet::new();
        let mut en_labels = HashSet::new();
        for tab in QuestBoardTab::ALL {
            let ja = tab.label(Language::Ja);
            let en = tab.label(Language::En);
            assert!(!ja.trim().is_empty());
            assert!(!en.trim().is_empty());
            assert!(ja_labels.insert(ja));
            assert!(en_labels.insert(en));
        }
        assert_eq!(ja_labels.len(), 5);
        assert_eq!(en_labels.len(), 5);
    }

    #[test]
    fn timeline_includes_member_instructions_and_attempt_spans_preserve_session_id() {
        let base = Utc::now() - ChronoDuration::minutes(10);
        let quest = Quest {
            id: "q1".into(),
            project_id: "p1".into(),
            title: "Board Quest".into(),
            goal: "Verify timeline".into(),
            instructions: String::new(),
            initial_request: String::new(),
            background: String::new(),
            success_criteria: vec![],
            constraints: vec![],
            context_summary: String::new(),
            context_sources: vec![],
            leader_session_id: Some("leader-1".into()),
            approved_plan_id: Some("pl1".into()),
            parent_quest_id: None,
            inherited_fields: vec![],
            status: QuestStatus::Running,
            pinned: false,
            created_at: base,
            updated_at: base,
        };
        let run = QuestRun {
            id: "r1".into(),
            quest_id: "q1".into(),
            plan_id: "pl1".into(),
            plan_revision: 1,
            status: QuestRunStatus::Running,
            base_commit: Some("1234567890".into()),
            max_concurrency: 2,
            max_retries: 1,
            leader_summary: None,
            completion_report: None,
            failure_reason: None,
            started_at: base + ChronoDuration::minutes(2),
            finished_at: None,
            updated_at: base + ChronoDuration::minutes(5),
        };
        let att1 = TaskAttempt {
            id: "a1".into(),
            task_id: "rt1".into(),
            run_id: "r1".into(),
            party_member_id: "pm1".into(),
            session_id: "s1".into(),
            attempt_number: 1,
            status: TaskAttemptStatus::Completed,
            workdir_path: None,
            branch_name: None,
            commit_sha: None,
            result_summary: Some("Ok".into()),
            error: None,
            failure_kind: None,
            started_at: base + ChronoDuration::minutes(3),
            finished_at: Some(base + ChronoDuration::minutes(6)),
        };
        let inst = MemberInstruction {
            id: "i1".into(),
            run_id: "r1".into(),
            quest_id: "q1".into(),
            party_member_id: "pm1".into(),
            task_id: None,
            sender: InstructionSender::User,
            content: "Please add unit tests too".into(),
            delivered: false,
            created_at: base + ChronoDuration::minutes(4),
            delivered_at: None,
        };

        let entries = compute_timeline_entries(
            &quest,
            None,
            Some(&run),
            &[],
            &[],
            std::slice::from_ref(&att1),
            &[],
            &[inst],
            &[],
            Language::En,
        );
        assert_eq!(entries.len(), 4);
        assert!(entries
            .iter()
            .any(|e| e.category == TimelineCategory::Instruction));
        assert!(entries[0].at >= entries[1].at);
        assert!(entries[1].at >= entries[2].at);
        assert!(entries[2].at >= entries[3].at);

        let spans = compute_attempt_spans(
            &run,
            &[],
            &[],
            &[att1],
            base + ChronoDuration::minutes(10),
        );
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].session_id, "s1");
        assert!(spans[0].start_ratio >= 0.0 && spans[0].start_ratio <= 1.0);
        assert!(spans[0].width_ratio > 0.0 && spans[0].start_ratio + spans[0].width_ratio <= 1.01);
        assert_eq!(spans[0].duration_secs, 180);
    }

    #[test]
    fn completion_report_builder_preserves_structured_fields_and_applies_user_edits() {
        let now = Utc::now();
        let quest = Quest {
            id: "q1".into(),
            project_id: "p1".into(),
            title: "Ship Board".into(),
            goal: "Complete Quest Board".into(),
            instructions: String::new(),
            initial_request: String::new(),
            background: String::new(),
            success_criteria: vec!["Kanban works".into(), "DAG works".into()],
            constraints: vec![],
            context_summary: String::new(),
            context_sources: vec![],
            leader_session_id: None,
            approved_plan_id: None,
            parent_quest_id: None,
            inherited_fields: vec![],
            status: QuestStatus::AwaitingCompletion,
            pinned: false,
            created_at: now,
            updated_at: now,
        };
        let existing = QuestCompletionReport {
            summary: "Initial summary".into(),
            outcomes: vec!["Implemented board".into()],
            artifacts: vec![],
            decisions: vec!["Use 6 columns".into()],
            lessons_learned: vec!["Cache snapshot for render".into()],
            unresolved_items: vec!["Add keyboard shortcuts later".into()],
            criteria_verified: vec![],
            ready_for_completion: true,
            submitted_at: now,
        };
        let fallback_art = vec![TaskArtifact {
            kind: TaskArtifactKind::File,
            label: "Quest Board".into(),
            value: "crates/same-app/src/app/quest_board.rs".into(),
            workdir_path: None,
            branch_name: None,
        }];

        let input = build_completion_report_input_from_draft(
            &quest,
            Some(&existing),
            "User-verified final summary",
            &[true, false],
            &fallback_art,
        );
        assert_eq!(input.summary, "User-verified final summary");
        assert_eq!(input.outcomes, vec!["Implemented board"]);
        assert_eq!(input.decisions, vec!["Use 6 columns"]);
        assert_eq!(input.lessons_learned, vec!["Cache snapshot for render"]);
        assert_eq!(input.unresolved_items, vec!["Add keyboard shortcuts later"]);
        assert_eq!(input.criteria_verified, vec!["Kanban works"]);
        assert_eq!(input.artifacts.len(), 1);
        assert!(input.ready_for_completion);
    }

    #[test]
    fn inheritance_request_builder_enforces_strict_opt_in_and_item_filtering() {
        let snapshot = QuestInheritableSnapshot {
            parent_quest_id: "q-parent".into(),
            parent_quest_title: "Parent Quest".into(),
            background: "Core background".into(),
            context_summary: "Parent context".into(),
            context_sources: vec!["README.md".into()],
            constraints: vec!["No telemetry".into()],
            artifacts: vec![
                TaskArtifact {
                    kind: TaskArtifactKind::File,
                    label: "Keep".into(),
                    value: "a.rs".into(),
                    workdir_path: None,
                    branch_name: None,
                },
                TaskArtifact {
                    kind: TaskArtifactKind::File,
                    label: "Skip".into(),
                    value: "b.rs".into(),
                    workdir_path: None,
                    branch_name: None,
                },
            ],
            decisions: vec!["Decision 1".into(), "Decision 2".into()],
            unresolved_items: vec!["Follow-up A".into()],
        };

        let mut draft = QuestInheritDraft::from_snapshot(snapshot);
        assert!(draft.selection.include_background);
        assert!(draft.selection.include_artifacts);
        // Uncheck background, uncheck second artifact, uncheck all unresolved items
        draft.selection.include_background = false;
        draft.selected_artifact_flags[1] = false;
        draft.selected_decision_flags[0] = false;
        draft.selected_unresolved_flags[0] = false;

        let req = build_inheritance_request_from_draft(&draft, "  Child Quest  ", "Next phase");
        assert_eq!(req.parent_quest_id, "q-parent");
        assert_eq!(req.title, "Child Quest");
        assert_eq!(req.initial_request, "Next phase");
        assert!(!req.selection.include_background);
        assert!(req.selection.include_artifacts);
        assert_eq!(req.selected_artifacts.as_ref().map(Vec::len), Some(1));
        assert_eq!(req.selected_artifacts.as_ref().unwrap()[0].label, "Keep");
        assert!(req.selection.include_decisions);
        assert_eq!(req.selected_decisions, Some(vec!["Decision 2".to_string()]));
        // Empty item selection disables the category flag cleanly
        assert!(!req.selection.include_unresolved_items);
    }

    #[test]
    fn proposed_member_diff_distinguishes_added_modified_and_unchanged() {
        let now = Utc::now();
        let existing = PartyMemberRuntime {
            id: "pm1".into(),
            run_id: "r1".into(),
            quest_id: "q1".into(),
            planned_member_id: "dev-1".into(),
            name: "Dev".into(),
            role: "Developer".into(),
            description: String::new(),
            provider_id: Some("claude".into()),
            model: None,
            skills: vec![],
            approval_mode: Some(ApprovalMode::AcceptEdits),
            constraints: vec![],
            session_id: None,
            workdir_path: None,
            branch_name: None,
            is_worktree: false,
            current_task_id: None,
            current_attempt_id: None,
            status: PartyMemberStatus::Idle,
            updated_at: now,
        };
        let same = PlannedPartyMember {
            id: "dev-1".into(),
            name: "Dev".into(),
            role: "Developer".into(),
            description: String::new(),
            provider_id: Some("claude".into()),
            model: None,
            skills: vec![],
            approval_mode: Some(ApprovalMode::AcceptEdits),
            constraints: vec![],
        };
        let mut modified = same.clone();
        modified.approval_mode = Some(ApprovalMode::FullAccess);
        let added = PlannedPartyMember {
            id: "qa-1".into(),
            name: "QA".into(),
            role: "Tester".into(),
            description: String::new(),
            provider_id: Some("codex".into()),
            model: None,
            skills: vec![],
            approval_mode: Some(ApprovalMode::Plan),
            constraints: vec![],
        };

        assert_eq!(
            diff_proposed_member(&same, std::slice::from_ref(&existing)),
            ProposedMemberDiff::Unchanged
        );
        assert_eq!(
            diff_proposed_member(&modified, std::slice::from_ref(&existing)),
            ProposedMemberDiff::Modified
        );
        assert_eq!(
            diff_proposed_member(&added, &[existing]),
            ProposedMemberDiff::Added
        );
    }
}
