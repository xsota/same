use super::{NoteKind, SameAppView};
use crate::i18n::t;
use crate::theme::{
    accent_text, status_amber, status_border, status_green, status_red, status_surface,
    TextScale as _,
};
use gpui::{
    div, prelude::FluentBuilder as _, px, AnyElement, AppContext as _, Context, Entity, FontWeight,
    InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
};
use gpui_kit_assets::IconName as LucideIcon;
use same_core::{
    ApprovalMode, ContextManager, Language, LeaderEvent, MemberInstruction, PartyMemberRuntime,
    PlannedPartyMember, Quest, QuestPlan, QuestPlanStatus, QuestQuestion, QuestQuestionStatus,
    QuestRun, QuestRunStatus, QuestStatus, QuestTaskRuntime, QuestTaskStatus, Session,
    StartupRecoveryReport, TaskAttempt,
};
use std::collections::{HashMap, HashSet};

pub(super) struct QuestUiState {
    /// Whether the chat Quest strip's "needs action" inbox is open.
    pub inbox_open: bool,
    pub active_quest_id: Option<String>,
    pub latest_plan: Option<QuestPlan>,
    pub questions: Vec<QuestQuestion>,
    pub latest_run: Option<QuestRun>,
    pub run_members: Vec<PartyMemberRuntime>,
    pub run_tasks: Vec<QuestTaskRuntime>,
    pub run_attempts: Vec<TaskAttempt>,
    pub pending_leader_events: Vec<LeaderEvent>,
    /// Durable member instructions snapshot for the active run.
    pub run_instructions: Vec<MemberInstruction>,
    /// Leader event IDs currently in flight per leader session; only marked delivered in SQLite
    /// after the corresponding Leader turn finishes with `Succeeded`.
    pub in_flight_leader_events: HashMap<String, Vec<String>>,
    /// Queued MemberInstruction IDs currently in flight per member session
    /// (`session_id -> (run_id, ids, is_standalone)`):
    /// `is_standalone == true` for standalone follow-up instruction turns and `false` when
    /// piggybacked on a task attempt. Only marked delivered in SQLite on `Succeeded`.
    pub in_flight_member_instructions: HashMap<String, (String, Vec<String>, bool)>,
    /// `(run_id, member_id)` pairs whose standalone instruction delivery failed (non-quota) or was
    /// stopped by the user; kept paused from automatic re-delivery until explicit retry, new
    /// instruction, task dispatch, or run resume.
    pub paused_instruction_members: HashSet<(String, String)>,
    /// Party Member `PermissionRequest`s currently being triaged by the Party Leader before
    /// deciding whether user approval is genuinely required (`request_id -> PermissionRequest`).
    pub triaging_permissions: HashMap<String, same_core::PermissionRequest>,
    /// Additional user instructions queued while a Party Leader turn is busy (`leader_session_id -> Vec<String>`).
    pub pending_leader_instructions: HashMap<String, Vec<String>>,
    /// Quest run IDs that have tasks deferred due to temporary global concurrency limits,
    /// tracked independently of the currently selected project in the UI.
    pub deferred_dispatch_runs: Vec<String>,
    /// Coalesces deferred-dispatch retry timers so at most one timer is pending at a time.
    pub deferred_retry_scheduled: bool,
    /// Detailed startup crash-recovery report if interrupted runs were safely paused on launch.
    pub startup_recovery_report: Option<StartupRecoveryReport>,
    /// Localized recovery guidance per `run_id` when a run is safely paused on `QuotaExceeded`.
    pub quota_pause_guidance: HashMap<String, String>,
    /// Quest IDs currently executing async `QuestExtracted` Project Memory consolidation.
    pub consolidating_quest_ids: HashSet<String>,
    /// "No project" sessions whose files are being copied into their new
    /// Quest's folder; promoting them again is ignored until it is done.
    pub promoting_session_ids: HashSet<String>,
    /// Editable per-plan copies of `party_members` keyed by `plan.id`, preserved across
    /// session switches until the plan is approved or superseded.
    pub draft_members_by_plan: HashMap<String, Vec<PlannedPartyMember>>,
    /// Currently selected question for free-text answer input.
    pub answering_question_id: Option<String>,
    pub question_answer_input: Entity<InputState>,
    /// Destructive operation (cancel run / all Full Access) awaiting an explicit
    /// confirmation click; shared by the chat Quest panel and the Quest Board.
    pub pending_confirm: Option<PendingQuestConfirm>,
    _subscriptions: Vec<gpui::Subscription>,
}

impl QuestUiState {
    pub fn new(window: &mut Window, cx: &mut Context<SameAppView>) -> Self {
        // Localized placeholders are applied in `SameAppView::apply_placeholders`.
        let question_answer_input = cx.new(|cx| InputState::new(window, cx));
        let _subscriptions = vec![cx.subscribe_in(
            &question_answer_input,
            window,
            |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.submit_panel_question_answer(cx);
                }
            },
        )];
        Self {
            inbox_open: false,
            active_quest_id: None,
            latest_plan: None,
            questions: Vec::new(),
            latest_run: None,
            run_members: Vec::new(),
            run_tasks: Vec::new(),
            run_attempts: Vec::new(),
            pending_leader_events: Vec::new(),
            run_instructions: Vec::new(),
            in_flight_leader_events: HashMap::new(),
            in_flight_member_instructions: HashMap::new(),
            paused_instruction_members: HashSet::new(),
            triaging_permissions: HashMap::new(),
            pending_leader_instructions: HashMap::new(),
            deferred_dispatch_runs: Vec::new(),
            deferred_retry_scheduled: false,
            startup_recovery_report: None,
            quota_pause_guidance: HashMap::new(),
            consolidating_quest_ids: HashSet::new(),
            promoting_session_ids: HashSet::new(),
            draft_members_by_plan: HashMap::new(),
            answering_question_id: None,
            question_answer_input,
            pending_confirm: None,
            _subscriptions,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct QuestPrioritySummary {
    pub needs_completion_confirmation: bool,
    pub open_question_count: usize,
    pub has_pending_plan_approval: bool,
}

impl QuestPrioritySummary {
    #[cfg(test)]
    pub(super) fn any_priority_action(&self) -> bool {
        self.needs_completion_confirmation
            || self.open_question_count > 0
            || self.has_pending_plan_approval
    }
}

pub(super) fn compute_quest_priority_summary(
    quest: &Quest,
    questions: &[QuestQuestion],
    latest_plan: Option<&QuestPlan>,
) -> QuestPrioritySummary {
    let needs_completion_confirmation = quest.status == QuestStatus::AwaitingCompletion;
    let open_question_count = questions
        .iter()
        .filter(|q| q.status == QuestQuestionStatus::Open)
        .count();
    let has_pending_plan_approval = latest_plan
        .is_some_and(|p| p.status == QuestPlanStatus::Proposed)
        && !matches!(quest.status, QuestStatus::Completed | QuestStatus::Archived);
    QuestPrioritySummary {
        needs_completion_confirmation,
        open_question_count,
        has_pending_plan_approval,
    }
}

pub(super) fn quest_status_badge_label(
    status: QuestStatus,
    lang: same_core::Language,
) -> &'static str {
    match status {
        QuestStatus::Clarifying => t(lang, "明確化中", "Clarifying"),
        QuestStatus::Planning => t(lang, "計画策定中", "Planning"),
        QuestStatus::AwaitingApproval => t(lang, "承認待ち", "Awaiting Approval"),
        QuestStatus::Approved => t(lang, "承認済み (実行準備完了)", "Approved (Ready)"),
        QuestStatus::Running => t(lang, "実行中", "Running"),
        QuestStatus::AwaitingCompletion => t(lang, "完了確認待ち", "Awaiting Completion"),
        QuestStatus::Active => t(lang, "進行中", "Active"),
        QuestStatus::Paused => t(lang, "一時停止", "Paused"),
        QuestStatus::Completed => t(lang, "完了", "Completed"),
        QuestStatus::Archived => t(lang, "アーカイブ", "Archived"),
    }
}

/// Effective execution/MCP policy computed for a session turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SessionExecutionPolicy {
    pub mode: ApprovalMode,
    pub read_only: bool,
    pub allow_quest_planning_mutations: bool,
}

/// Resolves the enforced execution policy for a chat turn.
///
/// Party Leader sessions are unconditionally locked to Read Only (`ApprovalMode::Plan`
/// with `read_only = true`) across all Quest statuses so the Leader never edits files or
/// runs mutating shell commands directly, while keeping `allow_quest_planning_mutations = true`
/// so SAME Native MCP coordination tools remain usable under Read Only.
pub(super) fn resolve_chat_session_execution_policy(
    session_mode: ApprovalMode,
    workdir_read_only: bool,
    quest_lookup_failed: bool,
    session_quest_status: Option<QuestStatus>,
    session_quest_has_leader: bool,
    is_party_leader: bool,
    is_former_leader: bool,
) -> SessionExecutionPolicy {
    if is_party_leader {
        return SessionExecutionPolicy {
            mode: ApprovalMode::Plan,
            read_only: true,
            allow_quest_planning_mutations: true,
        };
    }

    // Lock workspace writes and external MCP mutations whenever:
    // - an attached Quest could not be resolved (fail closed), OR
    // - the session is a former/non-leader session on a leader-managed Quest, OR
    // - the Quest is in a planning/pre-execution status (Clarifying, Planning, AwaitingApproval,
    //   Approved), OR a leader-managed Quest is in Active/Paused.
    // Legacy quests without a leader (`leader_session_id == None` & `Active`) keep normal behavior.
    let quest_write_gate = quest_lookup_failed
        || is_former_leader
        || session_quest_status.is_some_and(|status| {
            matches!(
                status,
                QuestStatus::Clarifying
                    | QuestStatus::Planning
                    | QuestStatus::AwaitingApproval
                    | QuestStatus::Approved
            ) || (session_quest_has_leader
                && matches!(status, QuestStatus::Active | QuestStatus::Paused))
        });

    let read_only = workdir_read_only || quest_write_gate;
    let mode = if read_only {
        ApprovalMode::Plan
    } else {
        session_mode
    };
    SessionExecutionPolicy {
        mode,
        read_only,
        allow_quest_planning_mutations: false,
    }
}

/// Enforced execution policy for background Party Leader turns (`deliver_pending_leader_events`
/// and Board/Panel `dispatch_leader_user_instruction`).
pub(super) fn leader_runtime_execution_policy() -> SessionExecutionPolicy {
    SessionExecutionPolicy {
        mode: ApprovalMode::Plan,
        read_only: true,
        allow_quest_planning_mutations: true,
    }
}

/// Height of the one-line Quest strip above the chat (and the Board side chat header).
pub(super) const QUEST_STRIP_HEIGHT: f32 = 32.0;
/// Max height of the "needs action" inbox opened from the Quest strip.
pub(super) const QUEST_INBOX_MAX_HEIGHT: f32 = 160.0;

