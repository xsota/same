//! Dedicated Quest Board workspace view: provides a full-width operational view of
//! Quests across five switchable perspectives plus Quest Clear & Selective Inheritance flows:
//! 1. Kanban board (Pending / Ready / Running / Blocked / Completed / Failed, standard / compact cards)
//! 2. Dependency Graph (stage rows with Bézier dependency edges and upstream/downstream highlighting)
//! 3. Execution Timeline (Gantt attempt band + filterable event list, linked by scrolling)
//! 4. Artifacts (aggregated deliverables with kind filter, session jump & file/copy actions)
//! 5. Party & Quota Summary (Party Leader + member ⋯ actions + collapsible provider quota & token stats)
//!
//! Layout: two-row header, needs-action strip ([`inbox`]), view tabs, and a right pane with
//! `[詳細 (Inspector)] [Leader]` tabs (collapsible, resizable).

mod dag;
mod inbox;

use super::quest::{approval_mode_short, icon_label, primary_action_for, quest_status_badge_label};
use super::runtime::inspect_member_worktree_summary;
use super::token_stats::{fmt_tokens, period_label, PERIODS as STATS_PERIODS};
use super::usage::{fmt_duration, fmt_pct, local_time, QUOTA_REFRESH_SOON};
use super::{MainView, NoteKind, SameAppView};
use crate::i18n::t;
use crate::theme::{
    accent, accent_indicator, accent_text, status_amber, status_border, status_green, status_red,
    status_surface, TextScale as _,
};
use crate::workspace_fs::reveal_in_file_manager;
use chrono::{DateTime, Utc};
use gpui::{
    div, prelude::FluentBuilder as _, px, relative, AnyElement, AppContext as _, ClipboardItem,
    Context, Div, Entity, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _, Theme,
};
use gpui_kit_assets::IconName as LucideIcon;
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
    /// Full plan approval review (diff, permission warning, fixed decision footer).
    PlanReview,
}

#[derive(Debug, Clone)]
pub(super) struct QuestClearDraft {
    pub quest_id: String,
    pub criteria_checked: Vec<bool>,
    pub extract_memory: bool,
    /// Blocker set the user acknowledged with "警告を確認して確定" (first step of the
    /// two-step confirmation). Reset whenever the current blocker set differs.
    pub acknowledged_blockers: Option<ClearPrecheck>,
    /// Cached isolated worktree warnings `(member_id, summary)` captured when opening or
    /// refreshing Quest Clear so `render()` does not run Git or hash files on every frame.
    pub cached_worktree_warnings: Vec<(String, super::runtime::MemberWorktreeSummary)>,
    /// Cached unmerged-worktree blocker keys matching `cached_worktree_warnings`.
    pub cached_unmerged_worktrees: Vec<String>,
    /// Cached dirty-worktree blocker keys matching `cached_worktree_warnings`.
    pub cached_dirty_worktrees: Vec<String>,
}

/// Pre-confirmation check for Quest Clear: anything here forces a two-step confirmation.
/// Stores sorted blocker identities (not just counts) so replacing one blocker with another
/// invalidates any prior acknowledgement.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ClearPrecheck {
    /// Member IDs whose isolated worktree has commits not merged into the merge target.
    pub unmerged_worktrees: Vec<String>,
    /// Member IDs whose isolated worktree has uncommitted changes.
    pub dirty_worktrees: Vec<String>,
    /// Indices of Quest success criteria (acceptance conditions) not checked as met.
    pub unmet_criteria: Vec<usize>,
    /// IDs of Leader questions still open.
    pub open_questions: Vec<String>,
}

/// Quest Clear may be submitted when there are no blockers, or when the user acknowledged
/// exactly the current blocker set (a changed set needs a fresh acknowledgement).
pub(super) fn clear_confirm_allowed(
    pre: &ClearPrecheck,
    acknowledged: Option<&ClearPrecheck>,
) -> bool {
    !pre.has_blockers() || acknowledged == Some(pre)
}

impl ClearPrecheck {
    pub(super) fn has_blockers(&self) -> bool {
        !self.unmerged_worktrees.is_empty()
            || !self.dirty_worktrees.is_empty()
            || !self.unmet_criteria.is_empty()
            || !self.open_questions.is_empty()
    }
}

/// Snapshot key for an unmerged worktree blocker: binds the member ID to its current HEAD
/// commit and ahead-count so new commits invalidate any prior Quest Clear acknowledgement.
fn worktree_unmerged_key(
    member_id: &str,
    summary: &super::runtime::MemberWorktreeSummary,
) -> String {
    let head = same_core::current_head_commit(&summary.path).unwrap_or_default();
    format!("{member_id}:{head}:{}", summary.ahead_commits)
}

/// Deterministic 64-bit FNV-1a mixer for worktree content fingerprinting.
fn fnv1a_update(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

/// Snapshot key for a dirty worktree blocker: fingerprints `git status --porcelain -z`,
/// staged/unstaged diffs against `HEAD` (or index + working tree), and the contents of
/// untracked files so subsequent edits to already-dirty files invalidate prior acknowledgement.
fn worktree_dirty_key(member_id: &str, summary: &super::runtime::MemberWorktreeSummary) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let git_out = |args: &[&str]| -> Vec<u8> {
        std::process::Command::new("git")
            .args(args)
            .current_dir(&summary.path)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| o.stdout)
            .unwrap_or_default()
    };

    let status = git_out(&["status", "--porcelain", "-z"]);
    fnv1a_update(&mut hash, b"status:");
    fnv1a_update(&mut hash, &status);

    let unstaged = git_out(&["diff", "--no-ext-diff", "--binary"]);
    fnv1a_update(&mut hash, b"\0unstaged:");
    fnv1a_update(&mut hash, &unstaged);

    let staged = git_out(&["diff", "--cached", "--no-ext-diff", "--binary"]);
    fnv1a_update(&mut hash, b"\0staged:");
    fnv1a_update(&mut hash, &staged);

    let untracked = git_out(&["ls-files", "--others", "--exclude-standard", "-z"]);
    fnv1a_update(&mut hash, b"\0untracked:");
    let mut buf = [0u8; 16 * 1024];
    for rel in untracked.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        fnv1a_update(&mut hash, rel);
        fnv1a_update(&mut hash, b"=");
        if let Ok(rel_str) = std::str::from_utf8(rel) {
            let full_path = summary.path.join(rel_str);
            if let Ok(meta) = std::fs::symlink_metadata(&full_path) {
                if meta.file_type().is_symlink() {
                    fnv1a_update(&mut hash, b"symlink:");
                    if let Ok(target) = std::fs::read_link(&full_path) {
                        fnv1a_update(&mut hash, target.as_os_str().as_encoded_bytes());
                    }
                } else if meta.is_file() {
                    fnv1a_update(&mut hash, b"file:");
                    if let Ok(mut file) = std::fs::File::open(&full_path) {
                        use std::io::Read as _;
                        while let Ok(n) = file.read(&mut buf) {
                            if n == 0 {
                                break;
                            }
                            fnv1a_update(&mut hash, &buf[..n]);
                        }
                    }
                }
            }
        }
        fnv1a_update(&mut hash, b"\0");
    }

    format!("{member_id}:{hash:016x}")
}

/// Resolves the current merge-target commit for checking whether isolated member worktrees
/// still have unmerged commits, falling back to the run's starting commit when unavailable.
fn resolve_merge_target_ref(
    project_workdir: Option<&str>,
    fallback_base_commit: Option<&str>,
) -> Option<String> {
    if let Some(workdir) = project_workdir {
        let project_path = std::path::PathBuf::from(workdir);
        let target_dir = same_core::list_worktrees(&project_path)
            .ok()
            .and_then(|wts| wts.into_iter().find(|w| w.is_main))
            .map(|w| w.path)
            .unwrap_or(project_path);
        if let Some(head) = same_core::current_head_commit(&target_dir) {
            return Some(head);
        }
    }
    fallback_base_commit
        .filter(|b| !b.trim().is_empty())
        .map(str::to_string)
}

/// Right-hand pane tab of the Quest Board.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BoardRightTab {
    /// Selected task inspector (details, actions, member instruction).
    Inspector,
    /// Party Leader side chat (+ open questions).
    Leader,
}

/// Kanban card density.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CardDensity {
    /// 3-row card: ID + status dot + warning / title (max 2 lines) / @assignee · artifacts · attempts.
    Standard,
    /// Single-row card.
    Compact,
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

/// Snapshot of the Leader side-chat feed window used to keep `gpui::ListState`
/// item measurements synchronized even when the 60-message cap rolls over.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct LeaderFeedSync {
    pub session_id: Option<String>,
    pub item_count: usize,
    pub first_msg_id: Option<String>,
    pub last_msg_id: Option<String>,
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
    /// Previous plan revision of the selected Quest (diff baseline for plan review).
    pub previous_plan: Option<QuestPlan>,
    /// Latest approved plan revision below the latest one (permission-widening baseline).
    pub approved_plan: Option<QuestPlan>,
    /// Plan review: show items unchanged since the previous revision.
    pub plan_review_show_unchanged: bool,
    /// The selected Quest's Party Leader session (may belong to another project than the
    /// sidebar's, so it is cached here instead of looked up in `SameAppView::sessions`).
    pub leader_session: Option<same_core::Session>,
    /// Virtualized, tail-following feed of the side chat (same renderer as the full chat).
    pub leader_feed: gpui::ListState,
    /// Snapshot of the feed window (`session_id`, `item_count`, boundary message IDs) last synced.
    pub leader_feed_synced: std::cell::RefCell<LeaderFeedSync>,

    // 3-pane & view toggles
    /// Right pane (Inspector / Leader) visible. Its width survives collapse.
    pub right_pane_open: bool,
    pub right_tab: BoardRightTab,
    pub right_pane_width: f32,
    /// Drag-resizing the right pane: `Some((start mouse x, start width))`.
    pub right_pane_drag: Option<(f32, f32)>,
    pub card_density: CardDensity,
    /// Party & Quota: provider quota / token stats section expanded.
    pub quota_section_open: bool,
    /// Timeline: attempt id focused from the Gantt band (highlighted in the event list).
    pub timeline_focus_attempt: Option<String>,
    pub timeline_scroll: gpui::ScrollHandle,
    /// Permission request expanded from the needs-action strip into its full card.
    pub inbox_expanded_permission: Option<String>,
    pub leader_chat_input: Entity<TextareaState>,
    pub leader_prompt_empty: bool,
    pub party_compact_mode: bool,

    // Live intervention & lifecycle UI state
    pub answering_question_id: Option<String>,
    pub question_answer_input: Entity<InputState>,
    /// Member instruction composer in the Inspector tab: `Some(Some(member_id))` = open.
    /// (Leader instructions are sent from the Leader tab composer.)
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
    _subscriptions: Vec<gpui::Subscription>,
}