pub(super) fn party_leader_read_only_badge_label(lang: Language) -> &'static str {
    t(lang, "ReadOnly（委譲専用）", "Read Only (Delegation Only)")
}

pub(super) fn party_leader_read_only_tooltip(lang: Language) -> &'static str {
    t(
        lang,
        "Party Leader セッションは ReadOnly（委譲専用）に固定されています。ファイル編集は承認済み Party Member へ委譲され、調査・分析などのコマンド実行のみユーザー確認のうえ許可されます。",
        "Party Leader sessions are locked to Read Only (delegation-only) mode. File edits are delegated to approved Party Members; commands for investigation or analysis require explicit user confirmation.",
    )
}

/// An inline icon followed by text; the icon inherits the surrounding text
/// colour and size (replaces emoji/symbol prefixes such as ✓ ⚠ 📎).
pub(super) fn icon_label(icon: impl Into<Icon>, text: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .h_flex()
        .items_center()
        .gap_1()
        .min_w_0()
        .child(Icon::new(icon).flex_shrink_0())
        .child(div().min_w_0().child(text.into()))
}

/// Shared action labels so the chat Quest panel and the Quest Board use the
/// same wording in both languages.
pub(super) fn label_review_clear(lang: Language) -> &'static str {
    t(lang, "完了確認…", "Review…")
}
pub(super) fn label_inherit(lang: Language) -> &'static str {
    t(lang, "継承…", "Inherit…")
}
pub(super) fn label_instruct(lang: Language) -> &'static str {
    t(lang, "指示", "Instruct")
}
pub(super) fn label_skip(lang: Language) -> &'static str {
    t(lang, "スキップ", "Skip")
}
pub(super) fn label_close(lang: Language) -> &'static str {
    t(lang, "閉じる", "Close")
}
pub(super) fn label_send(lang: Language) -> &'static str {
    t(lang, "送信", "Send")
}
pub(super) fn label_start_quest(lang: Language) -> &'static str {
    t(lang, "クエストを実行", "Start Quest")
}
pub(super) fn label_pause(lang: Language) -> &'static str {
    t(lang, "一時停止", "Pause")
}
pub(super) fn label_pausing(lang: Language) -> &'static str {
    t(lang, "停止中…", "Pausing…")
}
pub(super) fn label_resume(lang: Language) -> &'static str {
    t(lang, "再開", "Resume")
}
pub(super) fn label_cancel_run(lang: Language) -> &'static str {
    t(lang, "実行を中止…", "Cancel Run…")
}
pub(super) fn label_extract_memory(lang: Language, extracting: bool) -> &'static str {
    if extracting {
        t(lang, "メモリー抽出中…", "Extracting Memory…")
    } else {
        t(lang, "メモリー抽出", "Extract Memory")
    }
}
pub(super) fn label_handover_leader(lang: Language) -> &'static str {
    t(lang, "Leader 交代…", "Hand Over Leader…")
}
pub(super) fn label_all_full_access(lang: Language) -> &'static str {
    t(lang, "全員を Full Access に…", "Set All to Full Access…")
}
pub(super) fn label_more_actions(lang: Language) -> &'static str {
    t(lang, "その他の操作", "More actions")
}

/// The single primary header action for a Quest in its current context.
/// Secondary operations live in the "⋯" menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QuestPrimaryAction {
    Start,
    Pause,
    /// Pause requested; shown disabled until members stop.
    Pausing,
    Resume,
    /// Owned by the completion banner (priority dock / board banner), so the
    /// header does not repeat it.
    ReviewClear,
}

impl QuestPrimaryAction {
    pub(super) fn label(self, lang: Language) -> &'static str {
        match self {
            Self::Start => label_start_quest(lang),
            Self::Pause => label_pause(lang),
            Self::Pausing => label_pausing(lang),
            Self::Resume => label_resume(lang),
            Self::ReviewClear => label_review_clear(lang),
        }
    }

    pub(super) fn icon(self) -> IconName {
        match self {
            Self::Start | Self::Resume => IconName::Play,
            Self::Pause | Self::Pausing => IconName::Pause,
            Self::ReviewClear => IconName::CircleCheck,
        }
    }

    /// Whether the header renders this action (the completion review is
    /// surfaced by its dedicated banner instead).
    pub(super) fn shown_in_header(self) -> bool {
        self != Self::ReviewClear
    }
}

pub(super) fn primary_action_for(
    quest: &Quest,
    run: Option<&QuestRun>,
) -> Option<QuestPrimaryAction> {
    if quest.status == QuestStatus::AwaitingCompletion {
        return Some(QuestPrimaryAction::ReviewClear);
    }
    match run.map(|r| r.status) {
        Some(QuestRunStatus::Running) => Some(QuestPrimaryAction::Pause),
        Some(QuestRunStatus::Pausing) => Some(QuestPrimaryAction::Pausing),
        Some(QuestRunStatus::Paused) => Some(QuestPrimaryAction::Resume),
        _ if quest.status == QuestStatus::Approved && quest.approved_plan_id.is_some() => {
            Some(QuestPrimaryAction::Start)
        }
        _ => None,
    }
}

/// Whether "Cancel Run…" is offered for `run`.
pub(super) fn run_is_cancellable(run: Option<&QuestRun>) -> bool {
    run.is_some_and(|r| {
        matches!(
            r.status,
            QuestRunStatus::Running
                | QuestRunStatus::Pausing
                | QuestRunStatus::Paused
                | QuestRunStatus::AwaitingCompletion
        )
    })
}

/// A destructive Quest operation waiting for explicit user confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PendingQuestConfirm {
    CancelRun { quest_id: String, run_id: String },
    AllFullAccess { quest_id: String, plan_id: String },
}

impl PendingQuestConfirm {
    /// The Quest this confirmation belongs to; it is only shown (and can only be
    /// confirmed) while that Quest is the one on screen.
    pub(super) fn quest_id(&self) -> &str {
        match self {
            Self::CancelRun { quest_id, .. } | Self::AllFullAccess { quest_id, .. } => quest_id,
        }
    }
}

pub(super) fn approval_mode_short(mode: Option<ApprovalMode>) -> &'static str {
    match mode {
        None => "Default",
        Some(ApprovalMode::Plan) => "Read Only",
        Some(ApprovalMode::Ask) => "Ask",
        Some(ApprovalMode::AcceptEdits) => "Accept Edits",
        Some(ApprovalMode::FullAccess) => "Full Access",
    }
}

fn next_approval_mode(mode: Option<ApprovalMode>) -> Option<ApprovalMode> {
    match mode {
        None => Some(ApprovalMode::Plan),
        Some(ApprovalMode::Plan) => Some(ApprovalMode::Ask),
        Some(ApprovalMode::Ask) => Some(ApprovalMode::AcceptEdits),
        Some(ApprovalMode::AcceptEdits) => Some(ApprovalMode::FullAccess),
        Some(ApprovalMode::FullAccess) => None,
    }
}

impl SameAppView {
    /// Fast UI check for whether `session_id` is currently bound as an active Party Leader
    /// in the loaded project's Quest list (zero SQLite I/O per render frame).
    pub(super) fn is_party_leader_session_cached(&self, session_id: &str) -> bool {
        self.quests
            .iter()
            .chain(self.quest_board_ui.quests.iter())
            .any(|q| q.leader_session_id.as_deref() == Some(session_id))
    }

    /// When a non-Leader chat turn of `session` would be forced Read Only by its Quest
    /// (former Leader, Quest not yet executing, or Quest missing from the cache), the
    /// tooltip explaining why. Mirrors the send-time `resolve_chat_session_execution_policy`.
    pub(super) fn quest_mode_lock_tooltip(&self, session: &Session) -> Option<&'static str> {
        let qid = session.quest_id.as_deref()?;
        let lang = self.config.language;
        let quest = self
            .quests
            .iter()
            .chain(self.quest_board_ui.quests.iter())
            .find(|q| q.id == qid);
        let is_former_leader = quest.is_some_and(|q| {
            q.leader_session_id.is_some()
                && q.leader_session_id.as_deref() != Some(session.id.as_str())
        });
        let policy = resolve_chat_session_execution_policy(
            self.session_mode(session),
            false,
            quest.is_none(),
            quest.map(|q| q.status),
            quest.is_some_and(|q| q.leader_session_id.is_some()),
            false,
            is_former_leader,
        );
        if !policy.read_only {
            return None;
        }
        Some(if is_former_leader {
            t(
                lang,
                "旧 Party Leader のセッションは読取専用です（Leader は引き継ぎ済み）。",
                "This former Party Leader session is Read Only (leadership was handed over).",
            )
        } else {
            t(
                lang,
                "クエストの計画・承認中はこのセッションは読取専用です。",
                "This session is Read Only while its Quest is being planned or approved.",
            )
        })
    }

    /// Authoritative check for whether `session_id` is bound as a Party Leader (checks UI cache
    /// first, then falls back to SQLite so cross-project/stale-cache mutations cannot bypass it).
    pub(super) fn is_party_leader_session_authoritative(&self, session_id: &str) -> bool {
        self.is_party_leader_session_cached(session_id)
            || self
                .storage
                .get_quest_by_leader_session(session_id)
                .ok()
                .flatten()
                .is_some()
    }

    /// Refreshes project quests, the active quest's state, and affected cached digests from SQLite.
    /// Does a full cross-project digest rebuild only when the cache has not been populated yet.
    pub(super) fn refresh_active_quest_state(&mut self) {
        self.refresh_active_quest_state_inner();
        if self.quest_digests.is_empty() && !self.projects.is_empty() {
            self.refresh_quest_digests();
            return;
        }
        let active_qid = self.quest_ui.active_quest_id.clone();
        let board_qid = self.quest_board_ui.selected_quest_id.clone();
        if let Some(qid) = active_qid.as_deref() {
            self.refresh_quest_digest_by_id(qid);
        }
        if let Some(qid) = board_qid.as_deref() {
            if Some(qid) != active_qid.as_deref() {
                self.refresh_quest_digest_by_id(qid);
            }
        }
        // Ensure any newly created Quests in the current project get an initial digest.
        let missing: Vec<String> = self
            .quests
            .iter()
            .filter(|q| !self.quest_digests.contains_key(&q.id))
            .map(|q| q.id.clone())
            .collect();
        for qid in missing {
            self.refresh_quest_digest_by_id(&qid);
        }
    }

    /// Refreshes active quest state and updates only the affected Quest's cached digest.
    /// Used for live Quest events and completed Quest MCP tool calls so active runs do not
    /// repeatedly reload unrelated Quest history across other projects.
    pub(super) fn refresh_quest_state_for_quest(&mut self, quest_id: &str) {
        self.refresh_active_quest_state_inner();
        if self.quest_digests.is_empty() && !self.projects.is_empty() {
            self.refresh_quest_digests();
        } else {
            self.refresh_quest_digest_by_id(quest_id);
        }
    }

    /// Resolves the `quest_id` owning `session_id` from in-memory caches or SQLite.
    pub(super) fn session_quest_id(&self, session_id: &str) -> Option<String> {
        self.sessions
            .iter()
            .find(|s| s.id == session_id)
            .and_then(|s| s.quest_id.clone())
            .or_else(|| {
                self.active_session_meta
                    .get(session_id)
                    .and_then(|s| s.quest_id.clone())
            })
            .or_else(|| {
                self.storage
                    .get_session(session_id)
                    .ok()
                    .flatten()
                    .and_then(|s| s.quest_id)
            })
    }

    /// Refreshes active quest state and updates only the digest of the Quest associated with
    /// `session_id` (falling back to `refresh_active_quest_state` when unknown).
    pub(super) fn refresh_quest_state_for_session(&mut self, session_id: &str) {
        if let Some(qid) = self.session_quest_id(session_id) {
            self.refresh_quest_state_for_quest(&qid);
        } else {
            self.refresh_active_quest_state();
        }
    }

    /// Refreshes only the active quest's state without rebuilding cross-project digests.
    /// Used on session switches where Quest history across other projects has not changed.
    pub(super) fn refresh_active_quest_state_for_selection(&mut self) {
        self.refresh_active_quest_state_inner();
    }

    fn refresh_active_quest_state_inner(&mut self) {
        let Some(pid) = self.selected_project_id.clone() else {
            self.quest_ui.active_quest_id = None;
            self.quest_ui.latest_plan = None;
            self.quest_ui.questions.clear();
            self.quest_ui.latest_run = None;
            self.quest_ui.run_members.clear();
            self.quest_ui.run_tasks.clear();
            self.quest_ui.run_attempts.clear();
            self.quest_ui.pending_leader_events.clear();
            self.quest_ui.run_instructions.clear();
            if self.active_view == super::MainView::QuestBoard {
                self.refresh_quest_board_state();
            }
            return;
        };
        if let Ok(list) = self.storage.list_quests(&pid) {
            self.quests = list;
        }
        let active_qid = self
            .current_session()
            .and_then(|s| s.quest_id.clone())
            .or_else(|| self.selected_quest_filter.clone());

        self.quest_ui.active_quest_id = active_qid.clone();
        let Some(qid) = active_qid else {
            self.quest_ui.latest_plan = None;
            self.quest_ui.questions.clear();
            self.quest_ui.latest_run = None;
            self.quest_ui.run_members.clear();
            self.quest_ui.run_tasks.clear();
            self.quest_ui.run_attempts.clear();
            self.quest_ui.pending_leader_events.clear();
            self.quest_ui.run_instructions.clear();
            if self.active_view == super::MainView::QuestBoard {
                self.refresh_quest_board_state();
            }
            return;
        };

        let latest_plan = self
            .storage
            .get_latest_quest_plan(&qid, &pid)
            .ok()
            .flatten();
        let questions = self
            .storage
            .list_quest_questions(&qid, &pid)
            .unwrap_or_default();
        let latest_run = self.storage.get_latest_quest_run(&qid, &pid).ok().flatten();
        let (run_members, run_tasks, run_attempts, pending_leader_events, run_instructions) =
            if let Some(ref run) = latest_run {
                (
                    self.storage.list_party_members(&run.id).unwrap_or_default(),
                    self.storage.list_quest_tasks(&run.id).unwrap_or_default(),
                    self.storage.list_task_attempts(&run.id).unwrap_or_default(),
                    self.storage
                        .list_pending_leader_events(&run.id)
                        .unwrap_or_default(),
                    self.storage
                        .list_run_member_instructions(&run.id, true)
                        .unwrap_or_default(),
                )
            } else {
                (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new())
            };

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
        self.quest_ui.latest_plan = latest_plan;
        self.quest_ui.questions = questions;
        self.quest_ui.latest_run = latest_run;
        self.quest_ui.run_members = run_members;
        self.quest_ui.run_tasks = run_tasks;
        self.quest_ui.run_attempts = run_attempts;
        self.quest_ui.pending_leader_events = pending_leader_events;
        self.quest_ui.run_instructions = run_instructions;
        if self.active_view == super::MainView::QuestBoard {
            self.refresh_quest_board_state();
        }
    }

    /// Creates a new session bound as the Party Leader for `quest` and selects it.
    /// The leader session is always locked to `ApprovalMode::Plan` and `WorkdirMode::ReadOnly`
    /// (without taking worktree deletion ownership when `inherited_workdir` is provided)
    /// so it can inspect context directly while delegating all edits to approved Party Members.
    pub(super) fn create_quest_leader_session(
        &mut self,
        pid: &str,
        quest: &Quest,
        inherited_workdir: Option<same_core::SessionWorkdir>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Session> {
        let (mut provider_id, mut model, mut effort) = self
            .current_session()
            .map(|s| (s.provider_id.clone(), s.model.clone(), s.effort.clone()))
            .unwrap_or_else(|| (self.config.default_provider_id.clone(), None, None));
        let ws_providers = self.workspace_providers();
        let is_planning_compatible = |id: &str| {
            ws_providers.iter().find(|p| p.id == id).is_some_and(|p| {
                p.enabled && same_agent::AgentManager::provider_capabilities(p).supports_read_only
            })
        };
        if !is_planning_compatible(&provider_id) {
            let lang = self.config.language;
            if let Some(fallback) = ws_providers.iter().find(|p| {
                p.enabled && same_agent::AgentManager::provider_capabilities(p).supports_read_only
            }) {
                provider_id = fallback.id.clone();
                model = None;
                effort = None;
                self.note(
                    NoteKind::Info,
                    format!(
                        "{}: {}",
                        t(
                            lang,
                            "計画策定に対応したプロバイダへ自動切替しました",
                            "Switched Party Leader to a planning-compatible provider",
                        ),
                        fallback.name
                    ),
                );
            } else {
                self.note(
                    NoteKind::Warning,
                    t(
                        lang,
                        "Party Leader に必要な Read Only に対応するプロバイダを設定で有効にしてください。",
                        "Enable a provider that supports Read Only in Settings to create a Party Leader.",
                    ),
                );
                return None;
            }
        }
        let title = format!("Leader: {}", quest.title);
        match self.storage.create_session(
            pid,
            Some(&quest.id),
            &title,
            &provider_id,
            model.as_deref(),
        ) {
            Ok(mut sess) => {
                // Party Leader sessions are always locked to Read Only (ApprovalMode::Plan)
                // and ReadOnly workdir mode so the Leader never edits files directly.
                let _ = self
                    .storage
                    .set_session_approval_mode(&sess.id, Some(ApprovalMode::Plan));
                sess.approval_mode = Some(ApprovalMode::Plan);
                self.agent_manager
                    .set_session_mode(&sess.id, ApprovalMode::Plan);
                if effort.is_some() {
                    let _ = self.storage.set_session_effort(&sess.id, effort.as_deref());
                    sess.effort = effort;
                }
                let leader_workdir_path = inherited_workdir
                    .as_ref()
                    .filter(|w| !w.path.is_empty())
                    .map(|w| w.path.clone())
                    .or_else(|| {
                        // The Quest's root: the project folder, or for
                        // "No project" the Quest's own scratch folder (shared
                        // with its Party Members), recorded so the leader
                        // keeps it even if the Quest is later deleted.
                        self.project_by_id(pid).map(|p| {
                            let dir = Self::quest_root_dir(&p, &quest.id);
                            same_core::paths::simplify_path(&dir.to_string_lossy())
                        })
                    });
                if let Some(wd_path) = leader_workdir_path {
                    let branch = inherited_workdir
                        .as_ref()
                        .and_then(|w| w.branch_name.clone())
                        .or_else(|| self.cached_branch_for_path(std::path::Path::new(&wd_path)))
                        .or_else(|| same_core::current_branch(std::path::Path::new(&wd_path)));
                    let base_branch = inherited_workdir
                        .as_ref()
                        .and_then(|w| w.base_branch.clone())
                        .or_else(|| branch.clone());
                    let sw = same_core::SessionWorkdir {
                        session_id: sess.id.clone(),
                        mode: same_core::WorkdirMode::ReadOnly,
                        path: wd_path,
                        base_branch,
                        branch_name: branch,
                        is_worktree: false,
                        created_at: chrono::Utc::now(),
                    };
                    let _ = self.storage.upsert_session_workdir(&sw);
                    self.session_workdirs.insert(sess.id.clone(), sw);
                }
                if let Err(err) = self
                    .storage
                    .set_quest_leader_session(&quest.id, pid, &sess.id)
                {
                    let _ = self.storage.delete_session(&sess.id);
                    self.session_workdirs.remove(&sess.id);
                    self.note(NoteKind::Error, format!("{err:#}"));
                    return None;
                }
                let sid = sess.id.clone();
                self.sessions.insert(0, sess.clone());
                self.selected_quest_filter = Some(quest.id.clone());
                self.refresh_active_quest_state();
                self.select_session_inner(sid, true, window, cx);
                Some(sess)
            }
            Err(e) => {
                self.note(NoteKind::Error, format!("{e:#}"));
                None
            }
        }
    }

    /// Promotes a normal (non-quest) session into a new `Clarifying` Quest with a dedicated
    /// Party Leader session, carrying over structured context from the conversation.
    pub(super) fn promote_current_session_to_quest(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        let Some(session) = self.current_session() else {
            return;
        };
        if session.quest_id.is_some() || self.quest_ui.promoting_session_ids.contains(&session.id) {
            return;
        }
        let pid = session.project_id.clone();
        let title = {
            let t_str = self.session_title(session);
            if t_str.trim().is_empty() {
                t(lang, "新しいクエスト", "New Quest").to_string()
            } else {
                t_str
            }
        };
        let initial_request = self
            .messages
            .iter()
            .find(|m| m.role == same_core::MessageRole::User)
            .map(|m| ContextManager::sanitize_text(m.content.trim()))
            .unwrap_or_else(|| title.clone());

        let context_summary = if self.messages.is_empty() {
            String::new()
        } else {
            let root = self.current_workspace_root();
            let env = same_core::ContextEnvironment {
                workdir: root
                    .as_ref()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default(),
                branch: root.as_deref().and_then(same_core::current_branch),
                workdir_mode: self.session_workdir_mode(&session.id),
            };
            let sc = ContextManager::extract_structured_context(&self.messages, env);
            let mut lines = Vec::new();
            lines.push(format!(
                "Promoted from session '{}' ({})",
                title, session.id
            ));
            if !sc.objective.is_empty() {
                lines.push(format!("Objective hint: {}", sc.objective));
            }
            if !sc.decisions.is_empty() {
                lines.push("Decisions:".to_string());
                for d in sc.decisions.iter().take(6) {
                    lines.push(format!("- {d}"));
                }
            }
            if !sc.constraints.is_empty() {
                lines.push("Constraints:".to_string());
                for c in sc.constraints.iter().take(6) {
                    lines.push(format!("- {c}"));
                }
            }
            if !sc.artifacts.is_empty() {
                lines.push(format!(
                    "Artifacts / files: {}",
                    sc.artifacts
                        .iter()
                        .take(10)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            if !sc.pending_tasks.is_empty() {
                lines.push("Pending items:".to_string());
                for p in sc.pending_tasks.iter().take(6) {
                    lines.push(format!("- {p}"));
                }
            }
            ContextManager::sanitize_text(&lines.join("\n"))
        };

        let project = self.project_by_id(&pid);
        let scratch_root = project
            .as_ref()
            .filter(|p| p.scratch)
            .map(|p| std::path::PathBuf::from(&p.workdir));
        // A "No project" Quest works in its own folder, shared by its leader
        // and members; it starts as a copy of the session's folder (below),
        // so the session's own binding is not inherited.
        let inherited_workdir = if scratch_root.is_some() {
            None
        } else {
            self.session_workdirs
                .get(&session.id)
                .filter(|w| w.is_worktree || w.mode == same_core::WorkdirMode::ReadOnly)
                .cloned()
        };
        let source_dir = scratch_root
            .as_ref()
            .and_then(|_| self.effective_workdir_for_session(&session.id));

        let session_id = session.id.clone();
        let copy = scratch_root.clone().zip(source_dir).filter(|(root, src)| {
            src.starts_with(root) && src.as_path() != root.as_path() && src.is_dir()
        });
        let Some((root, src)) = copy else {
            if let Some(quest) =
                self.create_promoted_quest(&pid, &title, &initial_request, &context_summary)
            {
                self.finish_session_promotion(
                    &pid,
                    quest,
                    inherited_workdir,
                    scratch_root,
                    window,
                    cx,
                );
            }
            return;
        };
        // The session's folder may hold a checkout or dependencies: copy it
        // off the UI thread into a staging folder, and only then create the
        // Quest and move the copy in, so a half-made Quest never shows up and
        // a failed copy leaves nothing to undo.
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let staging = same_core::scratch::promotion_staging_dir(&root, now_secs);
        self.quest_ui
            .promoting_session_ids
            .insert(session_id.clone());
        let copying = {
            let staging = staging.clone();
            cx.background_executor().spawn(async move {
                let result = same_core::scratch::copy_dir_contents(&src, &staging);
                if result.is_err() {
                    let _ = std::fs::remove_dir_all(&staging);
                }
                result.err().map(|e| e.to_string())
            })
        };
        cx.spawn_in(window, async move |this, cx| {
            let copy_error = copying.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.quest_ui.promoting_session_ids.remove(&session_id);
                let lang = view.config.language;
                if let Some(e) = copy_error {
                    view.note(
                        NoteKind::Error,
                        format!(
                            "{}: {e}",
                            t(
                                lang,
                                "セッションのファイルをコピーできなかったため、クエストを作成しませんでした",
                                "Could not copy the session's files, so no Quest was created",
                            )
                        ),
                    );
                    cx.notify();
                    return;
                }
                // The leader joins this project's chats and takes over the
                // promoted chat's agent, model and effort: come back to both
                // if the user moved on meanwhile.
                if view.selected_project_id.as_deref() != Some(pid.as_str()) {
                    view.select_project(pid.clone(), window, cx);
                }
                if view.selected_session_id.as_deref() != Some(session_id.as_str())
                    && view.sessions.iter().any(|s| s.id == session_id)
                {
                    view.select_session(session_id.clone(), window, cx);
                }
                let Some(quest) =
                    view.create_promoted_quest(&pid, &title, &initial_request, &context_summary)
                else {
                    // A large copy takes a while to delete: not on the UI thread.
                    let staging = staging.clone();
                    cx.background_executor()
                        .spawn(async move {
                            let _ = std::fs::remove_dir_all(&staging);
                        })
                        .detach();
                    cx.notify();
                    return;
                };
                let quest_dir = same_core::scratch::scratch_quest_dir(&root, &quest.id);
                let moved = quest_dir
                    .parent()
                    .map_or(Ok(()), std::fs::create_dir_all)
                    .and_then(|_| std::fs::rename(&staging, &quest_dir));
                if let Err(e) = moved {
                    // A large copy takes a while to delete: not on the UI thread.
                    let staging = staging.clone();
                    cx.background_executor()
                        .spawn(async move {
                            let _ = std::fs::remove_dir_all(&staging);
                        })
                        .detach();
                    let undone = view.storage.delete_quest(&quest.id).is_ok();
                    view.note(
                        NoteKind::Error,
                        format!(
                            "{}: {e}",
                            if undone {
                                t(
                                    lang,
                                    "コピーしたファイルをクエストへ移せなかったため、クエストを作成しませんでした",
                                    "Could not move the copied files to the Quest, so no Quest was created",
                                )
                            } else {
                                t(
                                    lang,
                                    "コピーしたファイルをクエストへ移せませんでした。作成されたクエストを手動で削除してください",
                                    "Could not move the copied files to the Quest. Delete the new Quest manually",
                                )
                            }
                        ),
                    );
                    view.refresh_active_quest_state();
                    cx.notify();
                    return;
                }
                view.finish_session_promotion(
                    &pid,
                    quest,
                    inherited_workdir,
                    Some(root),
                    window,
                    cx,
                );
                cx.notify();
            });
        })
        .detach();
    }

    /// Creates the Quest a session is promoted to, reporting a failure.
    fn create_promoted_quest(
        &mut self,
        pid: &str,
        title: &str,
        initial_request: &str,
        context_summary: &str,
    ) -> Option<Quest> {
        match self
            .storage
            .create_quest_clarifying(pid, title, initial_request, context_summary)
        {
            Ok(quest) => Some(quest),
            Err(e) => {
                self.note(NoteKind::Error, format!("{e:#}"));
                None
            }
        }
    }

    /// Starts the Party Leader of a Quest promoted from a session (for a
    /// "No project" session, once its files were moved into the Quest's
    /// folder).
    fn finish_session_promotion(
        &mut self,
        pid: &str,
        quest: Quest,
        inherited_workdir: Option<same_core::SessionWorkdir>,
        scratch_root: Option<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        if self
            .create_quest_leader_session(pid, &quest, inherited_workdir, window, cx)
            .is_some()
        {
            self.quest_ui.inbox_open = true;
            self.note(
                NoteKind::Success,
                t(
                    lang,
                    "会話コンテキストを引き継いでクエストを作成しました",
                    "Created Quest with inherited conversation context",
                ),
            );
            let kickoff = t(
                lang,
                "引き継いだ会話コンテキストとプロジェクトの現状を確認したうえで、このクエストの本来の意図・設計思想・優先事項や制約について認識を合わせるための確認を行ってください。方向性が揃ったら実行計画案（quest_propose_plan）を作成してください。",
                "Review the inherited conversation context and current project state, then align with me on the underlying intent, design philosophy, priorities, and constraints for this Quest. Once aligned, propose an execution plan (quest_propose_plan).",
            )
            .to_string();
            self.prefill_prompt_input(kickoff, window, cx);
        } else {
            let _ = self.storage.delete_quest(&quest.id);
            if let Some(root) = scratch_root.as_deref() {
                let _ = same_core::scratch::remove_scratch_dir(
                    root,
                    same_core::scratch::SCRATCH_QUESTS_DIR,
                    &quest.id,
                );
            }
            self.refresh_active_quest_state();
        }
    }

    /// Hands over Party Leader authority to a brand-new session for `quest_id`.
    /// Old leader sessions are automatically rejected on mutating MCP calls.
    pub(super) fn handover_quest_leader(
        &mut self,
        quest_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        let Some(pid) = self.selected_project_id.clone() else {
            return;
        };
        let Some(quest) = self.quests.iter().find(|q| q.id == quest_id).cloned() else {
            return;
        };
        let any_quest_session_running = self
            .sessions
            .iter()
            .any(|s| s.quest_id.as_deref() == Some(quest_id) && self.is_session_running(&s.id));
        if any_quest_session_running {
            self.note(
                NoteKind::Warning,
                t(
                    lang,
                    "このクエストで実行中のセッションが終了してから Leader を交代してください",
                    "Stop all running sessions in this Quest before handing over the Party Leader",
                ),
            );
            return;
        }
        let inherited_workdir = quest.leader_session_id.as_deref().and_then(|old_lid| {
            self.session_workdirs
                .get(old_lid)
                .cloned()
                .or_else(|| self.storage.get_session_workdir(old_lid).ok().flatten())
                .filter(|w| !w.path.is_empty())
        });
        if self
            .create_quest_leader_session(&pid, &quest, inherited_workdir, window, cx)
            .is_some()
        {
            self.note(
                NoteKind::Success,
                t(
                    lang,
                    "Party Leader を新しいセッションへ交代しました（旧セッションの変更操作は無効化されます）",
                    "Handed over Party Leader to a new session (old session mutations are now blocked)",
                ),
            );
        }
    }

    pub(super) fn approve_active_quest_plan(
        &mut self,
        quest_id: &str,
        plan_id: &str,
        expected_revision: i64,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        let Some(pid) = self.active_quest_scope_project_id() else {
            return;
        };
        let members = self
            .quest_ui
            .draft_members_by_plan
            .get(plan_id)
            .filter(|m| !m.is_empty())
            .cloned();
        match self
            .storage
            .approve_quest_plan(quest_id, &pid, plan_id, expected_revision, members)
        {
            Ok((_quest, approved_plan)) => {
                self.quest_ui.draft_members_by_plan.remove(plan_id);
                self.refresh_active_quest_state();
                self.note(
                    NoteKind::Success,
                    format!(
                        "{} (v{})",
                        t(
                            lang,
                            "計画を承認しました（実行準備完了）",
                            "Plan approved (ready for execution)",
                        ),
                        approved_plan.revision
                    ),
                );
                cx.notify();
            }
            Err(err) => {
                self.refresh_active_quest_state();
                self.note(NoteKind::Warning, format!("{err:#}"));
                cx.notify();
            }
        }
    }

    pub(super) fn request_plan_revision(
        &mut self,
        quest_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        let leader_sid = self
            .quests
            .iter()
            .find(|q| q.id == quest_id)
            .and_then(|q| q.leader_session_id.clone());
        let Some(leader_sid) = leader_sid else {
            self.note(
                NoteKind::Warning,
                t(
                    lang,
                    "このクエストに有効な Party Leader セッションがありません（「Leader 交代」で作成してください）",
                    "No active Party Leader session is assigned to this quest (use Handover Leader)",
                ),
            );
            return;
        };
        if self.selected_session_id.as_deref() != Some(leader_sid.as_str()) {
            if self.sessions.iter().any(|s| s.id == leader_sid) {
                self.select_session(leader_sid, window, cx);
            } else {
                self.note(
                    NoteKind::Warning,
                    t(
                        lang,
                        "現在の Party Leader セッションが見つかりません（「Leader 交代」で再任命してください）",
                        "Active Party Leader session not found (use Handover Leader to appoint a new one)",
                    ),
                );
                return;
            }
        }
        let prefix = t(
            lang,
            "計画の修正を依頼します: ",
            "Please revise the proposed plan: ",
        )
        .to_string();
        let existing = self.prompt_input.read(cx).value().to_string();
        let next_value = if existing.trim().is_empty() {
            prefix
        } else if existing.starts_with(&prefix) {
            existing
        } else {
            format!("{prefix}{existing}")
        };
        self.prompt_input.update(cx, |s, cx| {
            s.set_value(next_value, window, cx);
            s.focus(window, cx);
        });
    }

    pub(super) fn answer_quest_question_ui(
        &mut self,
        question_id: &str,
        answer: String,
        cx: &mut Context<Self>,
    ) {
        let Some(pid) = self.active_quest_scope_project_id() else {
            return;
        };
        match self
            .storage
            .answer_quest_question(question_id, &pid, &answer)
        {
            Ok(_) => {
                if self.quest_ui.answering_question_id.as_deref() == Some(question_id) {
                    self.quest_ui.answering_question_id = None;
                }
                if self.quest_board_ui.answering_question_id.as_deref() == Some(question_id) {
                    self.quest_board_ui.answering_question_id = None;
                }
                self.refresh_active_quest_state();
                cx.notify();
            }
            Err(err) => self.note(NoteKind::Warning, format!("{err:#}")),
        }
    }

    pub(super) fn dismiss_quest_question_ui(&mut self, question_id: &str, cx: &mut Context<Self>) {
        let Some(pid) = self.active_quest_scope_project_id() else {
            return;
        };
        match self.storage.dismiss_quest_question(question_id, &pid) {
            Ok(_) => {
                if self.quest_ui.answering_question_id.as_deref() == Some(question_id) {
                    self.quest_ui.answering_question_id = None;
                }
                if self.quest_board_ui.answering_question_id.as_deref() == Some(question_id) {
                    self.quest_board_ui.answering_question_id = None;
                }
                self.refresh_active_quest_state();
                cx.notify();
            }
            Err(err) => self.note(NoteKind::Warning, format!("{err:#}")),
        }
    }

    /// Submits the free-text answer typed in the chat Quest panel (Send button or Enter).
    pub(super) fn submit_panel_question_answer(&mut self, cx: &mut Context<Self>) {
        let Some(qid) = self.quest_ui.answering_question_id.clone() else {
            return;
        };
        let val = self
            .quest_ui
            .question_answer_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if !val.is_empty() {
            self.answer_quest_question_ui(&qid, val, cx);
        }
    }

    /// Submits the free-text answer typed on the Quest Board (Send button or Enter).
    pub(super) fn submit_board_question_answer(&mut self, cx: &mut Context<Self>) {
        let Some(qid) = self.quest_board_ui.answering_question_id.clone() else {
            return;
        };
        let val = self
            .quest_board_ui
            .question_answer_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if !val.is_empty() {
            self.answer_quest_question_ui(&qid, val, cx);
            self.refresh_quest_board_state();
            cx.notify();
        }
    }

    /// Escape handling for Quest inline editors: closes a pending confirmation or an
    /// open free-text answer box. Returns `true` when something was closed.
    pub(super) fn dismiss_quest_inline_editors(&mut self) -> bool {
        if self.quest_ui.pending_confirm.take().is_some() {
            return true;
        }
        // Only the surface on screen: a hidden answer box must not swallow Esc.
        match self.active_view {
            super::MainView::QuestBoard => {
                self.quest_board_ui.answering_question_id.take().is_some()
            }
            super::MainView::Chat => self.quest_ui.answering_question_id.take().is_some(),
            _ => false,
        }
    }

    /// Runs the destructive operation the user just confirmed.
    fn execute_pending_quest_confirm(&mut self, cx: &mut Context<Self>) {
        let Some(confirm) = self.quest_ui.pending_confirm.take() else {
            return;
        };
        match confirm {
            PendingQuestConfirm::CancelRun { run_id, .. } => {
                self.cancel_quest_run_execution(&run_id, None, cx);
                if self.active_view == super::MainView::QuestBoard {
                    self.refresh_quest_board_state();
                }
            }
            PendingQuestConfirm::AllFullAccess { plan_id, .. } => {
                self.set_all_draft_members_full_access(&plan_id);
            }
        }
        cx.notify();
    }

    /// Inline confirmation strip for [`PendingQuestConfirm`]; rendered by both the chat
    /// Quest panel and the Quest Board directly beneath their headers.
    pub(super) fn render_quest_confirm_banner(
        &self,
        displayed_quest_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let confirm = self
            .quest_ui
            .pending_confirm
            .as_ref()
            .filter(|c| c.quest_id() == displayed_quest_id)?;
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let (message, action) = match confirm {
            PendingQuestConfirm::CancelRun { .. } => (
                t(
                    lang,
                    "クエスト実行を中止しますか？実行中のメンバーは停止されます（Worktree は保持されます）。",
                    "Cancel this Quest run? Active members will be stopped (worktrees are preserved).",
                ),
                t(lang, "実行を中止", "Cancel Run"),
            ),
            PendingQuestConfirm::AllFullAccess { .. } => (
                t(
                    lang,
                    "編成案の全メンバーを Full Access（全操作を自動承認）にしますか？計画の承認は引き続き必要です。",
                    "Set every proposed member to Full Access (all actions auto-approved)? The plan still needs your approval.",
                ),
                t(lang, "Full Access にする", "Set Full Access"),
            ),
        };
        Some(
            div()
                .h_flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_4()
                .py_1p5()
                .bg(status_surface(status_red()))
                .border_y_1()
                .border_color(status_border(status_red()))
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1p5()
                        .min_w_0()
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .xsmall()
                                .text_color(status_red()),
                        )
                        .child(
                            div()
                                .text_body()
                                .text_color(theme.foreground)
                                .child(message),
                        ),
                )
                .child(
                    div()
                        .h_flex()
                        .gap_1()
                        .flex_shrink_0()
                        .child(
                            Button::new("quest-confirm-dismiss")
                                .xsmall()
                                .ghost()
                                .label(label_close(lang))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.quest_ui.pending_confirm = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("quest-confirm-execute")
                                .xsmall()
                                .danger()
                                .label(action)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.execute_pending_quest_confirm(cx);
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    /// The single context-dependent primary header button (see [`primary_action_for`]).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_quest_primary_button(
        &self,
        id: &'static str,
        quest: &Quest,
        run: Option<&QuestRun>,
        action: QuestPrimaryAction,
        busy: bool,
        from_board: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.config.language;
        let qid = quest.id.clone();
        let rid = run.map(|r| r.id.clone()).unwrap_or_default();
        let disabled = match action {
            QuestPrimaryAction::Start | QuestPrimaryAction::ReviewClear => busy,
            QuestPrimaryAction::Pausing => true,
            QuestPrimaryAction::Pause | QuestPrimaryAction::Resume => false,
        };
        Button::new(id)
            .xsmall()
            .when(
                matches!(
                    action,
                    QuestPrimaryAction::Pause | QuestPrimaryAction::Pausing
                ),
                |b| b.outline(),
            )
            .when(
                !matches!(
                    action,
                    QuestPrimaryAction::Pause | QuestPrimaryAction::Pausing
                ),
                |b| b.primary(),
            )
            .disabled(disabled)
            .icon(action.icon())
            .label(action.label(lang))
            .on_click(cx.listener(move |this, _, window, cx| {
                match action {
                    QuestPrimaryAction::Start => this.start_quest_execution(&qid, cx),
                    QuestPrimaryAction::Pause => this.pause_quest_execution(&rid, cx),
                    QuestPrimaryAction::Pausing => {}
                    QuestPrimaryAction::Resume => this.resume_quest_execution(&rid, cx),
                    QuestPrimaryAction::ReviewClear => {
                        this.open_quest_clear_confirmation(&qid, window, cx)
                    }
                }
                if from_board {
                    this.refresh_quest_board_state();
                }
                cx.notify();
            }))
            .into_any_element()
    }

    /// "⋯" menu holding secondary Quest operations (cancel run, memory extraction,
    /// inheritance, Leader handover). Cancel only arms a confirmation.
    pub(super) fn render_quest_more_menu(
        &self,
        id: &'static str,
        quest: &Quest,
        run: Option<&QuestRun>,
        busy: bool,
        from_board: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.config.language;
        let view = cx.entity().downgrade();
        let qid = quest.id.clone();
        let pid = quest.project_id.clone();
        let quest_id_cancel = quest.id.clone();
        let cancel_run_id = run
            .filter(|_| run_is_cancellable(run))
            .map(|r| r.id.clone());
        let can_extract = quest.status == QuestStatus::Completed
            && self.is_project_memory_enabled(&quest.project_id);
        let extracting = self.quest_ui.consolidating_quest_ids.contains(&quest.id);
        let can_inherit = from_board
            || matches!(
                quest.status,
                QuestStatus::Completed | QuestStatus::Paused | QuestStatus::AwaitingCompletion
            );
        let can_handover = !from_board;
        Button::new(id)
            .xsmall()
            .ghost()
            .icon(IconName::Ellipsis)
            .tooltip(label_more_actions(lang))
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu;
                if can_extract {
                    let v = view.clone();
                    let (pid, qid) = (pid.clone(), qid.clone());
                    menu = menu.item(
                        PopupMenuItem::new(label_extract_memory(lang, extracting))
                            .disabled(extracting)
                            .on_click(move |_, _, cx| {
                                let _ = v.update(cx, |this, cx| {
                                    this.start_quest_memory_consolidation(
                                        pid.clone(),
                                        qid.clone(),
                                        false,
                                        cx,
                                    );
                                });
                            }),
                    );
                }
                if can_inherit {
                    let v = view.clone();
                    let qid = qid.clone();
                    menu = menu.item(PopupMenuItem::new(label_inherit(lang)).on_click(
                        move |_, window, cx| {
                            let _ = v.update(cx, |this, cx| {
                                this.open_quest_inherit_modal(&qid, window, cx);
                            });
                        },
                    ));
                }
                if can_handover {
                    let v = view.clone();
                    let qid = qid.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label_handover_leader(lang))
                            .disabled(busy)
                            .on_click(move |_, window, cx| {
                                let _ = v.update(cx, |this, cx| {
                                    this.handover_quest_leader(&qid, window, cx);
                                    cx.notify();
                                });
                            }),
                    );
                }
                if let Some(run_id) = cancel_run_id.clone() {
                    let v = view.clone();
                    let quest_id_cancel = quest_id_cancel.clone();
                    menu =
                        menu.separator()
                            .item(PopupMenuItem::new(label_cancel_run(lang)).on_click(
                                move |_, _, cx| {
                                    let run_id = run_id.clone();
                                    let quest_id = quest_id_cancel.clone();
                                    let _ = v.update(cx, |this, cx| {
                                        this.quest_ui.pending_confirm =
                                            Some(PendingQuestConfirm::CancelRun {
                                                quest_id,
                                                run_id,
                                            });
                                        cx.notify();
                                    });
                                },
                            ));
                }
                menu
            })
            .into_any_element()
    }

    /// "⋯" menu on a proposed plan's roster. "All Full Access" widens every
    /// member's permissions, so it only arms a confirmation.
    pub(super) fn render_plan_more_menu(
        &self,
        id: gpui::SharedString,
        plan: &QuestPlan,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.config.language;
        let plan_id = plan.id.clone();
        let quest_id = plan.quest_id.clone();
        let view = cx.entity().downgrade();
        Button::new(id)
            .xsmall()
            .ghost()
            .icon(IconName::Ellipsis)
            .tooltip(label_more_actions(lang))
            .dropdown_menu(move |menu, _, _| {
                let v = view.clone();
                let plan_id = plan_id.clone();
                let quest_id = quest_id.clone();
                menu.item(
                    PopupMenuItem::new(label_all_full_access(lang))
                        .icon(Icon::new(LucideIcon::Zap))
                        .on_click(move |_, _, cx| {
                            let (plan_id, quest_id) = (plan_id.clone(), quest_id.clone());
                            let _ = v.update(cx, |this, cx| {
                                this.quest_ui.pending_confirm =
                                    Some(PendingQuestConfirm::AllFullAccess { quest_id, plan_id });
                                cx.notify();
                            });
                        }),
                )
            })
            .into_any_element()
    }

    /// One open Party Leader question: the question text, its options as the main
    /// buttons (the first, recommended option is primary), a secondary free-text
    /// reply (Enter sends, Esc closes) and "Skip" as a quiet text link.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_question_row(
        &self,
        id_prefix: &'static str,
        idx: usize,
        q: &QuestQuestion,
        is_answering: bool,
        answer_input: &Entity<InputState>,
        from_board: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let id = |suffix: &str, n: usize| {
            gpui::ElementId::Name(format!("{id_prefix}-{suffix}-{idx}-{n}").into())
        };
        let mut row = div()
            .v_flex()
            .gap_1p5()
            .p_2()
            .rounded_sm()
            .bg(theme.background)
            .border_1()
            .border_color(theme.border)
            .child(
                div()
                    .h_flex()
                    .items_start()
                    .gap_1p5()
                    .child(
                        Icon::new(LucideIcon::CircleQuestionMark)
                            .xsmall()
                            .text_color(status_amber()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_body()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(q.question.clone()),
                    ),
            );

        if !q.options.is_empty() {
            let mut opts_row = div().h_flex().flex_wrap().gap_1();
            for (opt_idx, opt) in q.options.iter().enumerate() {
                let qid_opt = q.id.clone();
                let opt_val = opt.clone();
                opts_row = opts_row.child(
                    Button::new(id("opt", opt_idx))
                        .xsmall()
                        .when(opt_idx == 0, |b| b.primary())
                        .when(opt_idx > 0, |b| b.outline())
                        .label(opt.clone())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.answer_quest_question_ui(&qid_opt, opt_val.clone(), cx);
                            if from_board {
                                this.refresh_quest_board_state();
                            }
                            cx.notify();
                        })),
                );
            }
            row = row.child(opts_row);
        }

        let qid_toggle = q.id.clone();
        let qid_dismiss = q.id.clone();
        let toggle_answer = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            let slot = if from_board {
                &mut this.quest_board_ui.answering_question_id
            } else {
                &mut this.quest_ui.answering_question_id
            };
            if slot.as_deref() == Some(qid_toggle.as_str()) {
                *slot = None;
            } else {
                *slot = Some(qid_toggle.clone());
                let input = if from_board {
                    this.quest_board_ui.question_answer_input.clone()
                } else {
                    this.quest_ui.question_answer_input.clone()
                };
                input.update(cx, |s, cx| {
                    s.set_value("", window, cx);
                    s.focus(window, cx);
                });
            }
            cx.notify();
        };

        if is_answering {
            row = row.child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_1()
                    .child(div().flex_1().child(Input::new(answer_input).xsmall()))
                    .child(
                        Button::new(id("submit", 0))
                            .xsmall()
                            .primary()
                            .label(label_send(lang))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if from_board {
                                    this.submit_board_question_answer(cx);
                                } else {
                                    this.submit_panel_question_answer(cx);
                                }
                            })),
                    )
                    .child(
                        Button::new(id("close", 0))
                            .xsmall()
                            .ghost()
                            .label(label_close(lang))
                            .tooltip("Esc")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                toggle_answer(this, window, cx);
                            })),
                    ),
            );
        } else {
            row = row.child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new(id("reply", 0))
                            .xsmall()
                            .when(q.options.is_empty(), |b| b.outline())
                            .when(!q.options.is_empty(), |b| b.ghost())
                            .label(t(lang, "自由回答…", "Reply…"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                toggle_answer(this, window, cx);
                            })),
                    )
                    .child(
                        Button::new(id("skip", 0))
                            .xsmall()
                            .link()
                            .label(label_skip(lang))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.dismiss_quest_question_ui(&qid_dismiss, cx);
                                if from_board {
                                    this.refresh_quest_board_state();
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        row.into_any_element()
    }

    pub(super) fn cycle_draft_member_provider(&mut self, plan_id: &str, member_idx: usize) {
        let ids: Vec<String> = self
            .workspace_providers()
            .into_iter()
            .filter(|p| p.enabled)
            .map(|p| p.id)
            .collect();
        if ids.is_empty() {
            return;
        }
        let Some(members) = self.quest_ui.draft_members_by_plan.get_mut(plan_id) else {
            return;
        };
        let Some(member) = members.get_mut(member_idx) else {
            return;
        };
        let next = match member.provider_id.as_deref() {
            None => Some(ids[0].clone()),
            Some(cur) => match ids.iter().position(|id| id == cur) {
                Some(pos) if pos + 1 < ids.len() => Some(ids[pos + 1].clone()),
                _ => None,
            },
        };
        if member.provider_id != next {
            member.provider_id = next;
            // Clear model override so an incompatible model from the previous provider is not frozen on approval.
            member.model = None;
        }
    }

    pub(super) fn cycle_draft_member_approval_mode(&mut self, plan_id: &str, member_idx: usize) {
        let Some(members) = self.quest_ui.draft_members_by_plan.get_mut(plan_id) else {
            return;
        };
        let Some(member) = members.get_mut(member_idx) else {
            return;
        };
        member.approval_mode = next_approval_mode(member.approval_mode);
    }

    /// Sets every editable draft member in `plan_id` to `ApprovalMode::FullAccess` in one click
    /// so users can let the party work freely without per-command confirmation prompts.
    pub(super) fn set_all_draft_members_full_access(&mut self, plan_id: &str) {
        let Some(members) = self.quest_ui.draft_members_by_plan.get_mut(plan_id) else {
            return;
        };
        for member in members.iter_mut() {
            member.approval_mode = Some(ApprovalMode::FullAccess);
        }
    }

    /// The Quest strip above the chat feed whenever the active session belongs to a
    /// Quest: one fixed-height row (status dot, title, progress, blocked count,
    /// "needs action" toggle, one primary button, Board, ⋯) plus, when opened, a
    /// bounded "needs action" inbox. Definition, plan details and the run monitor
    /// live on the Quest Board, so the chat never gets a nested scroll area here.
    pub(super) fn render_quest_panel(
        &self,
        session: &Session,
        running: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.is_quest_enabled() {
            return None;
        }
        let qid = session.quest_id.as_deref()?;
        let quest = self.quests.iter().find(|q| q.id == qid)?.clone();
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let cache_matches = self.quest_ui.active_quest_id.as_deref() == Some(qid);
        let cached_questions: &[QuestQuestion] = if cache_matches {
            &self.quest_ui.questions
        } else {
            &[]
        };
        let cached_plan: Option<&QuestPlan> = if cache_matches {
            self.quest_ui
                .latest_plan
                .as_ref()
                .filter(|p| p.quest_id == qid)
        } else {
            None
        };
        let cached_run: Option<&QuestRun> = if cache_matches {
            self.quest_ui
                .latest_run
                .as_ref()
                .filter(|r| r.quest_id == qid)
        } else {
            None
        };
        let run_tasks: &[QuestTaskRuntime] = if cached_run.is_some() {
            &self.quest_ui.run_tasks
        } else {
            &[]
        };
        let progress = quest_task_progress(run_tasks);
        let inbox = self.quest_inbox_items(&quest, cached_questions, cached_plan);
        let inbox_count = inbox.len();
        let inbox_open = self.quest_ui.inbox_open && inbox_count > 0;

        let status_color: gpui::Hsla = match quest.status {
            QuestStatus::Approved | QuestStatus::Completed => status_green().into(),
            QuestStatus::AwaitingApproval | QuestStatus::AwaitingCompletion => {
                status_amber().into()
            }
            QuestStatus::Archived | QuestStatus::Paused => theme.muted_foreground,
            _ => accent_text().into(),
        };
        let status_label = quest_status_badge_label(quest.status, lang).to_string();

        let qid_open_board = quest.id.clone();
        let primary_action = primary_action_for(&quest, cached_run);
        let any_quest_session_running = self
            .sessions
            .iter()
            .any(|s| s.quest_id.as_deref() == Some(qid) && self.is_session_running(&s.id));
        let busy = running || any_quest_session_running;

        let strip = div()
            .id("quest-strip")
            .h_flex()
            .flex_shrink_0()
            .h(px(QUEST_STRIP_HEIGHT))
            .items_center()
            .gap_2()
            .px_3()
            .child(
                div()
                    .id("quest-strip-status")
                    .flex_shrink_0()
                    .size(px(8.0))
                    .rounded_full()
                    .bg(status_color)
                    .tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(status_label.clone())
                            .build(window, cx)
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(quest.title.clone()),
            )
            .when_some(progress, |el, (done, total, _)| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!("{done}/{total}")),
                )
            })
            .when_some(progress.filter(|p| p.2 > 0), |el, (_, _, stuck)| {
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
            .when(inbox_count > 0, |el| {
                el.child(
                    Button::new("quest-strip-inbox-toggle")
                        .xsmall()
                        .warning()
                        .label(format!(
                            "{} {inbox_count}",
                            t(lang, "要対応", "Needs action")
                        ))
                        .icon(if inbox_open {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.quest_ui.inbox_open = !this.quest_ui.inbox_open;
                            cx.notify();
                        })),
                )
            })
            .when_some(
                primary_action.filter(|a| a.shown_in_header()),
                |el, action| {
                    el.child(self.render_quest_primary_button(
                        "quest-primary-action-btn",
                        &quest,
                        cached_run,
                        action,
                        busy,
                        false,
                        cx,
                    ))
                },
            )
            .child(
                Button::new("quest-panel-open-board-btn")
                    .xsmall()
                    .ghost()
                    .label(t(lang, "ボード", "Board"))
                    .tooltip(t(
                        lang,
                        "クエストボードで定義・計画・実行状況を見る",
                        "Open the Quest Board for definition, plan and run details",
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_quest_board(Some(qid_open_board.clone()), None);
                        cx.notify();
                    })),
            )
            .child(self.render_quest_more_menu(
                "quest-panel-more-menu",
                &quest,
                cached_run,
                busy,
                false,
                cx,
            ));

        let mut panel = div()
            .v_flex()
            .flex_shrink_0()
            .bg(theme.sidebar)
            .border_b_1()
            .border_color(theme.border)
            .child(strip);

        if let Some(banner) = self.render_quest_confirm_banner(&quest.id, cx) {
            panel = panel.child(banner);
        }

        if inbox_open {
            panel = panel.child(self.render_quest_inbox(&quest, &inbox, busy, cx));
        }

        Some(panel.into_any_element())
    }

    /// Everything on this Quest waiting for the user, in priority order.
    pub(super) fn quest_inbox_items(
        &self,
        quest: &Quest,
        questions: &[QuestQuestion],
        plan: Option<&QuestPlan>,
    ) -> Vec<QuestInboxItem> {
        let priority = compute_quest_priority_summary(quest, questions, plan);
        let mut items = Vec::new();
        if priority.needs_completion_confirmation {
            items.push(QuestInboxItem::Completion);
        }
        if priority.has_pending_plan_approval {
            if let Some(p) = plan {
                items.push(QuestInboxItem::PlanApproval {
                    revision: p.revision,
                    member_proposal: p.summary.starts_with("[Member Proposal]"),
                });
            }
        }
        let quest_session = |sid: &str| {
            self.sessions
                .iter()
                .find(|s| s.id == sid && s.quest_id.as_deref() == Some(quest.id.as_str()))
        };
        for req in &self.pending_permissions {
            if let Some(s) = quest_session(&req.session_id) {
                items.push(QuestInboxItem::Permission {
                    session_id: s.id.clone(),
                    session_title: s.title.clone(),
                    title: req.title.clone(),
                });
            }
        }
        for p in &self.pending_inputs {
            if let Some(s) = quest_session(&p.request.session_id) {
                let first = p
                    .request
                    .questions
                    .first()
                    .map(|q| q.question.clone())
                    .unwrap_or_default();
                items.push(QuestInboxItem::UserInput {
                    session_id: s.id.clone(),
                    session_title: s.title.clone(),
                    question: first,
                });
            }
        }
        for q in questions
            .iter()
            .filter(|q| q.status == QuestQuestionStatus::Open)
        {
            items.push(QuestInboxItem::Question {
                question_id: q.id.clone(),
                text: q.question.clone(),
            });
        }
        items
    }

    /// The "needs action" inbox: one line per item with its one primary button.
    /// Buttons only navigate to the existing review surfaces (plan review,
    /// Quest Clear confirmation, the permission card in its session), so no
    /// approval gate is skipped from here.
    fn render_quest_inbox(
        &self,
        quest: &Quest,
        items: &[QuestInboxItem],
        busy: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let current_sid = self.selected_session_id.clone();
        let rows = items.iter().enumerate().map(|(ix, item)| {
            let (icon, color, summary, button): (Icon, gpui::Hsla, String, Button) = match item {
                QuestInboxItem::Completion => {
                    let qid = quest.id.clone();
                    (
                        Icon::new(IconName::CircleCheck),
                        status_green().into(),
                        t(
                            lang,
                            "完了確認待ち — 成果物と成功条件を確認してください",
                            "Awaiting completion — review deliverables and criteria",
                        )
                        .to_string(),
                        Button::new(("quest-inbox-btn", ix))
                            .primary()
                            .disabled(busy)
                            .label(label_review_clear(lang))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_quest_clear_confirmation(&qid, window, cx);
                                cx.notify();
                            })),
                    )
                }
                QuestInboxItem::PlanApproval {
                    revision,
                    member_proposal,
                } => {
                    let qid = quest.id.clone();
                    let what = if *member_proposal {
                        t(
                            lang,
                            "メンバー / 権限変更の提案",
                            "Member / permission proposal",
                        )
                    } else {
                        t(lang, "計画の承認待ち", "Plan awaiting approval")
                    };
                    (
                        Icon::new(LucideIcon::Zap),
                        status_amber().into(),
                        format!("{what} (v{revision})"),
                        Button::new(("quest-inbox-btn", ix))
                            .primary()
                            .label(t(lang, "確認して承認…", "Review & Approve…"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_plan_review(&qid);
                                cx.notify();
                            })),
                    )
                }
                QuestInboxItem::Permission {
                    session_id,
                    session_title,
                    title,
                } => {
                    let here = current_sid.as_deref() == Some(session_id.as_str());
                    let sid = session_id.clone();
                    (
                        Icon::new(LucideIcon::Lock),
                        status_amber().into(),
                        format!(
                            "{}: {title} — {session_title}",
                            t(lang, "権限要求", "Permission")
                        ),
                        Button::new(("quest-inbox-btn", ix))
                            .primary()
                            .disabled(here)
                            .label(if here {
                                t(lang, "下のカードで回答", "Answer below")
                            } else {
                                t(lang, "開く", "Open")
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select_session(sid.clone(), window, cx);
                                cx.notify();
                            })),
                    )
                }
                QuestInboxItem::UserInput {
                    session_id,
                    session_title,
                    question,
                } => {
                    let here = current_sid.as_deref() == Some(session_id.as_str());
                    let sid = session_id.clone();
                    (
                        Icon::new(LucideIcon::CircleQuestionMark),
                        status_amber().into(),
                        format!(
                            "{}: {question} — {session_title}",
                            t(lang, "入力待ち", "Input needed")
                        ),
                        Button::new(("quest-inbox-btn", ix))
                            .primary()
                            .disabled(here)
                            .label(if here {
                                t(lang, "下のカードで回答", "Answer below")
                            } else {
                                t(lang, "開く", "Open")
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select_session(sid.clone(), window, cx);
                                cx.notify();
                            })),
                    )
                }
                QuestInboxItem::Question { question_id, text } => {
                    let qid = quest.id.clone();
                    let question_id = question_id.clone();
                    (
                        Icon::new(LucideIcon::CircleQuestionMark),
                        status_amber().into(),
                        format!("{}: {text}", t(lang, "質問", "Question")),
                        Button::new(("quest-inbox-btn", ix))
                            .primary()
                            .label(t(lang, "回答…", "Answer…"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                // The Board's Leader tab shows the question's answer card.
                                this.open_quest_board(Some(qid.clone()), None);
                                this.open_board_question(&question_id, window, cx);
                                cx.notify();
                            })),
                    )
                }
            };
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .min_h(px(28.0))
                .child(icon.small().text_color(color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(summary),
                )
                .child(button.xsmall())
        });

        div()
            .id("quest-inbox")
            .v_flex()
            .gap_0p5()
            .px_3()
            .py_1()
            .max_h(px(QUEST_INBOX_MAX_HEIGHT))
            .overflow_y_scroll()
            .bg(theme.background)
            .border_t_1()
            .border_color(theme.border)
            .children(rows)
            .into_any_element()
    }
}