impl QuestBoardUiState {
    pub(super) fn new(
        submit_key: same_core::SubmitKey,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    ) -> Self {
        // Localized placeholders are applied in `SameAppView::apply_placeholders`.
        let question_answer_input = cx.new(|cx| InputState::new(window, cx));
        let instruction_input = cx.new(|cx| InputState::new(window, cx));
        let member_model_input = cx.new(|cx| InputState::new(window, cx));
        let clear_summary_input = cx.new(|cx| InputState::new(window, cx));
        let inherit_title_input = cx.new(|cx| InputState::new(window, cx));
        let inherit_request_input = cx.new(|cx| InputState::new(window, cx));
        let leader_chat_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .submit_on_enter(submit_key == same_core::SubmitKey::Enter)
        });
        let leader_feed = gpui::ListState::new(0, gpui::ListAlignment::Top, px(600.0));
        leader_feed.set_follow_mode(gpui::FollowMode::Tail);
        let _subscriptions = vec![
            cx.subscribe_in(
                &question_answer_input,
                window,
                |this, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. }) {
                        this.submit_board_question_answer(cx);
                    }
                },
            ),
            cx.subscribe_in(
                &leader_chat_input,
                window,
                SameAppView::on_board_leader_input_event,
            ),
        ];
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
            previous_plan: None,
            approved_plan: None,
            plan_review_show_unchanged: false,
            leader_session: None,
            leader_feed,
            leader_feed_synced: std::cell::RefCell::new(LeaderFeedSync::default()),
            right_pane_open: true,
            right_tab: BoardRightTab::Leader,
            right_pane_width: RIGHT_PANE_DEFAULT_WIDTH,
            right_pane_drag: None,
            card_density: CardDensity::Standard,
            quota_section_open: false,
            timeline_focus_attempt: None,
            timeline_scroll: gpui::ScrollHandle::new(),
            inbox_expanded_permission: None,
            leader_chat_input,
            leader_prompt_empty: true,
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
            _subscriptions,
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
        self.leader_session = None;
        self.previous_plan = None;
        self.approved_plan = None;
        self.selected_task_id = None;
        self.timeline_focus_attempt = None;
        self.inbox_expanded_permission = None;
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
        if self.inbox_expanded_permission.take().is_some() {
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
            Self::Pending => t(lang, "待機", "Pending"),
            Self::Working => t(lang, "作業中", "Working"),
            Self::Blocked => t(lang, "要確認", "Blocked"),
            Self::Done => t(lang, "完了", "Done"),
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
    /// Set for `Attempt` entries (links the Gantt band to the event list).
    attempt_id: Option<String>,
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
    attempt_id: String,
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

/// Max stored Leader messages shown in the Board side chat.
const LEADER_PANE_MESSAGE_LIMIT: usize = 60;
/// Fixed heights of the two Quest Board header rows.
const BOARD_HEADER_ROW1_HEIGHT: f32 = 32.0;
const BOARD_HEADER_ROW2_HEIGHT: f32 = 28.0;

/// Breadcrumb stage (目的整理 → 編成 → 実行 → 報告) of a Quest status.
fn quest_stage_index(status: QuestStatus) -> usize {
    match status {
        QuestStatus::Clarifying => 0,
        QuestStatus::Planning | QuestStatus::AwaitingApproval | QuestStatus::Approved => 1,
        QuestStatus::Running | QuestStatus::Paused | QuestStatus::Active => 2,
        QuestStatus::AwaitingCompletion | QuestStatus::Completed | QuestStatus::Archived => 3,
    }
}

fn clamp_right_pane_width(w: f32) -> f32 {
    w.clamp(RIGHT_PANE_MIN_WIDTH, RIGHT_PANE_MAX_WIDTH)
}

/// Fixed height of the Timeline Gantt band (top pane).
const TIMELINE_GANTT_HEIGHT: f32 = 184.0;

/// Index of `attempt_id`'s event in the event list as filtered by `filter`, plus whether
/// the filter must be reset to "All" for it to be visible.
fn timeline_scroll_target(
    entries: &[TimelineEntry],
    filter: Option<TimelineCategory>,
    attempt_id: &str,
) -> Option<(usize, bool)> {
    let pos_in = |f: Option<TimelineCategory>| {
        entries
            .iter()
            .filter(|e| f.is_none_or(|c| e.category == c))
            .position(|e| e.attempt_id.as_deref() == Some(attempt_id))
    };
    pos_in(filter)
        .map(|ix| (ix, false))
        .or_else(|| pos_in(None).map(|ix| (ix, true)))
}

/// Minimum Kanban column width (columns flex to fill the rest).
const KANBAN_COLUMN_MIN_WIDTH: f32 = 200.0;

/// `(text, is_error)` for a card's warning icon tooltip: error > quota > blocker.
fn kanban_card_warning(task: &BoardTaskItem, lang: Language) -> Option<(String, bool)> {
    if let Some(err) = task.error.as_ref().filter(|e| !e.trim().is_empty()) {
        return Some((err.clone(), true));
    }
    if task.failure_kind == Some(TaskFailureKind::QuotaExhausted) {
        return Some((
            t(lang, "利用枠超過で停止しました", "Stopped: quota exhausted").to_string(),
            true,
        ));
    }
    task.blocker_reason
        .as_ref()
        .filter(|r| !r.trim().is_empty())
        .map(|r| (r.clone(), false))
}

/// Default / min / max width of the Board right pane (Inspector / Leader).
const RIGHT_PANE_DEFAULT_WIDTH: f32 = 360.0;
const RIGHT_PANE_MIN_WIDTH: f32 = 280.0;
const RIGHT_PANE_MAX_WIDTH: f32 = 720.0;

fn is_member_proposal_plan(plan: &QuestPlan) -> bool {
    plan.summary.starts_with("[Member Proposal]")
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
        input.criteria_verified = checked_items;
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
            .filter(|&(i, _)| {
                draft
                    .selected_artifact_flags
                    .get(i)
                    .copied()
                    .unwrap_or(true)
            })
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
            .filter(|&(i, _)| {
                draft
                    .selected_decision_flags
                    .get(i)
                    .copied()
                    .unwrap_or(true)
            })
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
    if selected_unresolved_items
        .as_ref()
        .is_some_and(Vec::is_empty)
    {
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
        attempt_id: None,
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
            attempt_id: None,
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
                attempt_id: None,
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
            attempt_id: None,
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
            attempt_id: None,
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
                attempt_id: None,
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
            attempt_id: Some(att.id.clone()),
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
            attempt_id: None,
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
            attempt_id: None,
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
                .clamp(0.03, (1.0 - start_ratio as f64).max(0.03))
                as f32;
            let task_label = task_by_id
                .get(att.task_id.as_str())
                .map(|t| format!("[{}] {}", t.planned_task_id, t.title))
                .unwrap_or_else(|| att.task_id.clone());
            let member_label = member_by_id
                .get(att.party_member_id.as_str())
                .map(|m| m.name.clone())
                .unwrap_or_else(|| att.party_member_id.clone());
            AttemptSpan {
                attempt_id: att.id.clone(),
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
        let member = member_by_id
            .get(task.assigned_party_member_id.as_str())
            .copied();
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

/// The projects the Quest Board's project bar offers, or none to hide it.
/// "No project" is offered only while viewed or when it has Quests, and the
/// bar only appears when there is more than one project to choose from.
fn quest_board_bar_projects<'a>(
    projects: &'a [same_core::Project],
    viewing_project_id: Option<&str>,
    scratch_has_quests: bool,
) -> Vec<&'a same_core::Project> {
    let offered: Vec<&same_core::Project> = projects
        .iter()
        .filter(|p| !p.scratch || scratch_has_quests || viewing_project_id == Some(p.id.as_str()))
        .collect();
    if offered.len() > 1 {
        offered
    } else {
        Vec::new()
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
            .or_else(|| self.default_project_id())
    }

    pub(super) fn open_quest_board(
        &mut self,
        quest_id: Option<String>,
        tab: Option<QuestBoardTab>,
    ) {
        if !self.is_quest_enabled() {
            return;
        }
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
                !lc.is_empty() && verified_lower.contains(&lc)
            })
            .collect();

        let extract_memory = self.is_project_memory_enabled(&quest.project_id);
        let (cached_worktree_warnings, cached_unmerged_worktrees, cached_dirty_worktrees) =
            self.inspect_clear_worktree_snapshot(&quest);
        self.quest_board_ui.clear_draft = Some(QuestClearDraft {
            quest_id: quest.id.clone(),
            criteria_checked,
            extract_memory,
            acknowledged_blockers: None,
            cached_worktree_warnings,
            cached_unmerged_worktrees,
            cached_dirty_worktrees,
        });
        self.quest_board_ui.clear_summary_input.update(cx, |s, cx| {
            s.set_value(initial_summary, window, cx);
        });
        self.quest_board_ui.overlay = QuestBoardOverlay::ClearConfirmation;
        cx.notify();
    }

    /// Refreshes the cached Quest Clear worktree snapshot when an in-app merge or removal
    /// changes worktree state while the confirmation overlay is open.
    pub(super) fn refresh_clear_worktree_snapshot(&mut self) {
        if !matches!(
            self.quest_board_ui.overlay,
            QuestBoardOverlay::ClearConfirmation
        ) {
            return;
        }
        let Some(quest_id) = self
            .quest_board_ui
            .clear_draft
            .as_ref()
            .map(|d| d.quest_id.clone())
        else {
            return;
        };
        let Some(quest) = self
            .quest_board_ui
            .quests
            .iter()
            .find(|q| q.id == quest_id)
            .cloned()
        else {
            return;
        };
        let (w, u, d) = self.inspect_clear_worktree_snapshot(&quest);
        if let Some(draft) = self.quest_board_ui.clear_draft.as_mut() {
            if draft.quest_id == quest.id {
                draft.cached_worktree_warnings = w;
                draft.cached_unmerged_worktrees = u;
                draft.cached_dirty_worktrees = d;
                draft.acknowledged_blockers = None;
            }
        }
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
        // Two-step gate: re-inspect worktrees live and verify blockers match acknowledgement.
        let (wt_warnings, wt_unmerged, wt_dirty) = self.inspect_clear_worktree_snapshot(&quest);
        let precheck = ClearPrecheck {
            unmerged_worktrees: wt_unmerged.clone(),
            dirty_worktrees: wt_dirty.clone(),
            ..self.clear_precheck_without_worktrees(&quest, &draft.criteria_checked)
        };
        if !clear_confirm_allowed(&precheck, draft.acknowledged_blockers.as_ref()) {
            if let Some(d) = self.quest_board_ui.clear_draft.as_mut() {
                d.acknowledged_blockers = None;
                d.cached_worktree_warnings = wt_warnings;
                d.cached_unmerged_worktrees = wt_unmerged;
                d.cached_dirty_worktrees = wt_dirty;
            }
            cx.notify();
            return;
        }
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
                self.quest_board_ui.inherit_title_input.update(cx, |s, cx| {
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
    pub(super) fn submit_inherited_quest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                    self.quest_ui.inbox_open = true;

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
        self.refresh_quest_board_state_inner();
        self.refresh_board_quest_digest();
        self.refresh_clear_worktree_snapshot();
    }

    fn refresh_quest_board_state_inner(&mut self) {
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
            self.quest_board_ui.selected_quest_id =
                self.quest_board_ui.quests.first().map(|q| q.id.clone());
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
        let (previous_plan, approved_plan) = match latest_plan.as_ref() {
            Some(plan) if plan.revision > 1 => {
                let history = self
                    .storage
                    .list_quest_plans(&qid, &pid)
                    .unwrap_or_default();
                super::plan_review::pick_plan_baselines(&history, plan.revision)
            }
            _ => (None, None),
        };
        self.quest_board_ui.previous_plan = previous_plan;
        self.quest_board_ui.approved_plan = approved_plan;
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
        let latest_run = self.storage.get_latest_quest_run(&qid, &pid).ok().flatten();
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

        let leader_sid = self
            .quest_board_ui
            .quests
            .iter()
            .find(|q| q.id == qid)
            .and_then(|q| q.leader_session_id.clone());
        let leader_messages = leader_sid
            .as_deref()
            .and_then(|lsid| self.storage.list_messages(lsid).ok())
            .map(|mut msgs| {
                if msgs.len() > LEADER_PANE_MESSAGE_LIMIT {
                    msgs.drain(0..msgs.len() - LEADER_PANE_MESSAGE_LIMIT);
                }
                msgs
            })
            .unwrap_or_default();
        let leader_session = leader_sid.as_deref().and_then(|lsid| {
            self.sessions
                .iter()
                .find(|s| s.id == lsid)
                .cloned()
                .or_else(|| self.storage.get_session(lsid).ok().flatten())
        });
        self.quest_board_ui.leader_session = leader_session;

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

    pub(super) fn open_quest_session_from_board(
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

        let target_sid = session_id
            .filter(|sid| self.sessions.iter().any(|s| &s.id == sid))
            .or_else(|| {
                self.sessions
                    .iter()
                    .find(|s| s.quest_id.as_deref() == Some(quest_id))
                    .map(|s| s.id.clone())
            });
        if let Some(sid) = target_sid {
            self.select_session(sid, window, cx);
        } else {
            self.refresh_active_quest_state_for_selection();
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
            let run_can_retry =
                matches!(run.status, QuestRunStatus::Running | QuestRunStatus::Paused);
            let run_can_cancel_task = matches!(
                run.status,
                QuestRunStatus::Running | QuestRunStatus::Pausing | QuestRunStatus::Paused
            );
            let run_is_running = run.status == QuestRunStatus::Running;
            let tasks = &self.quest_board_ui.run_tasks;

            tasks
                .iter()
                .map(|t| {
                    let member = member_by_id
                        .get(t.assigned_party_member_id.as_str())
                        .copied();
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
        // Built once per frame and shared by the main area and the right-pane Inspector.
        let board_tasks = if selected_quest.is_some() {
            self.build_board_tasks()
        } else {
            Vec::new()
        };

        let left_rail =
            self.render_quest_board_rail(viewing_project_id.as_deref(), &theme, lang, cx);

        let main_or_empty = |this: &Self, cx: &mut Context<Self>| -> AnyElement {
            match selected_quest.as_ref() {
                Some(quest) => this
                    .render_quest_board_main(quest, &board_tasks, &theme, lang, cx)
                    .into_any_element(),
                None => this
                    .render_quest_board_empty(&theme, lang, cx)
                    .into_any_element(),
            }
        };

        let main_area: AnyElement = match self.quest_board_ui.overlay {
            QuestBoardOverlay::ClearConfirmation => match (
                selected_quest.as_ref(),
                self.quest_board_ui.clear_draft.as_ref(),
            ) {
                (Some(quest), Some(draft)) if draft.quest_id == quest.id => self
                    .render_quest_clear_overlay(quest, draft, &theme, lang, cx)
                    .into_any_element(),
                _ => main_or_empty(self, cx),
            },
            QuestBoardOverlay::InheritQuest => match self.quest_board_ui.inherit_draft.as_ref() {
                Some(draft) => self
                    .render_quest_inherit_overlay(draft, &theme, lang, cx)
                    .into_any_element(),
                None => main_or_empty(self, cx),
            },
            QuestBoardOverlay::PlanReview => {
                let pending = selected_quest.as_ref().zip(
                    self.quest_board_ui
                        .latest_plan
                        .as_ref()
                        .filter(|p| p.status == QuestPlanStatus::Proposed),
                );
                if let Some((quest, plan)) = pending {
                    let any_running = self.quest_has_running_session(&quest.id);
                    self.render_plan_review_overlay(quest, plan, any_running, &theme, lang, cx)
                } else {
                    main_or_empty(self, cx)
                }
            }
            QuestBoardOverlay::None => main_or_empty(self, cx),
        };

        let right_pane: Option<AnyElement> = if self.quest_board_ui.overlay
            == QuestBoardOverlay::None
            && self.quest_board_ui.right_pane_open
        {
            selected_quest.as_ref().map(|q| {
                self.render_board_right_pane(q, &board_tasks, &theme, lang, cx)
                    .into_any_element()
            })
        } else {
            None
        };

        let dragging = self.quest_board_ui.right_pane_drag.is_some();
        div()
            .id("qb-root")
            .relative()
            .h_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(theme.background)
            .when(dragging, |el| {
                el.cursor_col_resize()
                    .on_mouse_move(cx.listener(|this, ev: &gpui::MouseMoveEvent, _, cx| {
                        if let Some((start_x, start_w)) = this.quest_board_ui.right_pane_drag {
                            let x = f32::from(ev.position.x);
                            this.quest_board_ui.right_pane_width =
                                clamp_right_pane_width(start_w + (start_x - x));
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.quest_board_ui.right_pane_drag = None;
                            cx.notify();
                        }),
                    )
                    .on_mouse_up_out(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.quest_board_ui.right_pane_drag = None;
                            cx.notify();
                        }),
                    )
            })
            .child(left_rail)
            .child(main_area)
            .when_some(right_pane, |el, pane| el.child(pane))
    }

    /// `(width, as_overlay)` of the right pane for the current window (see
    /// [`super::responsive::right_pane_layout`]).
    pub(super) fn board_right_pane_layout(&self) -> (f32, bool) {
        super::responsive::right_pane_layout(
            self.quest_board_ui.right_pane_width,
            RIGHT_PANE_MIN_WIDTH,
            self.viewport_width,
            self.board_rail_width(),
        )
    }

    /// Selects a task card / DAG node (toggles off when already selected). Selecting opens
    /// the right pane on its "詳細 / Details" tab.
    pub(super) fn select_board_task(&mut self, planned_id: &str) {
        let ui = &mut self.quest_board_ui;
        if ui.selected_task_id.as_deref() == Some(planned_id) {
            ui.selected_task_id = None;
        } else {
            ui.selected_task_id = Some(planned_id.to_string());
            ui.right_tab = BoardRightTab::Inspector;
            ui.right_pane_open = true;
        }
    }

    /// Opens the Leader tab and focuses its composer (Leader instructions).
    pub(super) fn focus_board_leader_composer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.quest_board_ui.right_pane_open = true;
        self.quest_board_ui.right_tab = BoardRightTab::Leader;
        self.quest_board_ui
            .leader_chat_input
            .update(cx, |s, cx| s.focus(window, cx));
    }

    /// Opens the member instruction composer in the Inspector tab (task optional).
    pub(super) fn open_board_member_instruction(
        &mut self,
        member_id: String,
        task_runtime_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ui = &mut self.quest_board_ui;
        ui.instruction_target = Some(Some(member_id));
        ui.instruction_task_id = task_runtime_id;
        ui.right_pane_open = true;
        ui.right_tab = BoardRightTab::Inspector;
        ui.instruction_input.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
    }

    /// Right pane: `[詳細 (Inspector)] [Leader]` tabs, collapsible, drag-resizable (the
    /// width is kept while collapsed).
    fn render_board_right_pane(
        &self,
        quest: &Quest,
        board_tasks: &[BoardTaskItem],
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let tab = self.quest_board_ui.right_tab;
        let open_questions = self
            .quest_board_ui
            .questions
            .iter()
            .filter(|q| q.status == QuestQuestionStatus::Open)
            .count();
        let leader_running = quest
            .leader_session_id
            .as_deref()
            .is_some_and(|sid| self.is_session_running(sid));
        let tab_button = |id: &'static str, this_tab: BoardRightTab, label: String| {
            let active = tab == this_tab;
            div()
                .border_b_2()
                .border_color(if active {
                    Hsla::from(accent_indicator())
                } else {
                    gpui::transparent_black()
                })
                .child(
                    Button::new(id)
                        .xsmall()
                        .ghost()
                        .when(active, |b| {
                            b.text_color(accent_text())
                                .font_weight(FontWeight::SEMIBOLD)
                        })
                        .when(!active, |b| b.text_color(theme.muted_foreground))
                        .label(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.quest_board_ui.right_tab = this_tab;
                            cx.notify();
                        })),
                )
        };
        let leader_label = {
            let mut l = "Leader".to_string();
            if leader_running {
                l.push_str(" •");
            }
            if open_questions > 0 {
                l.push_str(&format!(" ({open_questions})"));
            }
            l
        };

        let q_pid_full = quest.project_id.clone();
        let q_id_full = quest.id.clone();
        let q_sid_full = quest.leader_session_id.clone();
        let header = div()
            .h_flex()
            .flex_shrink_0()
            .items_end()
            .justify_between()
            .gap_1()
            .px_2()
            .h(px(super::quest::QUEST_STRIP_HEIGHT))
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .h_flex()
                    .items_end()
                    .gap_1()
                    .child(tab_button(
                        "qb-right-tab-inspector",
                        BoardRightTab::Inspector,
                        t(lang, "詳細", "Details").to_string(),
                    ))
                    .child(tab_button(
                        "qb-right-tab-leader",
                        BoardRightTab::Leader,
                        leader_label,
                    )),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .self_center()
                    .gap_0p5()
                    .when(tab == BoardRightTab::Leader, |el| {
                        el.child(
                            Button::new("qb-leader-pane-full-chat")
                                .xsmall()
                                .ghost()
                                .icon(IconName::ExternalLink)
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
                    })
                    .child(
                        Button::new("qb-right-pane-collapse")
                            .xsmall()
                            .ghost()
                            .icon(IconName::PanelRightClose)
                            .tooltip(t(lang, "右ペインを折りたたむ", "Collapse right pane"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.quest_board_ui.right_pane_open = false;
                                cx.notify();
                            })),
                    ),
            );

        let body: AnyElement = match tab {
            BoardRightTab::Inspector => self
                .render_board_inspector_tab(quest, board_tasks, theme, lang, cx)
                .into_any_element(),
            BoardRightTab::Leader => self
                .render_board_leader_tab(quest, theme, lang, cx)
                .into_any_element(),
        };

        let (width, overlay) = self.board_right_pane_layout();
        let resize_handle = div()
            .id("qb-right-pane-resize")
            .absolute()
            .left(px(-3.0))
            .top_0()
            .bottom_0()
            .w(px(6.0))
            .cursor_col_resize()
            .hover(|s| s.bg(accent().opacity(0.35)))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                    this.quest_board_ui.right_pane_drag = Some((
                        f32::from(ev.position.x),
                        this.quest_board_ui.right_pane_width,
                    ));
                    cx.stop_propagation();
                    cx.notify();
                }),
            );

        div()
            .relative()
            .v_flex()
            .w(px(width))
            .flex_shrink_0()
            .h_full()
            .bg(theme.background)
            .border_l_1()
            .border_color(theme.border)
            // Too narrow to dock beside the body: float over it as a drawer.
            .when(overlay, |el| {
                el.absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .occlude()
                    .shadow_lg()
            })
            .child(header)
            .child(body)
            .child(resize_handle)
    }

    /// "詳細" tab: member instruction composer (when open) + the selected task inspector.
    fn render_board_inspector_tab(
        &self,
        quest: &Quest,
        board_tasks: &[BoardTaskItem],
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let run = self.quest_board_ui.latest_run.as_ref();
        let selected = self
            .quest_board_ui
            .selected_task_id
            .as_deref()
            .and_then(|pid| board_tasks.iter().find(|t| t.planned_id == pid));
        let composer = self.render_board_instruction_composer(quest, run, theme, lang, cx);
        div()
            .id("qb-inspector-scroll")
            .v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .p_3()
            .overflow_y_scroll()
            .when_some(composer, |el, c| el.child(c))
            .when_some(selected, |el, task| {
                el.child(self.render_selected_task_inspector(quest, task, theme, lang, cx))
            })
            .when(selected.is_none(), |el| {
                el.child(
                    div()
                        .p_3()
                        .rounded(px(8.0))
                        .bg(theme.sidebar)
                        .border_1()
                        .border_color(theme.border)
                        .text_caption(theme.muted_foreground)
                        .child(t(
                            lang,
                            "カンバンのカードや DAG のノードを選ぶと、ここに詳細と操作（再試行・中止・指示など）が表示されます。",
                            "Select a Kanban card or DAG node to see its details and actions (retry, cancel, instruct…) here.",
                        )),
                )
            })
    }

    /// "Leader" tab: open Leader questions (answerable here) + the Party Leader side chat.
    fn render_board_leader_tab(
        &self,
        quest: &Quest,
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let leader_sid = quest.leader_session_id.clone();
        let leader_session = self
            .quest_board_ui
            .leader_session
            .as_ref()
            .filter(|s| Some(&s.id) == leader_sid.as_ref())
            .map(|cached| {
                // Prefer the live in-memory copy (status / model changes).
                self.sessions
                    .iter()
                    .find(|s| s.id == cached.id)
                    .cloned()
                    .unwrap_or_else(|| cached.clone())
            });
        let leader_running = leader_sid
            .as_deref()
            .is_some_and(|sid| self.is_session_running(sid));

        let open_questions: Vec<&QuestQuestion> = self
            .quest_board_ui
            .questions
            .iter()
            .filter(|q| q.status == QuestQuestionStatus::Open)
            .collect();
        let questions = (!open_questions.is_empty()).then(|| {
            let mut card = div()
                .id("qb-leader-questions")
                .v_flex()
                .flex_shrink_0()
                .max_h(px(260.0))
                .overflow_y_scroll()
                .gap_1p5()
                .px_3()
                .py_2()
                .bg(status_surface(status_amber()))
                .border_b_1()
                .border_color(status_border(status_amber()))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.foreground)
                        .child(icon_label(
                            LucideIcon::CircleQuestionMark,
                            format!(
                                "{} ({})",
                                t(lang, "未回答の確認事項", "Open Questions"),
                                open_questions.len()
                            ),
                        )),
                );
            for (idx, q) in open_questions.iter().enumerate() {
                let is_answering =
                    self.quest_board_ui.answering_question_id.as_deref() == Some(q.id.as_str());
                card = card.child(self.render_question_row(
                    "qb-q",
                    idx,
                    q,
                    is_answering,
                    &self.quest_board_ui.question_answer_input,
                    true,
                    cx,
                ));
            }
            card
        });

        let pane = div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .when_some(questions, |el, q| el.child(q));

        let Some(session) = leader_session else {
            return pane.child(div().p_3().child(board_empty_card(
                t(lang, "Party Leader 未割り当て", "No Party Leader"),
                t(
                    lang,
                    "このクエストには Party Leader セッションがまだありません。",
                    "This Quest has no Party Leader session yet.",
                ),
                theme,
            )));
        };

        // Feed: stored messages + one trailing item (live reply, cards).
        let item_count = self.quest_board_ui.leader_messages.len() + 1;
        let first_msg_id = self
            .quest_board_ui
            .leader_messages
            .first()
            .map(|m| m.id.clone());
        let last_msg_id = self
            .quest_board_ui
            .leader_messages
            .last()
            .map(|m| m.id.clone());
        {
            let mut synced = self.quest_board_ui.leader_feed_synced.borrow_mut();
            let feed = &self.quest_board_ui.leader_feed;
            if synced.session_id.as_deref() != Some(session.id.as_str()) {
                feed.reset(item_count);
                feed.set_follow_mode(gpui::FollowMode::Tail);
            } else if synced.item_count != item_count {
                let old = synced.item_count;
                if item_count > old && old > 0 && synced.first_msg_id == first_msg_id {
                    // New messages replace the old tail item and append.
                    feed.splice(old - 1..old, item_count - old + 1);
                } else {
                    feed.reset(item_count);
                }
            } else if synced.first_msg_id != first_msg_id || synced.last_msg_id != last_msg_id {
                // Retained history rolled over at the 60-message cap or was replaced:
                // indices shifted, so remeasure all rows instead of only the live tail.
                feed.remeasure_items(0..item_count);
            } else {
                // The live reply grows in place.
                feed.remeasure_items(item_count - 1..item_count);
            }
            *synced = LeaderFeedSync {
                session_id: Some(session.id.clone()),
                item_count,
                first_msg_id,
                last_msg_id,
            };
        }

        let empty_hint = self.quest_board_ui.leader_messages.is_empty()
            && !self.live_drafts.contains_key(&session.id);
        let feed = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .when(empty_hint, |el| {
                el.child(
                    div().p_3().child(
                        div()
                            .p_3()
                            .rounded(px(8.0))
                            .bg(theme.sidebar)
                            .border_1()
                            .border_color(theme.border)
                            .text_caption(theme.muted_foreground)
                            .child(t(
                                lang,
                                "Party Leader との対話履歴がここに表示されます。下の入力欄から追加指示や方針を送れます。",
                                "Party Leader conversation appears here. Send instructions or guidance below.",
                            )),
                    ),
                )
            })
            .when(!empty_hint, |el| {
                let sid = session.id.clone();
                el.child(
                    gpui::list(
                        self.quest_board_ui.leader_feed.clone(),
                        cx.processor(move |this, ix: usize, _window, cx| {
                            this.render_leader_feed_item(ix, &sid, cx)
                        }),
                    )
                    .size_full(),
                )
                .child(
                    div().absolute().inset_0().child(
                        gpui_component::scroll::Scrollbar::new(&self.quest_board_ui.leader_feed)
                            .id("qb-leader-feed-scrollbar")
                            .axis(gpui_component::scroll::ScrollbarAxis::Vertical)
                            .viewport_from_layout(),
                    ),
                )
            });

        let target = super::chat_ui::ComposerTarget::BoardLeader {
            quest_id: quest.id.clone(),
        };
        let bar = self.render_composer_bar(&session, leader_running, target, cx);
        let composer = div().flex_shrink_0().px_2p5().pt_1().pb_2p5().child(
            self.render_composer_card(
                "qb-leader-composer-card",
                super::chat_ui::ChatDensity::Compact,
                None,
                Textarea::new(&self.quest_board_ui.leader_chat_input)
                    .appearance(false)
                    .into_any_element(),
                bar,
                cx,
            ),
        );

        pane.child(feed).child(composer)
    }

    /// One item of the side chat feed: a stored Leader message, or (last) the trailing
    /// live reply / permission / question cards — the same renderers as the full chat.
    fn render_leader_feed_item(
        &mut self,
        ix: usize,
        leader_sid: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let wrap = |ix: usize, el: AnyElement| {
            div()
                .w_full()
                .px_3()
                .when(ix == 0, |d| d.pt_3())
                .pb_2p5()
                .child(el)
                .into_any_element()
        };
        let compact = super::chat_ui::ChatDensity::Compact;
        if let Some(msg) = self.quest_board_ui.leader_messages.get(ix).cloned() {
            let el = self.render_message(ix, &msg, None, None, compact, cx);
            return wrap(ix, el);
        }
        let Some(session) = self
            .quest_board_ui
            .leader_session
            .as_ref()
            .filter(|s| s.id == leader_sid)
            .map(|cached| {
                self.sessions
                    .iter()
                    .find(|s| s.id == cached.id)
                    .cloned()
                    .unwrap_or_else(|| cached.clone())
            })
        else {
            return div().into_any_element();
        };
        let last = self.quest_board_ui.leader_messages.last().cloned();
        let tail = self
            .render_chat_tail(ix, &session, last.as_ref(), compact, cx)
            .into_any_element();
        wrap(ix, tail)
    }

    pub(super) fn remeasure_leader_feed_item(&self, ix: usize) {
        let feed = &self.quest_board_ui.leader_feed;
        if ix < feed.item_count() {
            feed.remeasure_items(ix..ix + 1);
        }
    }

    /// Enter / Ctrl+Enter in the side chat follows the same submit-key setting as the
    /// full chat prompt.
    pub(super) fn on_board_leader_input_event(
        &mut self,
        state: &Entity<TextareaState>,
        ev: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            InputEvent::PressEnter { shift, .. } => {
                let send = match self.config.submit_key {
                    same_core::SubmitKey::Enter => !*shift,
                    same_core::SubmitKey::ModEnter => window.modifiers().secondary(cx),
                };
                if send {
                    if let Some(qid) = self.quest_board_ui.selected_quest_id.clone() {
                        self.send_board_leader_chat(&qid, window, cx);
                    }
                    cx.notify();
                }
            }
            InputEvent::Change => {
                let empty = state.read(cx).value().trim().is_empty();
                if empty != self.quest_board_ui.leader_prompt_empty {
                    self.quest_board_ui.leader_prompt_empty = empty;
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    /// Sends the side chat text to the Quest's Party Leader as an additional instruction
    /// (sanitised and queued while the Leader is busy); falls back to the full chat.
    pub(super) fn send_board_leader_chat(
        &mut self,
        quest_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self
            .quest_board_ui
            .leader_chat_input
            .read(cx)
            .value()
            .to_string();
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let sent = self.send_additional_instruction_to_leader(quest_id, &trimmed, cx);
        if sent {
            self.quest_board_ui.leader_chat_input.update(cx, |inp, cx| {
                inp.set_value("", window, cx);
            });
            self.quest_board_ui.leader_prompt_empty = true;
            self.refresh_quest_board_state();
            cx.notify();
        } else if let Some(quest) = self
            .quest_board_ui
            .quests
            .iter()
            .find(|q| q.id == quest_id)
            .cloned()
        {
            // Fallback: jump to Leader chat with the session selected.
            self.open_quest_session_from_board(
                &quest.project_id,
                &quest.id,
                quest.leader_session_id.clone(),
                window,
                cx,
            );
        }
    }

    fn render_quest_board_rail(
        &self,
        viewing_project_id: Option<&str>,
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let expanded = self.board_rail_expanded();
        let digests = self.project_digests(viewing_project_id);
        let scratch_has_quests = self
            .projects
            .iter()
            .any(|p| p.scratch && self.quest_digests.values().any(|d| d.project_id == p.id));
        let bar_projects =
            quest_board_bar_projects(&self.projects, viewing_project_id, scratch_has_quests);
        let rows = self.render_grouped_quest_rows(
            super::nav::QuestRowSurface::BoardRail,
            &digests,
            self.quest_board_ui.selected_quest_id.as_deref(),
            !expanded,
            cx,
        );
        // Most recent regular (non-Quest) session of the selected project.
        let recent_session = self
            .sessions
            .iter()
            .find(|s| s.quest_id.is_none())
            .map(|s| (s.id.clone(), self.session_title(s)));

        let rail = div()
            .v_flex()
            .w(px(self.board_rail_width()))
            .h_full()
            .flex_shrink_0()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.border);

        if !expanded {
            return rail
                .items_center()
                .py_2()
                .gap_1()
                .child(self.rail_toggle_button("qb-rail-toggle", false, true, cx))
                .child(
                    Button::new("qb-rail-to-chat")
                        .xsmall()
                        .ghost()
                        .icon(IconName::ArrowLeft)
                        .tooltip(t(lang, "チャットへ (Esc)", "To chat (Esc)"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.close_quest_board(window, cx);
                            cx.notify();
                        })),
                )
                .when_some(recent_session, |el, (sid, title)| {
                    el.child(
                        Button::new("qb-rail-recent")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Bot)
                            .tooltip(SharedString::from(match lang {
                                Language::Ja => format!("直近のセッション: {title}"),
                                Language::En => format!("Recent session: {title}"),
                            }))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.close_quest_board(window, cx);
                                this.select_session(sid.clone(), window, cx);
                                cx.notify();
                            })),
                    )
                })
                .child(div().w(px(28.0)).h(px(1.0)).my_1().bg(theme.border))
                .child(
                    div()
                        .id("quest-board-rail-list")
                        .v_flex()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .items_center()
                        .gap_1()
                        .overflow_y_scroll()
                        .children(rows),
                );
        }

        let to_chat = Button::new("quest-board-back-to-chat")
            .ghost()
            .small()
            .flex_1()
            .min_w_0()
            .accessibility_label(t(lang, "チャットへ", "To chat"))
            .tooltip(t(
                lang,
                "ワークスペースに戻る (Esc)",
                "Back to workspace (Esc)",
            ))
            .child(
                div()
                    .h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(Icon::new(IconName::ArrowLeft).small())
                    .child(div().truncate().child(t(lang, "チャットへ", "To chat"))),
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.close_quest_board(window, cx);
                cx.notify();
            }));

        rail.p_3()
            .gap_2()
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_1()
                    .child(to_chat)
                    .child(self.rail_toggle_button("qb-rail-toggle", true, true, cx)),
            )
            .when_some(recent_session, |el, (sid, title)| {
                el.child(
                    div()
                        .id("qb-rail-recent")
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .hover(|s| s.bg(theme.list_hover).text_color(theme.foreground))
                        .child(Icon::new(IconName::Bot).xsmall())
                        .child(div().flex_1().min_w_0().truncate().child(title))
                        .tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(t(
                                lang,
                                "直近の通常セッションを開く",
                                "Open the most recent regular session",
                            ))
                            .build(window, cx)
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.close_quest_board(window, cx);
                            this.select_session(sid.clone(), window, cx);
                            cx.notify();
                        })),
                )
            })
            .child(div().h(px(1.0)).bg(theme.border))
            .when(!bar_projects.is_empty(), |el| {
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
                            bar_projects.iter().map(|proj| {
                                let is_active = viewing_project_id == Some(proj.id.as_str());
                                let pid = proj.id.clone();
                                Button::new(SharedString::from(format!("qb-proj-{}", proj.id)))
                                    .xsmall()
                                    .when(is_active, |b| b.primary())
                                    .when(!is_active, |b| b.ghost())
                                    .label(self.project_label(proj))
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
                    .px_1()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child(format!(
                        "{} ({})",
                        t(lang, "クエスト一覧", "QUESTS"),
                        digests.len()
                    )),
            )
            .child(
                div()
                    .id("quest-board-rail-list")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_0p5()
                    .overflow_y_scroll()
                    .when(digests.is_empty(), |el| {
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
                    .children(rows),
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
        board_tasks: &[BoardTaskItem],
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let dag_layers = compute_dag_layers(board_tasks);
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
        let total_tasks = board_tasks.len();
        let member_count = if !self.quest_board_ui.run_members.is_empty() {
            self.quest_board_ui.run_members.len()
        } else {
            self.quest_board_ui
                .latest_plan
                .as_ref()
                .map(|p| p.party_members.len())
                .unwrap_or(0)
        };
        let any_quest_session_running = self.quest_has_running_session(&quest.id);

        let header = self.render_board_header(
            quest,
            board_tasks,
            any_quest_session_running,
            theme,
            lang,
            cx,
        );
        let inbox_strip = self.render_board_inbox_strip(quest, run, any_quest_session_running, cx);

        // View tab bar
        let tab_bar = div()
            .h_flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .px_5()
            .pt_1()
            .bg(theme.background)
            .border_b_1()
            .border_color(theme.border)
            .children(QuestBoardTab::ALL.into_iter().map(|tab| {
                let active = self.quest_board_ui.active_tab == tab;
                let count_badge = match tab {
                    QuestBoardTab::Kanban => Some(total_tasks),
                    QuestBoardTab::Dag => None,
                    QuestBoardTab::Timeline => Some(timeline_entries.len()),
                    QuestBoardTab::Artifacts => Some(artifacts.len()),
                    QuestBoardTab::PartyQuota => Some(member_count),
                };
                let label = match count_badge {
                    Some(n) => format!("{} ({n})", tab.label(lang)),
                    None => tab.label(lang).to_string(),
                };
                // Underline style on a wrapper so the button's hover border cannot override it.
                div()
                    .border_b_2()
                    .border_color(if active {
                        Hsla::from(accent_indicator())
                    } else {
                        gpui::transparent_black()
                    })
                    .pb_0p5()
                    .child(
                        Button::new(SharedString::from(format!("qb-tab-{}", tab.id_suffix())))
                            .small()
                            .ghost()
                            .when(active, |b| {
                                b.text_color(accent_text())
                                    .font_weight(FontWeight::SEMIBOLD)
                            })
                            .when(!active, |b| b.text_color(theme.muted_foreground))
                            .label(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.quest_board_ui.active_tab = tab;
                                if tab == QuestBoardTab::PartyQuota {
                                    this.refresh_quotas(QUOTA_REFRESH_SOON, None);
                                    this.refresh_stats(QUOTA_REFRESH_SOON);
                                }
                                cx.notify();
                            })),
                    )
            }));

        let body: AnyElement = match self.quest_board_ui.active_tab {
            QuestBoardTab::Kanban => self
                .render_board_kanban(quest, board_tasks, theme, lang, cx)
                .into_any_element(),
            QuestBoardTab::Dag => self
                .render_board_dag(quest, &dag_layers, theme, lang, cx)
                .into_any_element(),
            QuestBoardTab::Timeline => self
                .render_board_timeline(quest, &timeline_entries, theme, lang, cx)
                .into_any_element(),
            QuestBoardTab::Artifacts => self
                .render_board_artifacts(quest, &artifacts, theme, lang, cx)
                .into_any_element(),
            QuestBoardTab::PartyQuota => self
                .render_board_party_quota(quest, board_tasks, theme, lang, cx)
                .into_any_element(),
        };

        let confirm_banner = self.render_quest_confirm_banner(&quest.id, cx);
        div()
            .v_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(theme.background)
            .child(header)
            .when_some(confirm_banner, |el, b| el.child(b))
            .when_some(inbox_strip, |el, b| el.child(b))
            .child(tab_bar)
            .child(body)
    }

    /// Fixed two-row header.
    /// Row 1: Quest name · status · lineage · breadcrumb stepper · refresh / right-pane toggle.
    /// Row 2: TASKS progress bar · stuck count · elapsed time · one primary button · ⋯.
    fn render_board_header(
        &self,
        quest: &Quest,
        board_tasks: &[BoardTaskItem],
        busy: bool,
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let run = self.quest_board_ui.latest_run.as_ref();
        let total = board_tasks.len();
        let done = board_tasks
            .iter()
            .filter(|t| t.status == Some(QuestTaskStatus::Completed))
            .count();
        let stuck = board_tasks
            .iter()
            .filter(|t| {
                matches!(
                    t.status,
                    Some(
                        QuestTaskStatus::Blocked
                            | QuestTaskStatus::Failed
                            | QuestTaskStatus::Interrupted
                    )
                )
            })
            .count();
        let ratio = if total > 0 {
            (done as f32 / total as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let status_color = quest_status_color(quest.status, theme);

        // Plan / run / lineage details live in the status chip tooltip.
        let mut status_tip = vec![quest_status_badge_label(quest.status, lang).to_string()];
        if let Some(plan) = self.quest_board_ui.latest_plan.as_ref() {
            status_tip.push(format!(
                "Plan v{} [{}]",
                plan.revision,
                plan.status.as_str()
            ));
        }
        if let Some(r) = run {
            let base = r
                .base_commit
                .as_deref()
                .map(|c| format!(" · {}", &c[..c.len().min(7)]))
                .unwrap_or_default();
            status_tip.push(format!("Run [{}]{base}", r.status.as_str()));
        }
        let child_quest_count = self
            .quest_board_ui
            .quests
            .iter()
            .filter(|q| q.parent_quest_id.as_deref() == Some(quest.id.as_str()))
            .count();
        if child_quest_count > 0 {
            status_tip.push(match lang {
                Language::Ja => format!("派生クエスト {child_quest_count} 件"),
                Language::En => format!("{child_quest_count} follow-up Quest(s)"),
            });
        }
        if !quest.goal.trim().is_empty() {
            status_tip.push(format!("{}: {}", t(lang, "目的", "Objective"), quest.goal));
        }
        let status_tip = SharedString::from(status_tip.join("\n"));

        let parent_quest_info: Option<(String, String)> =
            quest.parent_quest_id.as_deref().and_then(|parent_id| {
                self.quest_board_ui
                    .quests
                    .iter()
                    .find(|q| q.id == parent_id)
                    .map(|q| (q.id.clone(), q.title.clone()))
            });

        let bp = self.breakpoint();
        // Auxiliary row-1 actions in priority order; the ones that do not fit fold into ⋯.
        let aux_count = 1 + usize::from(parent_quest_info.is_some());
        let (aux_inline, aux_folded) = super::responsive::split_aux_actions(aux_count, bp);
        let show_refresh_inline = aux_inline >= 1;
        let show_parent_inline = aux_inline >= 2;
        let active_stage = quest_stage_index(quest.status);
        let stages = [
            t(lang, "目的整理", "Clarify"),
            t(lang, "編成", "Plan"),
            t(lang, "実行", "Run"),
            t(lang, "報告", "Report"),
        ];
        let mut stepper = div().h_flex().flex_shrink_0().items_center().gap_1();
        for (idx, label) in stages.into_iter().enumerate() {
            if idx > 0 {
                stepper = stepper.child(
                    Icon::new(IconName::ChevronRight)
                        .xsmall()
                        .text_color(theme.muted_foreground),
                );
            }
            let is_current = idx == active_stage;
            let is_done = idx < active_stage;
            // Medium windows keep only the current stage label (the rest stay as ticks).
            let label = if bp == super::responsive::Breakpoint::Wide || is_current {
                label
            } else {
                ""
            };
            stepper = stepper.child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_0p5()
                    .px_1p5()
                    .rounded_sm()
                    .when(is_current, |el| el.bg(status_surface(accent())))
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
                    .when(is_done, |el| el.child(Icon::new(IconName::Check).xsmall()))
                    .child(label),
            );
        }

        let pane_open = self.quest_board_ui.right_pane_open;
        let row1 = div()
            .h_flex()
            .h(px(BOARD_HEADER_ROW1_HEIGHT))
            .items_center()
            .gap_2()
            .overflow_hidden()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_base()
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.foreground)
                    .child(quest.title.clone()),
            )
            .child(
                div()
                    .id("qb-header-status")
                    .flex_shrink_0()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .bg(status_surface(status_color))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(status_color)
                    .child(quest_status_badge_label(quest.status, lang))
                    .tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(status_tip.clone()).build(window, cx)
                    }),
            )
            .when_some(
                parent_quest_info.clone().filter(|_| show_parent_inline),
                |el, (parent_id, parent_title)| {
                    el.child(
                        div().min_w_0().max_w(px(220.0)).child(
                            Button::new("qb-parent-lineage-btn")
                                .xsmall()
                                .ghost()
                                .label(format!("↳ {parent_title}"))
                                .tooltip(t(lang, "継承元クエストを開く", "Open the parent Quest"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.quest_board_ui.selected_quest_id = Some(parent_id.clone());
                                    this.quest_board_ui.selected_task_id = None;
                                    this.refresh_quest_board_state();
                                    cx.notify();
                                })),
                        ),
                    )
                },
            )
            .child(div().flex_1())
            .when(!bp.is_compact(), |el| el.child(stepper))
            .when(aux_folded > 0, |el| {
                let view = cx.entity().downgrade();
                let parent = parent_quest_info.clone().filter(|_| !show_parent_inline);
                el.child(
                    Button::new("qb-header-aux-more")
                        .xsmall()
                        .ghost()
                        .icon(IconName::Ellipsis)
                        .tooltip(super::quest::label_more_actions(lang))
                        .dropdown_menu(move |menu, _, _| {
                            let mut menu = menu;
                            if let Some((parent_id, parent_title)) = parent.clone() {
                                let v = view.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(format!("↳ {parent_title}")).on_click(
                                        move |_, _, cx| {
                                            let _ = v.update(cx, |this, cx| {
                                                this.quest_board_ui.selected_quest_id =
                                                    Some(parent_id.clone());
                                                this.quest_board_ui.selected_task_id = None;
                                                this.refresh_quest_board_state();
                                                cx.notify();
                                            });
                                        },
                                    ),
                                );
                            }
                            if !show_refresh_inline {
                                let v = view.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(t(lang, "最新状態に更新", "Refresh"))
                                        .on_click(move |_, _, cx| {
                                            let _ = v.update(cx, |this, cx| {
                                                this.refresh_quest_board_state();
                                                this.refresh_quotas(Duration::ZERO, None);
                                                this.refresh_stats(Duration::ZERO);
                                                cx.notify();
                                            });
                                        }),
                                );
                            }
                            menu
                        }),
                )
            })
            .when(show_refresh_inline, |el| {
                el.child(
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
                )
            })
            .child(
                Button::new("qb-toggle-right-pane")
                    .xsmall()
                    .ghost()
                    .icon(if pane_open {
                        IconName::PanelRightClose
                    } else {
                        IconName::PanelRightOpen
                    })
                    .tooltip(t(
                        lang,
                        "右ペイン（詳細 / Leader）を表示・折りたたみ",
                        "Show or collapse the right pane (Details / Leader)",
                    ))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.quest_board_ui.right_pane_open = !this.quest_board_ui.right_pane_open;
                        cx.notify();
                    })),
            );

        let elapsed = run.map(|r| {
            let end = r.finished_at.unwrap_or_else(Utc::now);
            fmt_elapsed_duration((end - r.started_at).num_seconds().max(0), lang)
        });
        let row2 = div()
            .h_flex()
            .h(px(BOARD_HEADER_ROW2_HEIGHT))
            .items_center()
            .gap_2()
            .overflow_hidden()
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.muted_foreground)
                    .child(t(lang, "タスク", "TASKS")),
            )
            .when(total > 0, |el| {
                el.child(
                    div()
                        .w(px(if bp.is_compact() { 72.0 } else { 160.0 }))
                        .flex_shrink_0()
                        .h(px(5.0))
                        .rounded_full()
                        .bg(theme.border)
                        .overflow_hidden()
                        .child(div().h_full().w(relative(ratio)).bg(if done == total {
                            status_green()
                        } else {
                            accent()
                        })),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(format!("{done} / {total}")),
                )
            })
            .when(total == 0, |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(t(lang, "計画待ち", "No plan yet")),
                )
            })
            .when(stuck > 0, |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(status_red())
                        .child(icon_label(
                            IconName::TriangleAlert,
                            format!("{} {stuck}", t(lang, "詰まり", "Stuck")),
                        )),
                )
            })
            .when_some(elapsed.filter(|_| !bp.is_compact()), |el, e| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(icon_label(LucideIcon::Clock, e)),
                )
            })
            .child(div().flex_1())
            .when_some(
                primary_action_for(quest, run).filter(|a| a.shown_in_header()),
                |el, action| {
                    el.child(self.render_quest_primary_button(
                        "qb-primary-action-btn",
                        quest,
                        run,
                        action,
                        busy,
                        true,
                        cx,
                    ))
                },
            )
            .child(self.render_quest_more_menu("qb-more-menu", quest, run, busy, true, cx));

        div()
            .v_flex()
            .flex_shrink_0()
            .when(bp.is_compact(), |d| d.px_3())
            .when(!bp.is_compact(), |d| d.px_5())
            .py_1()
            .bg(theme.sidebar)
            .border_b_1()
            .border_color(theme.border)
            .child(row1)
            .child(row2)
    }

    /// Opens the plan review overlay for `quest_id` (from the Board or the chat inbox).
    pub(super) fn open_plan_review(&mut self, quest_id: &str) {
        if self.active_view != MainView::QuestBoard
            || self.quest_board_ui.selected_quest_id.as_deref() != Some(quest_id)
        {
            self.open_quest_board(Some(quest_id.to_string()), None);
        }
        self.quest_board_ui.plan_review_show_unchanged = false;
        self.quest_board_ui.overlay = QuestBoardOverlay::PlanReview;
    }

    fn render_plan_review_overlay(
        &self,
        quest: &Quest,
        plan: &QuestPlan,
        any_quest_session_running: bool,
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let run = self.quest_board_ui.latest_run.clone();
        div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                div()
                    .h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .h(px(super::quest::QUEST_STRIP_HEIGHT + 8.0))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        Button::new("qb-plan-review-back")
                            .xsmall()
                            .ghost()
                            .icon(IconName::ArrowLeft)
                            .label(super::quest::label_close(lang))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.quest_board_ui.overlay = QuestBoardOverlay::None;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_title()
                            .text_color(theme.foreground)
                            .child(quest.title.clone()),
                    ),
            )
            .child(div().flex_1().min_h_0().child(self.render_plan_review(
                quest,
                plan,
                run.as_ref(),
                any_quest_session_running,
                cx,
            )))
            .into_any_element()
    }

    /// Member instruction composer shown at the top of the Inspector tab (opened from the
    /// Inspector's 「指示」 or a Party member's ⋯ menu). Leader instructions use the Leader tab.
    fn render_board_instruction_composer(
        &self,
        _quest: &Quest,
        run: Option<&QuestRun>,
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let Some(Some(member_id)) = self.quest_board_ui.instruction_target.as_ref() else {
            return None;
        };
        let rid = run.map(|r| r.id.clone())?;
        let task_suffix = self
            .quest_board_ui
            .instruction_task_id
            .as_deref()
            .and_then(|tid| {
                self.quest_board_ui
                    .run_tasks
                    .iter()
                    .find(|t| t.id == tid)
                    .map(|t| format!(" [{}]", t.planned_task_id))
            })
            .unwrap_or_default();
        let m_name = self
            .quest_board_ui
            .run_members
            .iter()
            .find(|m| &m.id == member_id)
            .map(|m| m.name.clone())
            .unwrap_or_else(|| "Member".to_string());
        let target_label = match lang {
            Language::Ja => format!("{m_name} への追加指示{task_suffix}"),
            Language::En => format!("Instruction for {m_name}{task_suffix}"),
        };
        let mid = member_id.clone();
        let tid_send = self.quest_board_ui.instruction_task_id.clone();

        Some(
            div()
                .v_flex()
                .gap_1p5()
                .p_2p5()
                .rounded(px(8.0))
                .bg(status_surface(accent()))
                .border_1()
                .border_color(status_border(accent()))
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(accent_text())
                                .child(target_label),
                        )
                        .child(
                            Button::new("qb-cancel-instruction-btn")
                                .xsmall()
                                .ghost()
                                .icon(IconName::Close)
                                .tooltip(super::quest::label_close(lang))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.quest_board_ui.instruction_target = None;
                                    this.quest_board_ui.instruction_task_id = None;
                                    cx.notify();
                                })),
                        ),
                )
                .child(Input::new(&self.quest_board_ui.instruction_input).small())
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(div().text_xs().text_color(theme.muted_foreground).child(t(
                            lang,
                            "承認済み権限の範囲で、実行中/次のターンに届けます",
                            "Delivered within approved permissions on the current / next turn",
                        )))
                        .child(
                            Button::new("qb-send-instruction-btn")
                                .xsmall()
                                .primary()
                                .label(super::quest::label_send(lang))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let text = this
                                        .quest_board_ui
                                        .instruction_input
                                        .read(cx)
                                        .value()
                                        .to_string();
                                    if this.send_additional_instruction_to_member(
                                        &rid,
                                        &mid,
                                        tid_send.as_deref(),
                                        &text,
                                        cx,
                                    ) {
                                        this.quest_board_ui.instruction_target = None;
                                        this.quest_board_ui.instruction_task_id = None;
                                        this.quest_board_ui
                                            .instruction_input
                                            .update(cx, |s, cx| s.set_value("", window, cx));
                                        this.refresh_quest_board_state();
                                        cx.notify();
                                    }
                                })),
                        ),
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

        let density = self.quest_board_ui.card_density;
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
                    .flex_1()
                    .min_w(px(KANBAN_COLUMN_MIN_WIDTH))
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
                            .py_1p5()
                            .border_b_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(div().size(px(8.0)).rounded_full().bg(col_color))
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
                            .when(density == CardDensity::Standard, |el| el.gap_2().p_2())
                            .when(density == CardDensity::Compact, |el| el.gap_1().p_1p5())
                            .overflow_y_scroll()
                            .when(col_tasks.is_empty(), |el| {
                                el.child(
                                    div()
                                        .py_3()
                                        .px_2()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(t(lang, "タスクなし", "No tasks")),
                                )
                            })
                            .children(col_tasks.into_iter().map(|task| {
                                self.render_kanban_card(task, density, theme, lang, cx)
                            })),
                    )
            }));

        let density_toggle = div()
            .h_flex()
            .items_center()
            .gap_0p5()
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .mr_1()
                    .child(t(lang, "表示密度", "Density")),
            )
            .children(
                [
                    (
                        CardDensity::Standard,
                        t(lang, "標準", "Standard"),
                        "qb-density-standard",
                    ),
                    (
                        CardDensity::Compact,
                        t(lang, "コンパクト", "Compact"),
                        "qb-density-compact",
                    ),
                ]
                .into_iter()
                .map(|(d, label, id)| {
                    Button::new(id)
                        .xsmall()
                        .when(density == d, |b| b.primary())
                        .when(density != d, |b| b.ghost())
                        .label(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.quest_board_ui.card_density = d;
                            cx.notify();
                        }))
                }),
            );

        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .p_4()
            .when(!tasks.is_empty(), |el| {
                el.child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .when(is_planned_only, |el| {
                                    el.child(t(
                                        lang,
                                        "実行開始前のため、最新の実行計画タスクをプレビュー表示しています。",
                                        "Showing tasks from the latest plan (execution has not started yet).",
                                    ))
                                }),
                        )
                        .child(density_toggle),
                )
            })
            .when(tasks.is_empty(), |el| {
                // Reference Layout #2: during Clarifying, show a live Quest Definition card
                // alongside the right-hand Party Leader chat instead of a bare empty box.
                let mem_enabled = self.is_project_memory_enabled(&quest.project_id);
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
                                        .child(t(lang, "クエスト定義", "Quest Definition")),
                                )
                                .when(mem_enabled, |el| {
                                    el.child(
                                        div()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(status_surface(status_green()))
                                            .text_xs()
                                            .text_color(status_green())
                                            .child(icon_label(IconName::Check, "Project Memory")),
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
    }

    /// One Kanban card. Standard: `ID ● ⚠` / title (≤ 2 lines) / `@assignee · 📎n · ↻a/m`.
    /// Compact: a single line. Long errors / blocker reasons only appear in the warning
    /// icon tooltip and the Inspector.
    fn render_kanban_card(
        &self,
        task: &BoardTaskItem,
        density: CardDensity,
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_sel =
            self.quest_board_ui.selected_task_id.as_deref() == Some(task.planned_id.as_str());
        let tid_click = task.planned_id.clone();
        let s_color = task_status_color(task.status, theme);
        let status_label: SharedString = task
            .status
            .map(|s| s.as_str())
            .unwrap_or(t(lang, "計画中", "planned"))
            .into();
        let warning = kanban_card_warning(task, lang);
        let warn_icon = warning.map(|(text, danger)| {
            let tip = SharedString::from(text);
            div()
                .id(SharedString::from(format!(
                    "qb-card-warn-{}",
                    task.planned_id
                )))
                .flex_shrink_0()
                .child(
                    Icon::new(if danger {
                        IconName::CircleX
                    } else {
                        IconName::TriangleAlert
                    })
                    .xsmall()
                    .text_color(if danger {
                        status_red()
                    } else {
                        status_amber()
                    }),
                )
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                })
        });
        let status_dot = div()
            .id(SharedString::from(format!(
                "qb-card-dot-{}",
                task.planned_id
            )))
            .flex_shrink_0()
            .size(px(7.0))
            .rounded_full()
            .bg(s_color)
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(status_label.clone()).build(window, cx)
            });

        let card = div()
            .id(SharedString::from(format!(
                "qb-kanban-card-{}",
                task.planned_id
            )))
            .v_flex()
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
                this.select_board_task(&tid_click);
                cx.notify();
            }));

        match density {
            CardDensity::Compact => card
                .h_flex()
                .items_center()
                .gap_1p5()
                .px_2()
                .py_1()
                .child(status_dot)
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child(task.planned_id.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(task.title.clone()),
                )
                .when_some(warn_icon, |el, w| el.child(w))
                .into_any_element(),
            CardDensity::Standard => {
                let mut meta: Vec<AnyElement> = vec![div()
                    .min_w_0()
                    .truncate()
                    .child(format!("@{}", task.assignee_label))
                    .into_any_element()];
                if task.artifact_count > 0 {
                    meta.push(
                        icon_label(LucideIcon::Paperclip, task.artifact_count.to_string())
                            .flex_shrink_0()
                            .into_any_element(),
                    );
                }
                if task.attempt_count > 0 {
                    meta.push(
                        icon_label(
                            LucideIcon::RotateCw,
                            format!("{}/{}", task.attempt_count, task.max_retries + 1),
                        )
                        .flex_shrink_0()
                        .into_any_element(),
                    );
                }
                card.gap_1()
                    .p_2()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.muted_foreground)
                                    .child(task.planned_id.clone()),
                            )
                            .child(status_dot)
                            .child(div().flex_1())
                            .when(task.can_run_parallel, |el| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(t(lang, "並列", "Parallel")),
                                )
                            })
                            .when_some(warn_icon, |el, w| el.child(w)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .line_clamp(2)
                            .child(task.title.clone()),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .children(meta),
                    )
                    .into_any_element()
            }
        }
    }
    /// Selected task inspector, stacked vertically for the right pane: title, chips,
    /// actions, then full description / criteria / result / blocker / error / notes.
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
        let dispatch_rid = self
            .quest_board_ui
            .latest_run
            .as_ref()
            .map(|r| r.id.clone());
        let run_can_instruct = self.quest_board_ui.latest_run.as_ref().is_some_and(|r| {
            matches!(
                r.status,
                QuestRunStatus::Running
                    | QuestRunStatus::Paused
                    | QuestRunStatus::AwaitingCompletion
            )
        });
        let is_quota_failure = task.failure_kind == Some(TaskFailureKind::QuotaExhausted);
        let section = |label: &str| {
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(label.to_string())
        };

        div()
            .v_flex()
            .gap_2()
            // Title + close
            .child(
                div()
                    .h_flex()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.foreground)
                            .child(format!("[{}] {}", task.planned_id, task.title)),
                    )
                    .child(
                        Button::new("qb-inspector-close-btn")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Close)
                            .tooltip(t(lang, "選択を解除", "Clear selection"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.quest_board_ui.selected_task_id = None;
                                cx.notify();
                            })),
                    ),
            )
            // Chips
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .flex_wrap()
                    .gap_1p5()
                    .child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(status_surface(s_color))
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
                                .bg(status_surface(status_red()))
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
                    )
                    .when(task.attempt_count > 0, |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!(
                                    "{} {}/{}",
                                    t(lang, "試行", "Attempt"),
                                    task.attempt_count,
                                    task.max_retries + 1
                                )),
                        )
                    })
                    .when(task.can_run_parallel, |el| {
                        el.child(div().text_xs().text_color(theme.muted_foreground).child(t(
                            lang,
                            "並列可",
                            "Parallel",
                        )))
                    }),
            )
            // Actions
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .flex_wrap()
                    .gap_1()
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
                    .when_some(retry_tid.filter(|_| task.can_retry_task), |el, tid| {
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
                    })
                    .when_some(inst_member_id.filter(|_| run_can_instruct), |el, mid| {
                        el.child(
                            Button::new("qb-inspector-instruct-btn")
                                .xsmall()
                                .outline()
                                .label(super::quest::label_instruct(lang))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_board_member_instruction(
                                        mid.clone(),
                                        inst_task_id.clone(),
                                        window,
                                        cx,
                                    );
                                    cx.notify();
                                })),
                        )
                    })
                    .when_some(member_sid, |el, sid| {
                        el.child(
                            Button::new("qb-inspector-open-session-btn")
                                .xsmall()
                                .ghost()
                                .icon(IconName::ExternalLink)
                                .label(t(lang, "セッション", "Session"))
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
                    .when_some(cancel_tid.filter(|_| task.can_cancel_task), |el, tid| {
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
                    }),
            )
            .when_some(task.error.as_ref(), |el, err| {
                el.child(
                    div()
                        .p_2()
                        .rounded(px(6.0))
                        .bg(status_surface(status_red()))
                        .text_xs()
                        .text_color(status_red())
                        .child(icon_label(IconName::CircleX, err.clone())),
                )
            })
            .when_some(task.blocker_reason.as_ref(), |el, reason| {
                el.child(
                    div()
                        .p_2()
                        .rounded(px(6.0))
                        .bg(status_surface(status_amber()))
                        .text_xs()
                        .text_color(status_amber())
                        .child(icon_label(IconName::TriangleAlert, reason.clone())),
                )
            })
            .when_some(task.result_summary.as_ref(), |el, res| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(status_green())
                        .child(icon_label(IconName::Check, res.clone())),
                )
            })
            .when(!task.description.is_empty(), |el| {
                el.child(
                    div()
                        .v_flex()
                        .gap_0p5()
                        .child(section(t(lang, "説明", "Description")))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.foreground)
                                .child(task.description.clone()),
                        ),
                )
            })
            .when(!task.acceptance_criteria.is_empty(), |el| {
                el.child(
                    div()
                        .v_flex()
                        .gap_0p5()
                        .child(section(t(lang, "受入条件", "Acceptance Criteria")))
                        .children(task.acceptance_criteria.iter().map(|c| {
                            div()
                                .text_xs()
                                .text_color(theme.foreground)
                                .child(format!("• {c}"))
                        })),
                )
            })
            .when(!task.depends_on.is_empty(), |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!(
                            "{}: {}",
                            t(lang, "前提", "Depends on"),
                            task.depends_on.join(", ")
                        )),
                )
            })
            .when(!task.progress_notes.is_empty(), |el| {
                let recent: Vec<String> =
                    task.progress_notes.iter().rev().take(5).cloned().collect();
                el.child(
                    div()
                        .v_flex()
                        .gap_0p5()
                        .child(section(&format!(
                            "{} ({})",
                            t(lang, "進捗メモ", "Progress Notes"),
                            task.progress_notes.len()
                        )))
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

    /// 3. Execution Timeline: fixed-height Gantt band of attempt spans (top) + category
    /// filtered event list (bottom). Clicking a span scrolls the list to its attempt event.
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
        let focus = self.quest_board_ui.timeline_focus_attempt.clone();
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

        // ── Top pane: Gantt band ──
        let gantt = div()
            .v_flex()
            .flex_shrink_0()
            .h(px(TIMELINE_GANTT_HEIGHT))
            .rounded(px(8.0))
            .bg(theme.sidebar)
            .border_1()
            .border_color(theme.border)
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_1p5()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.foreground)
                            .child(format!(
                                "{} ({})",
                                t(lang, "試行スパン", "Attempt Spans"),
                                spans.len()
                            )),
                    )
                    .child(div().text_xs().text_color(theme.muted_foreground).child(t(
                        lang,
                        "帯をクリックすると下のイベントへ移動します",
                        "Click a bar to jump to its event below",
                    ))),
            )
            .child(
                div()
                    .id("qb-tl-gantt")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_1()
                    .px_3()
                    .py_1p5()
                    .overflow_y_scroll()
                    .when(spans.is_empty(), |el| {
                        el.child(div().text_xs().text_color(theme.muted_foreground).child(t(
                            lang,
                            "まだタスクの試行はありません。",
                            "No task attempts yet.",
                        )))
                    })
                    .children(spans.into_iter().enumerate().map(|(s_idx, span)| {
                        let bar_color = match span.status {
                            TaskAttemptStatus::Completed => status_green(),
                            TaskAttemptStatus::Running | TaskAttemptStatus::CompletionReported => {
                                accent()
                            }
                            TaskAttemptStatus::Blocked | TaskAttemptStatus::Interrupted => {
                                status_amber()
                            }
                            TaskAttemptStatus::Failed | TaskAttemptStatus::Cancelled => {
                                status_red()
                            }
                        };
                        let is_focus = focus.as_deref() == Some(span.attempt_id.as_str());
                        let target = timeline_scroll_target(entries, active_cat, &span.attempt_id);
                        let aid = span.attempt_id.clone();
                        let pid_span = quest.project_id.clone();
                        let qid_span = quest.id.clone();
                        let sid_span = span.session_id.clone();
                        div()
                            .id(("qb-tl-span", s_idx))
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .px_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .when(is_focus, |el| el.bg(status_surface(accent())))
                            .hover(|s| s.bg(theme.background))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let ui = &mut this.quest_board_ui;
                                ui.timeline_focus_attempt = Some(aid.clone());
                                if let Some((ix, reset_filter)) = target {
                                    if reset_filter {
                                        ui.timeline_category_filter = None;
                                    }
                                    ui.timeline_scroll.scroll_to_item(ix);
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .w(px(if self.breakpoint().is_compact() {
                                        120.0
                                    } else {
                                        200.0
                                    }))
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(format!(
                                        "{} #{} ({})",
                                        span.task_label, span.attempt_number, span.member_label
                                    )),
                            )
                            .child(
                                div()
                                    .relative()
                                    .flex_1()
                                    .h(px(12.0))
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
                                    .w(px(56.0))
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(fmt_elapsed_duration(span.duration_secs, lang)),
                            )
                            .child(
                                Button::new(("qb-span-open-sess", s_idx))
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::ExternalLink)
                                    .tooltip(t(lang, "セッションを開く", "Open session"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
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
            );

        // ── Bottom pane: category chips + event list ──
        let chips = div()
            .h_flex()
            .flex_wrap()
            .gap_1()
            .children(cats.into_iter().enumerate().map(|(c_idx, cat)| {
                let selected = active_cat == cat;
                let count = entries
                    .iter()
                    .filter(|e| cat.is_none_or(|c| e.category == c))
                    .count();
                let name = match cat {
                    None => t(lang, "すべて", "All"),
                    Some(TimelineCategory::Attempt) => t(lang, "試行", "Attempts"),
                    Some(TimelineCategory::LeaderEvent) => t(lang, "Leader 通知", "Leader"),
                    Some(TimelineCategory::Instruction) => t(lang, "追加指示", "Instructions"),
                    Some(TimelineCategory::Milestone) => t(lang, "節目", "Milestones"),
                    Some(TimelineCategory::Question) => t(lang, "質問", "Questions"),
                };
                Button::new(("qb-tl-cat", c_idx))
                    .xsmall()
                    .when(selected, |b| b.primary())
                    .when(!selected, |b| b.ghost())
                    .label(format!("{name} ({count})"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.quest_board_ui.timeline_category_filter = cat;
                        cx.notify();
                    }))
            }));

        let rows = filtered_entries.iter().enumerate().map(|(e_idx, entry)| {
            let tone_color: Hsla = match entry.tone {
                TimelineTone::Neutral => theme.muted_foreground,
                TimelineTone::Accent => accent_text().into(),
                TimelineTone::Success => status_green().into(),
                TimelineTone::Warning => status_amber().into(),
                TimelineTone::Danger => status_red().into(),
            };
            let cat_label = match entry.category {
                TimelineCategory::Milestone => t(lang, "節目", "Milestone"),
                TimelineCategory::Attempt => t(lang, "試行", "Attempt"),
                TimelineCategory::LeaderEvent => t(lang, "Leader 通知", "Leader Event"),
                TimelineCategory::Instruction => t(lang, "追加指示", "Instruction"),
                TimelineCategory::Question => t(lang, "質問", "Question"),
            };
            let is_focus = entry.attempt_id.is_some() && entry.attempt_id == focus;
            let pid_ev = quest.project_id.clone();
            let qid_ev = quest.id.clone();
            let sid_ev = entry.session_id.clone();

            div()
                .h_flex()
                .items_start()
                .gap_3()
                .p_2()
                .rounded(px(6.0))
                .bg(if is_focus {
                    status_surface(accent())
                } else {
                    theme.sidebar
                })
                .border_1()
                .border_color(if is_focus {
                    Hsla::from(accent())
                } else {
                    theme.border
                })
                .child(
                    div()
                        .w(px(64.0))
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(local_time(entry.at)),
                )
                .child(
                    div()
                        .mt(px(4.0))
                        .size(px(8.0))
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
                                        .flex_shrink_0()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(theme.background)
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(cat_label),
                                )
                                .child(
                                    div()
                                        .min_w_0()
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
                                    .line_clamp(3)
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
                                .rounded_sm()
                                .bg(status_surface(tone_color))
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
                                    .icon(IconName::ExternalLink)
                                    .tooltip(t(
                                        lang,
                                        "関連セッションを開く",
                                        "Open related session",
                                    ))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_quest_session_from_board(
                                            &pid_ev,
                                            &qid_ev,
                                            Some(sid.clone()),
                                            window,
                                            cx,
                                        );
                                        cx.notify();
                                    })),
                            )
                        }),
                )
        });

        let events = div()
            .v_flex()
            .flex_1()
            .min_h_0()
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
                                t(lang, "イベント (新しい順)", "Events (newest first)"),
                                filtered_entries.len()
                            )),
                    )
                    .child(chips),
            )
            .when(filtered_entries.is_empty(), |el| {
                el.child(board_empty_card(
                    t(lang, "該当するイベントはまだありません", "No matching events yet"),
                    t(
                        lang,
                        "計画提案・承認・タスク実行・追加指示・Leader 通知の履歴が時系列で記録されます。",
                        "Plan proposals, approvals, attempts, instructions and leader events appear here.",
                    ),
                    theme,
                ))
            })
            .child(
                // Rows are direct children of the tracked div so `scroll_to_item(ix)` maps
                // to the filtered list index.
                div()
                    .id("qb-tl-events")
                    .track_scroll(&self.quest_board_ui.timeline_scroll)
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_1p5()
                    .overflow_y_scroll()
                    .children(rows),
            );

        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .p_4()
            .child(gantt)
            .child(events)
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
            .map(|p| {
                if p.scratch {
                    same_core::scratch::scratch_quest_dir(
                        std::path::Path::new(&p.workdir),
                        &quest.id,
                    )
                } else {
                    PathBuf::from(&p.workdir)
                }
            });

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
                                                    .bg(status_surface(accent()))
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

        let quest_scope = self.project_provider_scope(&quest.project_id);
        let enabled_providers: Vec<same_core::ProviderConfig> = self
            .config
            .providers_for_scope(quest_scope)
            .into_iter()
            .filter(|p| p.enabled)
            .collect();

        // Party Leader row actions in one ⋯ menu.
        let leader_menu = {
            let view = cx.entity().downgrade();
            let deliver = rid_deliver.filter(|_| pending_events > 0 && !leader_running);
            let has_leader = quest.leader_session_id.is_some();
            Button::new("qb-party-leader-menu")
                .xsmall()
                .ghost()
                .icon(IconName::Ellipsis)
                .tooltip(super::quest::label_more_actions(lang))
                .dropdown_menu(move |menu, _, _| {
                    let mut menu = menu;
                    if has_leader {
                        let v = view.clone();
                        menu = menu.item(
                            PopupMenuItem::new(super::quest::label_instruct(lang)).on_click(
                                move |_, window, cx| {
                                    let _ = v.update(cx, |this, cx| {
                                        this.focus_board_leader_composer(window, cx);
                                        cx.notify();
                                    });
                                },
                            ),
                        );
                    }
                    if let Some(rid) = deliver.clone() {
                        let v = view.clone();
                        menu = menu.item(
                            PopupMenuItem::new(t(
                                lang,
                                "待機中イベントを配信",
                                "Deliver queued events",
                            ))
                            .on_click(move |_, _, cx| {
                                let _ = v.update(cx, |this, cx| {
                                    this.deliver_pending_leader_events(&rid, cx);
                                    this.refresh_quest_board_state();
                                    cx.notify();
                                });
                            }),
                        );
                    }
                    if let Some(sid) = leader_sid.clone() {
                        let v = view.clone();
                        let (pid, qid) = (pid_leader.clone(), qid_leader.clone());
                        menu = menu.item(
                            PopupMenuItem::new(t(lang, "セッションを開く", "Open Session"))
                                .on_click(move |_, window, cx| {
                                    let _ = v.update(cx, |this, cx| {
                                        this.open_quest_session_from_board(
                                            &pid,
                                            &qid,
                                            Some(sid.clone()),
                                            window,
                                            cx,
                                        );
                                        cx.notify();
                                    });
                                }),
                        );
                    }
                    menu
                })
        };
        let compact = self.quest_board_ui.party_compact_mode;
        let quota_open = self.quest_board_ui.quota_section_open;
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
                    .border_color(status_border(accent()))
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2p5()
                            .min_w_0()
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
                                                        status_surface(accent())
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
                                                .bg(status_surface(status_amber()))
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
                                                .bg(status_surface(accent()))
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
                    .child(leader_menu),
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
                let quota_badge = quota_info
                    .as_ref()
                    .map(|(label, col, _)| (label.clone(), *col));
                let quota_bar = quota_info.map(|(label, col, ratio)| (label, col, ratio));
                let pid_m = quest.project_id.clone();
                let qid_m = quest.id.clone();
                let m_sid = member.session_id.clone();
                let m_running = m_sid
                    .as_deref()
                    .is_some_and(|sid| self.is_session_running(sid));
                let m_is_wt = member.is_worktree && member.workdir_path.is_some();
                let is_editing_model = self.quest_board_ui.editing_member_model_id.as_deref()
                    == Some(member.id.as_str());

                let mid_model = member.id.clone();
                let cur_model_str = member.model.clone().unwrap_or_default();
                let mid_inst = member.id.clone();
                let mid_merge = member.id.clone();
                let rid_merge = run_id_owned.clone();
                let member_for_open = member.clone();

                // Row actions are collected in one ⋯ menu.
                let member_menu = {
                    let view = cx.entity().downgrade();
                    let can_intervene = run_can_intervene;
                    let has_session = m_sid.clone();
                    Button::new(("qb-party-member-menu", idx))
                        .xsmall()
                        .ghost()
                        .icon(IconName::Ellipsis)
                        .tooltip(super::quest::label_more_actions(lang))
                        .dropdown_menu(move |menu, _, _| {
                            let mut menu = menu;
                            if can_intervene {
                                let v = view.clone();
                                let mid = mid_inst.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(super::quest::label_instruct(lang))
                                        .on_click(move |_, window, cx| {
                                            let _ = v.update(cx, |this, cx| {
                                                this.open_board_member_instruction(
                                                    mid.clone(),
                                                    None,
                                                    window,
                                                    cx,
                                                );
                                                cx.notify();
                                            });
                                        }),
                                );
                                let v = view.clone();
                                let mid = mid_model.clone();
                                let init = cur_model_str.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(t(
                                        lang,
                                        "モデル変更（権限は維持）",
                                        "Change model (keeps permissions)",
                                    ))
                                    .on_click(
                                        move |_, window, cx| {
                                            let _ = v.update(cx, |this, cx| {
                                                this.quest_board_ui.editing_member_model_id =
                                                    Some(mid.clone());
                                                let init = init.clone();
                                                this.quest_board_ui.member_model_input.update(
                                                    cx,
                                                    |s, cx| {
                                                        s.set_value(init, window, cx);
                                                        s.focus(window, cx);
                                                    },
                                                );
                                                cx.notify();
                                            });
                                        },
                                    ),
                                );
                            }
                            if m_is_wt {
                                let v = view.clone();
                                let m = member_for_open.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(t(
                                        lang,
                                        "Worktree フォルダを開く",
                                        "Open worktree folder",
                                    ))
                                    .on_click(
                                        move |_, _, cx| {
                                            let _ = v.update(cx, |this, cx| {
                                                this.open_member_worktree_in_file_manager(&m);
                                                cx.notify();
                                            });
                                        },
                                    ),
                                );
                                let v = view.clone();
                                let (rid, mid) = (rid_merge.clone(), mid_merge.clone());
                                menu = menu.item(
                                    PopupMenuItem::new(t(
                                        lang,
                                        "Worktree をマージ…",
                                        "Merge worktree…",
                                    ))
                                    .disabled(m_running)
                                    .on_click(
                                        move |_, _, cx| {
                                            let _ = v.update(cx, |this, cx| {
                                                this.request_merge_member_worktree(&rid, &mid, cx);
                                            });
                                        },
                                    ),
                                );
                            }
                            if let Some(sid) = has_session.clone() {
                                let v = view.clone();
                                let (pid, qid) = (pid_m.clone(), qid_m.clone());
                                menu = menu.item(
                                    PopupMenuItem::new(t(lang, "セッションを開く", "Open Session"))
                                        .on_click(move |_, window, cx| {
                                            let _ = v.update(cx, |this, cx| {
                                                this.open_quest_session_from_board(
                                                    &pid,
                                                    &qid,
                                                    Some(sid.clone()),
                                                    window,
                                                    cx,
                                                );
                                                cx.notify();
                                            });
                                        }),
                                );
                            }
                            menu
                        })
                };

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
                                            .bg(status_surface(m_color))
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(m_color)
                                            .child(member.status.as_str()),
                                    )
                                    .child(
                                        div().text_xs().text_color(theme.muted_foreground).child(
                                            format!(
                                                "{}{} · {}",
                                                prov_id,
                                                member
                                                    .model
                                                    .as_deref()
                                                    .map(|m| format!("/{m}"))
                                                    .unwrap_or_default(),
                                                approval_mode_short(member.approval_mode)
                                            ),
                                        ),
                                    )
                                    .when_some(quota_badge, |el, (lbl, col)| {
                                        el.child(
                                            div()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(status_surface(col))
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
                                                .bg(status_surface(status_amber()))
                                                .text_xs()
                                                .text_color(status_amber())
                                                .child(format!(
                                                    "{pending_inst_count} {}",
                                                    t(lang, "件指示待機", "inst. queued")
                                                )),
                                        )
                                    }),
                            )
                            .child(member_menu),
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
                                    div().text_color(accent_text()).child(format!(
                                        "{}: {active}",
                                        t(lang, "実行中", "Current")
                                    )),
                                )
                            }),
                    );

                // Inline provider/model override bar for this member (preserves approved permissions!)
                if is_editing_model {
                    let enabled_ids: Vec<String> =
                        enabled_providers.iter().map(|p| p.id.clone()).collect();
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
                            .child(div().flex_1().child(
                                Input::new(&self.quest_board_ui.member_model_input).xsmall(),
                            ))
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
                                        let model_opt =
                                            if val.is_empty() { None } else { Some(val) };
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
                                    .label(super::quest::label_close(lang))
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
                                        .child(div().text_color(theme.muted_foreground).child(t(
                                            lang,
                                            "利用枠残量",
                                            "Quota Remaining",
                                        )))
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
                                .child(div().text_xs().text_color(theme.muted_foreground).child(
                                    format!(
                                        "{prov_id} · {} · {assigned_count} {}",
                                        approval_mode_short(member.approval_mode),
                                        t(lang, "タスク", "task(s)")
                                    ),
                                )),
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
        let quota_section =
            div()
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
                .child(div().h_flex().flex_wrap().gap_2().children(
                    enabled_providers.into_iter().map(|provider| {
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
                            .max_w_full()
                            .p_3()
                            .rounded(px(8.0))
                            .bg(theme.sidebar)
                            .border_1()
                            .border_color(if used_in_party {
                                status_border(accent())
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
                                                .bg(status_surface(accent()))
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
                                        .child(div().h_full().w(relative(ratio)).bg(tone_color)),
                                )
                            })
                    }),
                ));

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
                                if s.partial {
                                    parts.push(t(lang, "一部のみ", "Partial usage").into());
                                }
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
                            .max_w_full()
                            .p_3()
                            .rounded(px(8.0))
                            .bg(theme.sidebar)
                            .border_1()
                            .border_color(if used_in_party {
                                status_border(accent())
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
            .child(
                div()
                    .v_flex()
                    .gap_3()
                    .child(
                        div().pt_2().border_t_1().border_color(theme.border).child(
                            Button::new("qb-quota-section-toggle")
                                .xsmall()
                                .ghost()
                                .icon(if quota_open {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .label(t(lang, "利用枠・トークン使用量", "Quota & Token Usage"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let ui = &mut this.quest_board_ui;
                                    ui.quota_section_open = !ui.quota_section_open;
                                    if ui.quota_section_open {
                                        this.refresh_quotas(QUOTA_REFRESH_SOON, None);
                                        this.refresh_stats(QUOTA_REFRESH_SOON);
                                    }
                                    cx.notify();
                                })),
                        ),
                    )
                    .when(quota_open, |el| {
                        el.child(quota_section).child(token_usage_section)
                    }),
            )
    }

    /// Resolves the current merge target ref for `quest` (the main worktree's current HEAD
    /// commit, falling back to the run's starting commit).
    fn quest_merge_target_ref(&self, quest: &Quest) -> Option<String> {
        let project_workdir = self
            .projects
            .iter()
            .find(|p| p.id == quest.project_id)
            .map(|p| p.workdir.as_str());
        let fallback_base = self
            .quest_board_ui
            .latest_run
            .as_ref()
            .and_then(|r| r.base_commit.as_deref());
        resolve_merge_target_ref(project_workdir, fallback_base)
    }

    /// Inspects isolated member worktrees for Quest Clear (warnings + sorted blocker keys).
    fn inspect_clear_worktree_snapshot(
        &self,
        quest: &Quest,
    ) -> (
        Vec<(String, super::runtime::MemberWorktreeSummary)>,
        Vec<String>,
        Vec<String>,
    ) {
        let target_ref = self.quest_merge_target_ref(quest);
        let mut warnings = Vec::new();
        let mut unmerged = Vec::new();
        let mut dirty = Vec::new();
        for m in &self.quest_board_ui.run_members {
            if let Some(s) = inspect_member_worktree_summary(m, target_ref.as_deref()) {
                if s.ahead_commits > 0 {
                    unmerged.push(worktree_unmerged_key(&m.id, &s));
                }
                if s.is_dirty {
                    dirty.push(worktree_dirty_key(&m.id, &s));
                }
                if s.ahead_commits > 0 || s.is_dirty {
                    warnings.push((m.id.clone(), s));
                }
            }
        }
        unmerged.sort();
        dirty.sort();
        (warnings, unmerged, dirty)
    }

    /// Criteria / question part of the pre-check (no git inspection).
    fn clear_precheck_without_worktrees(
        &self,
        quest: &Quest,
        criteria_checked: &[bool],
    ) -> ClearPrecheck {
        let mut open_questions: Vec<String> = self
            .quest_board_ui
            .questions
            .iter()
            .filter(|q| q.quest_id == quest.id && q.status == QuestQuestionStatus::Open)
            .map(|q| q.id.clone())
            .collect();
        open_questions.sort();
        ClearPrecheck {
            unmet_criteria: (0..quest.success_criteria.len())
                .filter(|i| !criteria_checked.get(*i).copied().unwrap_or(false))
                .collect(),
            open_questions,
            ..ClearPrecheck::default()
        }
    }

    /// "確定前チェック" card at the top of the Clear confirmation view.
    fn render_clear_precheck(
        &self,
        pre: &ClearPrecheck,
        acknowledged: bool,
        theme: &Theme,
        lang: Language,
    ) -> Div {
        let rows: [(usize, &str); 4] = [
            (
                pre.unmerged_worktrees.len(),
                t(lang, "未マージの Worktree", "Unmerged worktrees"),
            ),
            (
                pre.dirty_worktrees.len(),
                t(lang, "未コミットの変更", "Uncommitted changes"),
            ),
            (
                pre.unmet_criteria.len(),
                t(
                    lang,
                    "未達の受入条件（成功条件）",
                    "Unmet acceptance (success) criteria",
                ),
            ),
            (
                pre.open_questions.len(),
                t(lang, "未回答の質問", "Unanswered questions"),
            ),
        ];
        let blockers = pre.has_blockers();
        let tone: Hsla = if blockers {
            status_amber().into()
        } else {
            status_green().into()
        };
        div()
            .v_flex()
            .gap_1()
            .p_3()
            .rounded(px(8.0))
            .bg(status_surface(tone))
            .border_1()
            .border_color(status_border(tone))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(tone)
                    .child(icon_label(
                        if blockers {
                            IconName::TriangleAlert
                        } else {
                            IconName::CircleCheck
                        },
                        if blockers {
                            t(
                                lang,
                                "確定前チェック — 確認が必要な項目があります",
                                "Pre-confirmation check — items need your attention",
                            )
                        } else {
                            t(
                                lang,
                                "確定前チェック — 問題は見つかりませんでした",
                                "Pre-confirmation check — no issues found",
                            )
                        },
                    )),
            )
            .children(rows.into_iter().map(|(n, label)| {
                let ok = n == 0;
                div()
                    .h_flex()
                    .items_center()
                    .gap_1p5()
                    .text_xs()
                    .text_color(if ok {
                        theme.muted_foreground
                    } else {
                        theme.foreground
                    })
                    .child(
                        Icon::new(if ok {
                            IconName::Check
                        } else {
                            IconName::TriangleAlert
                        })
                        .xsmall()
                        .text_color(if ok { status_green() } else { status_amber() }),
                    )
                    .child(if ok {
                        format!("{label}: {}", t(lang, "なし", "none"))
                    } else {
                        format!("{label}: {n}")
                    })
            }))
            .when(blockers, |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(if acknowledged {
                            t(
                                lang,
                                "警告を確認済みです。下の「警告を承知で完了を確定」で確定できます。",
                                "Warnings acknowledged. Use “Confirm despite warnings” below to finish.",
                            )
                        } else {
                            t(
                                lang,
                                "このまま完了にするには、まず「警告を確認して確定」で警告を確認してください（2 段階確認）。",
                                "To finish anyway, first acknowledge the warnings with “Acknowledge warnings” (two-step confirmation).",
                            )
                        }),
                )
            })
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
        let mem_enabled = self.is_project_memory_enabled(&quest.project_id);
        let any_quest_session_running = self.quest_has_running_session(&quest.id);

        // Use the cached worktree snapshot captured when opening/refreshing Quest Clear so
        // render() never invokes Git or hashes untracked files per frame; submit re-inspects live.
        let worktree_warnings: Vec<(&PartyMemberRuntime, super::runtime::MemberWorktreeSummary)> =
            draft
                .cached_worktree_warnings
                .iter()
                .filter_map(|(mid, s)| {
                    self.quest_board_ui
                        .run_members
                        .iter()
                        .find(|m| &m.id == mid)
                        .map(|m| (m, s.clone()))
                })
                .collect();

        let checked_count = draft.criteria_checked.iter().filter(|&&c| c).count();
        let total_criteria = quest.success_criteria.len();
        let precheck = ClearPrecheck {
            unmerged_worktrees: draft.cached_unmerged_worktrees.clone(),
            dirty_worktrees: draft.cached_dirty_worktrees.clone(),
            ..self.clear_precheck_without_worktrees(quest, &draft.criteria_checked)
        };
        let acknowledged = draft.acknowledged_blockers.as_ref() == Some(&precheck);
        let needs_ack = precheck.has_blockers() && !acknowledged;
        let precheck_card = self.render_clear_precheck(&precheck, acknowledged, theme, lang);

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
                                    .icon(IconName::ArrowLeft)
                                    .label(t(lang, "ボードに戻る", "Back to Board"))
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
                                    .child(icon_label(
                                        IconName::CircleCheck,
                                        format!(
                                            "{} — {}",
                                            t(lang, "クエスト完了確認", "Quest Clear Confirmation"),
                                            quest.title
                                        ),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child({
                                let q_recheck = quest.clone();
                                Button::new("qb-clear-wt-recheck")
                                    .xsmall()
                                    .outline()
                                    .label(t(lang, "状態を再確認", "Recheck"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let (w, u, d) =
                                            this.inspect_clear_worktree_snapshot(&q_recheck);
                                        if let Some(draft) =
                                            this.quest_board_ui.clear_draft.as_mut()
                                        {
                                            if draft.quest_id == q_recheck.id {
                                                draft.cached_worktree_warnings = w;
                                                draft.cached_unmerged_worktrees = u;
                                                draft.cached_dirty_worktrees = d;
                                                draft.acknowledged_blockers = None;
                                            }
                                        }
                                        cx.notify();
                                    }))
                            })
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
                    // 0. Pre-confirmation check (blockers force a two-step confirmation)
                    .child(precheck_card)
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
                                .bg(status_surface(status_amber()))
                                .border_1()
                                .border_color(status_border(status_amber()))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(status_amber())
                                        .child(icon_label(IconName::TriangleAlert, t(
                                            lang,
                                            "未マージ / 未コミットの Worktree があります",
                                            "Unmerged / Dirty Isolated Worktrees Detected",
                                        ))),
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
                                            "抽出された候補はすべて「承認待ち」として保存され、設定 → メモリーで明示承認するまで有効化されません。",
                                            "All extracted candidates are saved as Pending and never activated without your explicit approval in Settings → Memory.",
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
                    .when(needs_ack, |el| {
                        let ack = precheck.clone();
                        let q_ack = quest.clone();
                        el.child(
                            Button::new("qb-clear-ack-btn")
                                .small()
                                .warning()
                                .disabled(any_quest_session_running)
                                .icon(IconName::TriangleAlert)
                                .label(t(lang, "警告を確認して確定", "Acknowledge warnings"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let (w, u, d) = this.inspect_clear_worktree_snapshot(&q_ack);
                                    if let Some(draft) = this.quest_board_ui.clear_draft.as_mut() {
                                        if draft.quest_id == q_ack.id {
                                            let unchanged = draft.cached_unmerged_worktrees == u
                                                && draft.cached_dirty_worktrees == d;
                                            draft.cached_worktree_warnings = w;
                                            draft.cached_unmerged_worktrees = u;
                                            draft.cached_dirty_worktrees = d;
                                            draft.acknowledged_blockers = if unchanged {
                                                Some(ack.clone())
                                            } else {
                                                None
                                            };
                                        }
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .when(!needs_ack, |el| {
                        let with_warnings = precheck.has_blockers();
                        el.child(
                            Button::new("qb-clear-confirm-btn")
                                .small()
                                .when(with_warnings, |b| b.danger())
                                .when(!with_warnings, |b| b.primary())
                                .disabled(any_quest_session_running)
                                .icon(IconName::Check)
                                .label(if with_warnings {
                                    t(lang, "警告を承知で完了を確定", "Confirm despite warnings")
                                } else {
                                    t(lang, "クエスト完了を確定", "Confirm Quest Clear")
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_quest_clear_confirmation(window, cx);
                                })),
                        )
                    }),
            )
    }

    fn render_quest_inherit_overlay(
        &self,
        draft: &QuestInheritDraft,
        theme: &Theme,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let snap = &draft.snapshot;
        let selected_total = inherit_selected_count(draft);

        // Category rows: data-bearing ones first; empty ones are disabled and moved last.
        let mut fields: Vec<InheritField> = InheritField::ALL.to_vec();
        fields.sort_by_key(|f| !f.has_data(snap));
        let mut rows: Vec<AnyElement> = Vec::new();
        for field in fields {
            let has = field.has_data(snap);
            let included = field.included(draft);
            let items = field.items(snap, lang);
            let total_items = items.len();
            let label = match field {
                InheritField::Background => t(lang, "背景", "Background").to_string(),
                InheritField::Context => {
                    let base = t(
                        lang,
                        "引き継ぎコンテキスト・参照元",
                        "Context Summary & Sources",
                    );
                    if has {
                        format!(
                            "{base} ({} {})",
                            snap.context_sources.len(),
                            t(lang, "件参照", "source(s)")
                        )
                    } else {
                        base.to_string()
                    }
                }
                InheritField::Constraints => format!(
                    "{} ({})",
                    t(lang, "制約条件", "Constraints"),
                    snap.constraints.len()
                ),
                InheritField::Artifacts | InheritField::Decisions | InheritField::Unresolved => {
                    let name = match field {
                        InheritField::Artifacts => t(lang, "成果物", "Artifacts"),
                        InheritField::Decisions => t(lang, "決定事項", "Decisions"),
                        _ => t(lang, "残課題・未解決事項", "Unresolved Items"),
                    };
                    let picked = if included {
                        field.flags(draft).iter().filter(|&&f| f).count()
                    } else {
                        0
                    };
                    format!("{name} ({picked}/{total_items})")
                }
            };
            let subtitle = if !has {
                Some(t(lang, "データなし", "No data").to_string())
            } else {
                match field {
                    InheritField::Background => Some(snap.background.clone()),
                    InheritField::Context => Some(if !snap.context_summary.is_empty() {
                        snap.context_summary.clone()
                    } else {
                        snap.context_sources.join(", ")
                    }),
                    InheritField::Constraints => Some(snap.constraints.join(" / ")),
                    _ => None,
                }
            };
            let category = checkbox_row_ex(
                SharedString::from(format!("qb-inherit-{}", field.id())),
                included && has,
                !has,
                label,
                subtitle,
                theme,
                cx.listener(move |this, _, _, cx| {
                    if let Some(d) = this.quest_board_ui.inherit_draft.as_mut() {
                        field.toggle(d);
                    }
                    cx.notify();
                }),
            );
            let mut per_item: Vec<AnyElement> = Vec::new();
            if has && included && field.is_list() {
                let flags = field.flags(draft);
                for (i, text) in items.into_iter().enumerate() {
                    let checked = flags.get(i).copied().unwrap_or(true);
                    per_item.push(
                        checkbox_row(
                            SharedString::from(format!("qb-inherit-{}-{i}", field.id())),
                            checked,
                            text,
                            None,
                            theme,
                            cx.listener(move |this, _, _, cx| {
                                if let Some(d) = this.quest_board_ui.inherit_draft.as_mut() {
                                    field.toggle_item(d, i);
                                }
                                cx.notify();
                            }),
                        )
                        .into_any_element(),
                    );
                }
            }
            rows.push(
                div()
                    .v_flex()
                    .gap_1()
                    .child(category)
                    .when(!per_item.is_empty(), |el| {
                        el.child(div().v_flex().gap_1().pl_5().children(per_item))
                    })
                    .into_any_element(),
            );
        }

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
                            .min_w_0()
                            .child(
                                Button::new("qb-inherit-back-btn")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::ArrowLeft)
                                    .label(t(lang, "ボードに戻る", "Back to Board"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.quest_board_ui.overlay = QuestBoardOverlay::None;
                                        this.quest_board_ui.inherit_draft = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_base()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.foreground)
                                    .child(format!(
                                        "{} — {}",
                                        t(lang, "継承して新規作成", "Create Inherited Quest"),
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
                                .bg(status_surface(status_red()))
                                .border_1()
                                .border_color(status_border(status_red()))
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
                    // Selectable inheritance checkboxes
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
                            .children(rows),
                    ),
            )
            // Sticky action footer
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
                            .label(inherit_create_label(selected_total, lang))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit_inherited_quest(window, cx);
                            })),
                    ),
            )
    }
}

/// One inheritable category of the inheritance modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InheritField {
    Background,
    Context,
    Constraints,
    Artifacts,
    Decisions,
    Unresolved,
}

impl InheritField {
    const ALL: [InheritField; 6] = [
        InheritField::Background,
        InheritField::Context,
        InheritField::Constraints,
        InheritField::Artifacts,
        InheritField::Decisions,
        InheritField::Unresolved,
    ];

    fn id(self) -> &'static str {
        match self {
            InheritField::Background => "bg",
            InheritField::Context => "ctx",
            InheritField::Constraints => "cons",
            InheritField::Artifacts => "art",
            InheritField::Decisions => "dec",
            InheritField::Unresolved => "unres",
        }
    }

    fn is_list(self) -> bool {
        matches!(
            self,
            InheritField::Artifacts | InheritField::Decisions | InheritField::Unresolved
        )
    }

    fn has_data(self, snap: &QuestInheritableSnapshot) -> bool {
        match self {
            InheritField::Background => !snap.background.trim().is_empty(),
            InheritField::Context => {
                !snap.context_summary.trim().is_empty() || !snap.context_sources.is_empty()
            }
            InheritField::Constraints => !snap.constraints.is_empty(),
            InheritField::Artifacts => !snap.artifacts.is_empty(),
            InheritField::Decisions => !snap.decisions.is_empty(),
            InheritField::Unresolved => !snap.unresolved_items.is_empty(),
        }
    }

    fn included(self, d: &QuestInheritDraft) -> bool {
        let s = &d.selection;
        match self {
            InheritField::Background => s.include_background,
            InheritField::Context => s.include_context,
            InheritField::Constraints => s.include_constraints,
            InheritField::Artifacts => s.include_artifacts,
            InheritField::Decisions => s.include_decisions,
            InheritField::Unresolved => s.include_unresolved_items,
        }
    }

    /// Toggles the category; a category without data can never be selected.
    fn toggle(self, d: &mut QuestInheritDraft) {
        if !self.has_data(&d.snapshot) {
            return;
        }
        let s = &mut d.selection;
        let slot = match self {
            InheritField::Background => &mut s.include_background,
            InheritField::Context => &mut s.include_context,
            InheritField::Constraints => &mut s.include_constraints,
            InheritField::Artifacts => &mut s.include_artifacts,
            InheritField::Decisions => &mut s.include_decisions,
            InheritField::Unresolved => &mut s.include_unresolved_items,
        };
        *slot = !*slot;
    }

    fn flags(self, d: &QuestInheritDraft) -> Vec<bool> {
        match self {
            InheritField::Artifacts => d.selected_artifact_flags.clone(),
            InheritField::Decisions => d.selected_decision_flags.clone(),
            InheritField::Unresolved => d.selected_unresolved_flags.clone(),
            _ => Vec::new(),
        }
    }

    fn toggle_item(self, d: &mut QuestInheritDraft, i: usize) {
        let flags = match self {
            InheritField::Artifacts => &mut d.selected_artifact_flags,
            InheritField::Decisions => &mut d.selected_decision_flags,
            InheritField::Unresolved => &mut d.selected_unresolved_flags,
            _ => return,
        };
        if let Some(slot) = flags.get_mut(i) {
            *slot = !*slot;
        }
    }

    fn items(self, snap: &QuestInheritableSnapshot, lang: Language) -> Vec<String> {
        match self {
            InheritField::Artifacts => snap
                .artifacts
                .iter()
                .map(|a| {
                    format!(
                        "[{}] {}: {}",
                        artifact_kind_label(a.kind, lang),
                        a.label,
                        a.value
                    )
                })
                .collect(),
            InheritField::Decisions => snap.decisions.clone(),
            InheritField::Unresolved => snap.unresolved_items.clone(),
            _ => Vec::new(),
        }
    }
}