/// One line of the Quest "needs action" inbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum QuestInboxItem {
    Completion,
    PlanApproval {
        revision: i64,
        member_proposal: bool,
    },
    Permission {
        session_id: String,
        session_title: String,
        title: String,
    },
    UserInput {
        session_id: String,
        session_title: String,
        question: String,
    },
    Question {
        question_id: String,
        text: String,
    },
}

/// `(completed, total, stuck)` over the run's tasks (cancelled ones excluded);
/// `None` when there is no run yet.
pub(super) fn quest_task_progress(tasks: &[QuestTaskRuntime]) -> Option<(usize, usize, usize)> {
    let live: Vec<_> = tasks
        .iter()
        .filter(|t| t.status != QuestTaskStatus::Cancelled)
        .collect();
    if live.is_empty() {
        return None;
    }
    let done = live
        .iter()
        .filter(|t| t.status == QuestTaskStatus::Completed)
        .count();
    let stuck = live
        .iter()
        .filter(|t| {
            matches!(
                t.status,
                QuestTaskStatus::Blocked | QuestTaskStatus::Failed | QuestTaskStatus::Interrupted
            )
        })
        .count();
    Some((done, live.len(), stuck))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn sample_quest(status: QuestStatus) -> Quest {
        let now = Utc::now();
        Quest {
            id: "q1".into(),
            project_id: "p1".into(),
            title: "Test Quest".into(),
            goal: "Ship it".into(),
            instructions: String::new(),
            initial_request: String::new(),
            background: String::new(),
            success_criteria: vec![],
            constraints: vec![],
            context_summary: String::new(),
            context_sources: vec![],
            leader_session_id: Some("s1".into()),
            approved_plan_id: None,
            parent_quest_id: None,
            inherited_fields: vec![],
            status,
            pinned: false,
            created_at: now,
            updated_at: now,
        }
    }

    fn sample_plan(status: QuestPlanStatus) -> QuestPlan {
        let now = Utc::now();
        QuestPlan {
            id: "pl1".into(),
            quest_id: "q1".into(),
            revision: 1,
            status,
            summary: "Plan".into(),
            party_members: vec![],
            tasks: vec![],
            created_by_session_id: Some("s1".into()),
            approved_at: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn priority_summary_detects_all_three_action_states() {
        let now = Utc::now();
        let questions = vec![
            QuestQuestion {
                id: "qq1".into(),
                quest_id: "q1".into(),
                question: "Which architecture?".into(),
                options: vec!["A".into(), "B".into()],
                answer: None,
                status: QuestQuestionStatus::Open,
                asked_by_session_id: None,
                created_at: now,
                answered_at: None,
            },
            QuestQuestion {
                id: "qq2".into(),
                quest_id: "q1".into(),
                question: "Already answered".into(),
                options: vec![],
                answer: Some("Yes".into()),
                status: QuestQuestionStatus::Answered,
                asked_by_session_id: None,
                created_at: now,
                answered_at: Some(now),
            },
        ];

        let q_approval = sample_quest(QuestStatus::AwaitingApproval);
        let p_proposed = sample_plan(QuestPlanStatus::Proposed);
        let summary = compute_quest_priority_summary(&q_approval, &questions, Some(&p_proposed));
        assert!(!summary.needs_completion_confirmation);
        assert_eq!(summary.open_question_count, 1);
        assert!(summary.has_pending_plan_approval);
        assert!(summary.any_priority_action());

        let q_complete = sample_quest(QuestStatus::AwaitingCompletion);
        let p_approved = sample_plan(QuestPlanStatus::Approved);
        let summary2 = compute_quest_priority_summary(&q_complete, &[], Some(&p_approved));
        assert!(summary2.needs_completion_confirmation);
        assert_eq!(summary2.open_question_count, 0);
        assert!(!summary2.has_pending_plan_approval);
        assert!(summary2.any_priority_action());

        let q_running = sample_quest(QuestStatus::Running);
        let summary3 =
            compute_quest_priority_summary(&q_running, &questions[1..], Some(&p_approved));
        assert!(!summary3.any_priority_action());
    }

    fn runtime_task(status: QuestTaskStatus) -> QuestTaskRuntime {
        QuestTaskRuntime {
            id: "t".into(),
            run_id: "r".into(),
            quest_id: "q1".into(),
            planned_task_id: "t".into(),
            title: "t".into(),
            description: String::new(),
            assigned_party_member_id: "m".into(),
            depends_on: Vec::new(),
            can_run_parallel: false,
            acceptance_criteria: Vec::new(),
            status,
            active_attempt_id: None,
            attempt_count: 0,
            max_retries: 0,
            result_summary: None,
            artifacts: Vec::new(),
            progress_notes: Vec::new(),
            blocker_reason: None,
            failure_kind: None,
            error: None,
            started_at: None,
            finished_at: None,
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn quest_strip_progress_counts_done_total_and_stuck() {
        assert_eq!(quest_task_progress(&[]), None);
        let tasks = [
            runtime_task(QuestTaskStatus::Completed),
            runtime_task(QuestTaskStatus::Running),
            runtime_task(QuestTaskStatus::Blocked),
            runtime_task(QuestTaskStatus::Failed),
            runtime_task(QuestTaskStatus::Interrupted),
            runtime_task(QuestTaskStatus::Cancelled),
        ];
        assert_eq!(quest_task_progress(&tasks), Some((1, 5, 3)));
        assert_eq!(
            quest_task_progress(&[runtime_task(QuestTaskStatus::Cancelled)]),
            None
        );
    }

    #[test]
    fn quest_strip_and_inbox_heights_match_spec() {
        assert_eq!(QUEST_STRIP_HEIGHT, 32.0);
        assert_eq!(QUEST_INBOX_MAX_HEIGHT, 160.0);
    }

    #[test]
    fn party_leader_chat_policy_always_enforces_read_only_and_keeps_mcp_mutations_across_all_statuses(
    ) {
        let all_statuses = [
            QuestStatus::Clarifying,
            QuestStatus::Planning,
            QuestStatus::AwaitingApproval,
            QuestStatus::Approved,
            QuestStatus::Running,
            QuestStatus::Paused,
            QuestStatus::AwaitingCompletion,
            QuestStatus::Completed,
            QuestStatus::Archived,
            QuestStatus::Active,
        ];
        for status in all_statuses {
            for mode in ApprovalMode::ALL {
                for wd_ro in [false, true] {
                    let pol = resolve_chat_session_execution_policy(
                        mode,
                        wd_ro,
                        false,
                        Some(status),
                        true,
                        true,
                        false,
                    );
                    assert_eq!(
                        pol,
                        SessionExecutionPolicy {
                            mode: ApprovalMode::Plan,
                            read_only: true,
                            allow_quest_planning_mutations: true,
                        },
                        "Party Leader must always execute in ReadOnly/Plan with quest MCP mutations enabled (status={status:?}, mode={mode:?}, wd_ro={wd_ro})"
                    );
                }
            }
        }
    }

    #[test]
    fn former_leader_and_lookup_failure_fail_closed_without_mutations() {
        let former = resolve_chat_session_execution_policy(
            ApprovalMode::FullAccess,
            false,
            false,
            Some(QuestStatus::Running),
            true,
            false,
            true,
        );
        assert_eq!(
            former,
            SessionExecutionPolicy {
                mode: ApprovalMode::Plan,
                read_only: true,
                allow_quest_planning_mutations: false,
            }
        );

        let lookup_err = resolve_chat_session_execution_policy(
            ApprovalMode::AcceptEdits,
            false,
            true,
            None,
            false,
            false,
            false,
        );
        assert_eq!(
            lookup_err,
            SessionExecutionPolicy {
                mode: ApprovalMode::Plan,
                read_only: true,
                allow_quest_planning_mutations: false,
            }
        );
    }

    #[test]
    fn normal_and_legacy_sessions_preserve_existing_approval_modes() {
        let normal = resolve_chat_session_execution_policy(
            ApprovalMode::AcceptEdits,
            false,
            false,
            None,
            false,
            false,
            false,
        );
        assert_eq!(
            normal,
            SessionExecutionPolicy {
                mode: ApprovalMode::AcceptEdits,
                read_only: false,
                allow_quest_planning_mutations: false,
            }
        );

        let normal_ro = resolve_chat_session_execution_policy(
            ApprovalMode::FullAccess,
            true,
            false,
            None,
            false,
            false,
            false,
        );
        assert_eq!(
            normal_ro,
            SessionExecutionPolicy {
                mode: ApprovalMode::Plan,
                read_only: true,
                allow_quest_planning_mutations: false,
            }
        );

        // Legacy Active quest without a leader retains normal session approval mode
        let legacy = resolve_chat_session_execution_policy(
            ApprovalMode::Ask,
            false,
            false,
            Some(QuestStatus::Active),
            false,
            false,
            false,
        );
        assert_eq!(
            legacy,
            SessionExecutionPolicy {
                mode: ApprovalMode::Ask,
                read_only: false,
                allow_quest_planning_mutations: false,
            }
        );
    }

    #[test]
    fn party_leader_read_only_i18n_labels_are_localized() {
        let ja_badge = party_leader_read_only_badge_label(Language::Ja);
        let en_badge = party_leader_read_only_badge_label(Language::En);
        assert!(ja_badge.contains("ReadOnly") && ja_badge.contains("委譲専用"));
        assert!(en_badge.contains("Read Only") && en_badge.contains("Delegation"));
        let ja_tip = party_leader_read_only_tooltip(Language::Ja);
        let en_tip = party_leader_read_only_tooltip(Language::En);
        assert!(ja_tip.contains("コマンド") && ja_tip.contains("確認"));
        assert!(en_tip.contains("commands") && en_tip.contains("confirmation"));
    }

    fn sample_run(status: QuestRunStatus) -> QuestRun {
        let now = Utc::now();
        QuestRun {
            id: "r1".into(),
            quest_id: "q1".into(),
            plan_id: "pl1".into(),
            plan_revision: 1,
            status,
            base_commit: None,
            max_concurrency: 1,
            max_retries: 1,
            leader_summary: None,
            completion_report: None,
            failure_reason: None,
            started_at: now,
            finished_at: None,
            updated_at: now,
        }
    }

    #[test]
    fn primary_action_is_single_and_context_dependent() {
        let mut approved = sample_quest(QuestStatus::Approved);
        // Approved without an approved plan id offers nothing to start.
        assert_eq!(primary_action_for(&approved, None), None);
        approved.approved_plan_id = Some("pl1".into());
        assert_eq!(
            primary_action_for(&approved, None),
            Some(QuestPrimaryAction::Start)
        );
        let cancelled = sample_run(QuestRunStatus::Cancelled);
        assert_eq!(
            primary_action_for(&approved, Some(&cancelled)),
            Some(QuestPrimaryAction::Start)
        );

        let running_quest = sample_quest(QuestStatus::Running);
        for (status, expected) in [
            (QuestRunStatus::Running, QuestPrimaryAction::Pause),
            (QuestRunStatus::Pausing, QuestPrimaryAction::Pausing),
            (QuestRunStatus::Paused, QuestPrimaryAction::Resume),
        ] {
            let run = sample_run(status);
            assert_eq!(
                primary_action_for(&running_quest, Some(&run)),
                Some(expected)
            );
            // An approved quest with an active run never offers "Start" twice.
            assert_eq!(primary_action_for(&approved, Some(&run)), Some(expected));
        }

        let awaiting = sample_quest(QuestStatus::AwaitingCompletion);
        let run = sample_run(QuestRunStatus::AwaitingCompletion);
        let action = primary_action_for(&awaiting, Some(&run));
        assert_eq!(action, Some(QuestPrimaryAction::ReviewClear));
        // The completion banner owns Review, so the header never duplicates it.
        assert!(!action.unwrap().shown_in_header());

        for status in [
            QuestStatus::Clarifying,
            QuestStatus::Planning,
            QuestStatus::AwaitingApproval,
            QuestStatus::Completed,
            QuestStatus::Archived,
        ] {
            assert_eq!(
                primary_action_for(&sample_quest(status), None),
                None,
                "{status:?}"
            );
        }
    }

    #[test]
    fn cancel_run_is_offered_only_for_live_runs() {
        assert!(!run_is_cancellable(None));
        for status in [
            QuestRunStatus::Running,
            QuestRunStatus::Pausing,
            QuestRunStatus::Paused,
            QuestRunStatus::AwaitingCompletion,
        ] {
            assert!(run_is_cancellable(Some(&sample_run(status))), "{status:?}");
        }
        for status in [QuestRunStatus::Cancelled, QuestRunStatus::Completed] {
            assert!(!run_is_cancellable(Some(&sample_run(status))), "{status:?}");
        }
    }

    #[test]
    fn unified_action_labels_are_localized_without_mixing_languages() {
        let pairs: [(fn(Language) -> &'static str, &str, &str); 13] = [
            (label_review_clear, "完了確認…", "Review…"),
            (label_inherit, "継承…", "Inherit…"),
            (label_instruct, "指示", "Instruct"),
            (label_skip, "スキップ", "Skip"),
            (label_close, "閉じる", "Close"),
            (label_send, "送信", "Send"),
            (label_start_quest, "クエストを実行", "Start Quest"),
            (label_pause, "一時停止", "Pause"),
            (label_pausing, "停止中…", "Pausing…"),
            (label_resume, "再開", "Resume"),
            (label_cancel_run, "実行を中止…", "Cancel Run…"),
            (label_handover_leader, "Leader 交代…", "Hand Over Leader…"),
            (
                label_all_full_access,
                "全員を Full Access に…",
                "Set All to Full Access…",
            ),
        ];
        for (f, ja, en) in pairs {
            assert_eq!(f(Language::Ja), ja);
            assert_eq!(f(Language::En), en);
            let en_label = f(Language::En);
            assert!(
                !en_label
                    .chars()
                    .any(|c| ('\u{3040}'..='\u{30FF}').contains(&c)
                        || ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                "English label contains Japanese: {en_label}"
            );
            // No legacy symbol prefixes; icons are rendered separately.
            for sym in ['✓', '✕', '▶', '⏸', '⚡', '⚠', '❓', '📎', '🎯'] {
                assert!(!f(Language::Ja).contains(sym) && !en_label.contains(sym));
            }
        }
        assert_eq!(label_extract_memory(Language::Ja, false), "メモリー抽出");
        assert_eq!(
            label_extract_memory(Language::En, true),
            "Extracting Memory…"
        );
        // Old inconsistent English wording is gone.
        assert_ne!(label_skip(Language::En), "Dismiss");
        assert_ne!(label_send(Language::En), "Save");
        for action in [
            QuestPrimaryAction::Start,
            QuestPrimaryAction::Pause,
            QuestPrimaryAction::Pausing,
            QuestPrimaryAction::Resume,
            QuestPrimaryAction::ReviewClear,
        ] {
            assert!(!action.label(Language::Ja).is_empty());
            assert!(!action.label(Language::En).is_empty());
        }
    }
}