/// Number of things that will be copied: each selected text category (background /
/// context / constraints) counts 1, list categories count their checked items. Mirrors
/// [`build_inheritance_request_from_draft`].
fn inherit_selected_count(draft: &QuestInheritDraft) -> usize {
    InheritField::ALL
        .into_iter()
        .filter(|f| f.has_data(&draft.snapshot) && f.included(draft))
        .map(|f| {
            if f.is_list() {
                let n = f.items(&draft.snapshot, Language::En).len();
                let flags = f.flags(draft);
                (0..n)
                    .filter(|i| flags.get(*i).copied().unwrap_or(true))
                    .count()
            } else {
                1
            }
        })
        .sum()
}

fn inherit_create_label(selected: usize, lang: Language) -> String {
    match lang {
        Language::Ja => format!("{selected} 件を継承して作成"),
        Language::En => format!("Create with {selected} inherited item(s)"),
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
    checkbox_row_ex(id, checked, false, label, subtitle, theme, on_click)
}

/// Checkbox row; `disabled` rows are dimmed and ignore clicks.
fn checkbox_row_ex(
    id: SharedString,
    checked: bool,
    disabled: bool,
    label: String,
    subtitle: Option<String>,
    theme: &Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .when(disabled, |el| el.opacity(0.5))
        .h_flex()
        .items_start()
        .gap_2()
        .p_2()
        .rounded(px(6.0))
        .bg(theme.background)
        .border_1()
        .border_color(if checked {
            status_border(accent())
        } else {
            theme.border
        })
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(|s| s.border_color(accent().opacity(0.6)))
                .on_click(on_click)
        })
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
                .when(checked, |el| el.child(Icon::new(IconName::Check).xsmall())),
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

    fn project(id: &str, scratch: bool) -> same_core::Project {
        let now = Utc::now();
        same_core::Project {
            id: id.into(),
            workspace_id: "ws".into(),
            name: id.into(),
            description: String::new(),
            workdir: format!("/tmp/{id}"),
            instructions: String::new(),
            pinned: false,
            archived: false,
            created_at: now,
            updated_at: now,
            scratch,
        }
    }

    #[test]
    fn quest_board_bar_hides_no_project_unless_relevant() {
        let ids = |v: Vec<&same_core::Project>| v.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
        let one_real = vec![project("none", true), project("a", false)];
        // One real project and an unused "No project": nothing to switch.
        assert!(quest_board_bar_projects(&one_real, Some("a"), false).is_empty());
        // Viewing "No project", or it has Quests: both are offered.
        assert_eq!(
            ids(quest_board_bar_projects(&one_real, Some("none"), false)),
            vec!["none", "a"]
        );
        assert_eq!(
            ids(quest_board_bar_projects(&one_real, Some("a"), true)),
            vec!["none", "a"]
        );
        // Several real projects: the bar shows them, without an unused
        // "No project".
        let two_real = vec![
            project("none", true),
            project("a", false),
            project("b", false),
        ];
        assert_eq!(
            ids(quest_board_bar_projects(&two_real, Some("a"), false)),
            vec!["a", "b"]
        );
        // Only "No project": nothing to switch.
        let only_scratch = vec![project("none", true)];
        assert!(quest_board_bar_projects(&only_scratch, Some("none"), true).is_empty());
    }

    pub(super) fn make_task(
        id: &str,
        deps: &[&str],
        status: Option<QuestTaskStatus>,
    ) -> BoardTaskItem {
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
    fn kanban_column_titles_are_monolingual() {
        for col in KanbanColumn::ALL {
            let ja = col.title(Language::Ja);
            let en = col.title(Language::En);
            assert!(!ja.contains('（') && !ja.contains('('), "mixed title: {ja}");
            assert!(
                !ja.chars().any(|c| c.is_ascii_alphabetic()),
                "Japanese title contains English: {ja}"
            );
            assert!(en.is_ascii(), "English title contains Japanese: {en}");
        }
        assert_eq!(KanbanColumn::Pending.title(Language::Ja), "待機");
        assert_eq!(KanbanColumn::Pending.title(Language::En), "Pending");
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
        let cyclic = vec![make_task("a", &["b"], None), make_task("b", &["a"], None)];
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

        let spans =
            compute_attempt_spans(&run, &[], &[], &[att1], base + ChronoDuration::minutes(10));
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
    fn member_proposal_escalation_uses_run_members_as_baseline() {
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

        // Without an approved plan, the live run's members are the approved baseline.
        let baseline = super::super::plan_review::approved_mode_baseline(
            None,
            std::slice::from_ref(&existing),
        );
        let esc = super::super::plan_review::compute_permission_escalations(
            &baseline,
            &[same, modified, added],
            ApprovalMode::Ask,
        );
        let ids: Vec<&str> = esc.iter().map(|e| e.member_id.as_str()).collect();
        // Only the AcceptEdits -> FullAccess widening warns; Read Only "qa-1" does not.
        assert_eq!(ids, vec!["dev-1"]);
        assert_eq!(esc[0].from, ApprovalMode::AcceptEdits);
        assert_eq!(esc[0].to, ApprovalMode::FullAccess);
    }

    fn timeline_entry(cat: TimelineCategory, attempt: Option<&str>) -> TimelineEntry {
        TimelineEntry {
            at: Utc::now(),
            category: cat,
            title: String::new(),
            detail: None,
            status_label: String::new(),
            duration_secs: None,
            session_id: None,
            tone: TimelineTone::Neutral,
            attempt_id: attempt.map(str::to_string),
        }
    }

    #[test]
    fn timeline_scroll_target_resolves_filtered_index_or_resets_filter() {
        let entries = vec![
            timeline_entry(TimelineCategory::Milestone, None),
            timeline_entry(TimelineCategory::Attempt, Some("a1")),
            timeline_entry(TimelineCategory::LeaderEvent, None),
            timeline_entry(TimelineCategory::Attempt, Some("a2")),
        ];
        assert_eq!(
            timeline_scroll_target(&entries, None, "a2"),
            Some((3, false))
        );
        assert_eq!(
            timeline_scroll_target(&entries, Some(TimelineCategory::Attempt), "a2"),
            Some((1, false))
        );
        // Hidden by the active filter: jump into the unfiltered list.
        assert_eq!(
            timeline_scroll_target(&entries, Some(TimelineCategory::LeaderEvent), "a1"),
            Some((1, true))
        );
        assert_eq!(timeline_scroll_target(&entries, None, "missing"), None);
    }

    #[test]
    fn clear_two_step_requires_acknowledging_the_current_blockers() {
        let clean = ClearPrecheck::default();
        assert!(!clean.has_blockers());
        assert!(clear_confirm_allowed(&clean, None));

        let blockers = ClearPrecheck {
            unmerged_worktrees: vec!["m1".into()],
            dirty_worktrees: Vec::new(),
            unmet_criteria: vec![0, 2],
            open_questions: vec!["q1".into()],
        };
        assert!(blockers.has_blockers());
        assert!(!clear_confirm_allowed(&blockers, None));
        assert!(clear_confirm_allowed(&blockers, Some(&blockers.clone())));
        // Replacing a blocker with a different one of the same count must invalidate acknowledgement.
        let swapped_question = ClearPrecheck {
            open_questions: vec!["q2".into()],
            ..blockers.clone()
        };
        assert!(!clear_confirm_allowed(&swapped_question, Some(&blockers)));
        let swapped_criterion = ClearPrecheck {
            unmet_criteria: vec![0, 1],
            ..blockers.clone()
        };
        assert!(!clear_confirm_allowed(&swapped_criterion, Some(&blockers)));
        let swapped_worktree = ClearPrecheck {
            unmerged_worktrees: vec!["m2".into()],
            ..blockers.clone()
        };
        assert!(!clear_confirm_allowed(&swapped_worktree, Some(&blockers)));
        for field in [
            ClearPrecheck {
                unmerged_worktrees: vec!["m1".into()],
                ..Default::default()
            },
            ClearPrecheck {
                dirty_worktrees: vec!["m1".into()],
                ..Default::default()
            },
            ClearPrecheck {
                unmet_criteria: vec![0],
                ..Default::default()
            },
            ClearPrecheck {
                open_questions: vec!["q1".into()],
                ..Default::default()
            },
        ] {
            assert!(field.has_blockers());
        }
    }

    #[test]
    fn merge_target_ref_reports_zero_unmerged_after_worktree_merge() {
        use std::process::Command;

        let tmp = std::env::temp_dir().join(format!(
            "same-clear-precheck-merge-{}",
            uuid::Uuid::new_v4()
        ));
        let repo = tmp.join("repo");
        let wt = tmp.join("wt-member");
        std::fs::create_dir_all(&repo).unwrap();

        let git = |dir: &std::path::Path, args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };

        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("README.md"), "init\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "initial"]);
        let base_sha = same_core::current_head_commit(&repo).unwrap();

        git(
            &repo,
            &["worktree", "add", "-b", "member-1", wt.to_str().unwrap()],
        );
        std::fs::write(wt.join("feature.txt"), "done\n").unwrap();
        git(&wt, &["add", "."]);
        git(&wt, &["commit", "-m", "member work"]);

        let member = PartyMemberRuntime {
            id: "m1".into(),
            run_id: "r1".into(),
            quest_id: "q1".into(),
            planned_member_id: "dev".into(),
            name: "Dev".into(),
            role: "Developer".into(),
            description: String::new(),
            provider_id: Some("codex".into()),
            model: None,
            skills: Vec::new(),
            approval_mode: Some(same_core::ApprovalMode::FullAccess),
            constraints: Vec::new(),
            session_id: None,
            workdir_path: Some(wt.to_string_lossy().into_owned()),
            branch_name: Some("member-1".into()),
            is_worktree: true,
            current_task_id: None,
            current_attempt_id: None,
            status: same_core::PartyMemberStatus::Idle,
            updated_at: Utc::now(),
        };

        let before_ref = resolve_merge_target_ref(repo.to_str(), Some(&base_sha));
        let before = inspect_member_worktree_summary(&member, before_ref.as_deref()).unwrap();
        assert_eq!(before.ahead_commits, 1);
        let key_commit_1 = worktree_unmerged_key(&member.id, &before);

        // Adding another commit to an already-unmerged worktree must change the blocker key.
        std::fs::write(wt.join("feature2.txt"), "more\n").unwrap();
        git(&wt, &["add", "."]);
        git(&wt, &["commit", "-m", "second member commit"]);
        let before_2 = inspect_member_worktree_summary(&member, before_ref.as_deref()).unwrap();
        assert_eq!(before_2.ahead_commits, 2);
        let key_commit_2 = worktree_unmerged_key(&member.id, &before_2);
        assert_ne!(key_commit_1, key_commit_2);

        // Merge member branch into main while leaving the worktree directory in place.
        git(
            &repo,
            &["merge", "--no-ff", "member-1", "-m", "merge member-1"],
        );

        let after_ref = resolve_merge_target_ref(repo.to_str(), Some(&base_sha));
        let after = inspect_member_worktree_summary(&member, after_ref.as_deref()).unwrap();
        assert_eq!(after.ahead_commits, 0);

        // Editing an already-dirty tracked file or rewriting an untracked file must change
        // worktree_dirty_key even though `git status --porcelain` output is unchanged.
        std::fs::write(wt.join("feature.txt"), "dirty v1\n").unwrap();
        let dirty_1 = inspect_member_worktree_summary(&member, after_ref.as_deref()).unwrap();
        assert!(dirty_1.is_dirty);
        let dkey_1 = worktree_dirty_key(&member.id, &dirty_1);

        std::fs::write(wt.join("feature.txt"), "dirty v2\n").unwrap();
        let dirty_2 = inspect_member_worktree_summary(&member, after_ref.as_deref()).unwrap();
        let dkey_2 = worktree_dirty_key(&member.id, &dirty_2);
        assert_ne!(dkey_1, dkey_2);

        std::fs::write(wt.join("scratch.txt"), "untracked v1\n").unwrap();
        let dkey_u1 = worktree_dirty_key(&member.id, &dirty_2);
        std::fs::write(wt.join("scratch.txt"), "untracked v2\n").unwrap();
        let dkey_u2 = worktree_dirty_key(&member.id, &dirty_2);
        assert_ne!(dkey_u1, dkey_u2);

        #[cfg(unix)]
        {
            let link = wt.join("dangling-link");
            std::os::unix::fs::symlink("/nonexistent/target-a", &link).unwrap();
            let dkey_s1 = worktree_dirty_key(&member.id, &dirty_2);
            std::fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink("/nonexistent/target-b", &link).unwrap();
            let dkey_s2 = worktree_dirty_key(&member.id, &dirty_2);
            assert_ne!(dkey_s1, dkey_s2);
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn inherit_modal_disables_empty_fields_and_counts_selection() {
        let snapshot = QuestInheritableSnapshot {
            parent_quest_id: "q".into(),
            parent_quest_title: "P".into(),
            background: String::new(),
            context_summary: "ctx".into(),
            context_sources: Vec::new(),
            constraints: Vec::new(),
            artifacts: Vec::new(),
            decisions: vec!["d1".into(), "d2".into(), "d3".into()],
            unresolved_items: vec!["u1".into()],
        };
        let mut draft = QuestInheritDraft::from_snapshot(snapshot);
        // context (1) + decisions (3) + unresolved (1)
        assert_eq!(inherit_selected_count(&draft), 5);
        draft.selected_decision_flags[1] = false;
        assert_eq!(inherit_selected_count(&draft), 4);
        InheritField::Unresolved.toggle(&mut draft);
        assert_eq!(inherit_selected_count(&draft), 3);
        // Empty categories cannot be switched on.
        InheritField::Background.toggle(&mut draft);
        InheritField::Artifacts.toggle(&mut draft);
        assert!(!draft.selection.include_background && !draft.selection.include_artifacts);
        // The count matches what the request builder would copy.
        let req = build_inheritance_request_from_draft(&draft, "t", "");
        let copied = usize::from(req.selection.include_context)
            + req.selected_decisions.as_ref().map_or(0, Vec::len)
            + req.selected_unresolved_items.as_ref().map_or(0, Vec::len);
        assert_eq!(copied, inherit_selected_count(&draft));
        // Data-bearing fields sort before empty ones.
        let mut fields = InheritField::ALL.to_vec();
        fields.sort_by_key(|f| !f.has_data(&draft.snapshot));
        assert_eq!(
            fields,
            [
                InheritField::Context,
                InheritField::Decisions,
                InheritField::Unresolved,
                InheritField::Background,
                InheritField::Constraints,
                InheritField::Artifacts,
            ]
        );
        assert_eq!(inherit_create_label(4, Language::Ja), "4 件を継承して作成");
        assert_eq!(
            inherit_create_label(4, Language::En),
            "Create with 4 inherited item(s)"
        );
    }

    #[test]
    fn kanban_card_warning_prefers_error_then_quota_then_blocker() {
        let mut task = make_task("t", &[], Some(QuestTaskStatus::Blocked));
        assert_eq!(kanban_card_warning(&task, Language::En), None);
        task.blocker_reason = Some("waiting".into());
        assert_eq!(
            kanban_card_warning(&task, Language::En),
            Some(("waiting".into(), false))
        );
        task.failure_kind = Some(TaskFailureKind::QuotaExhausted);
        assert!(kanban_card_warning(&task, Language::En).unwrap().1);
        task.error = Some("boom".into());
        assert_eq!(
            kanban_card_warning(&task, Language::En),
            Some(("boom".into(), true))
        );
    }

    #[test]
    fn header_stage_and_right_pane_width_are_bounded() {
        assert_eq!(quest_stage_index(QuestStatus::Clarifying), 0);
        assert_eq!(quest_stage_index(QuestStatus::AwaitingApproval), 1);
        assert_eq!(quest_stage_index(QuestStatus::Paused), 2);
        assert_eq!(quest_stage_index(QuestStatus::Completed), 3);
        assert_eq!(clamp_right_pane_width(10.0), RIGHT_PANE_MIN_WIDTH);
        assert_eq!(clamp_right_pane_width(5000.0), RIGHT_PANE_MAX_WIDTH);
        assert_eq!(clamp_right_pane_width(400.0), 400.0);
        assert!(KANBAN_COLUMN_MIN_WIDTH == 200.0);
    }
}
