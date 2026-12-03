use super::{NoteKind, SameAppView};
use crate::i18n::t;
use crate::theme::{accent_text, status_amber, status_green, status_red};
use gpui::{
    div, prelude::FluentBuilder as _, px, AnyElement, AppContext as _, Context, Entity, FontWeight,
    InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _};
use same_core::{
    ApprovalMode, ContextManager, Language, LeaderEvent, MemberInstruction, PartyMemberRuntime,
    PartyMemberStatus, PlannedPartyMember, Quest, QuestPlan, QuestPlanStatus, QuestQuestion,
    QuestQuestionStatus, QuestRun, QuestRunStatus, QuestStatus, QuestTaskRuntime, QuestTaskStatus,
    Session, StartupRecoveryReport, TaskAttempt, TaskFailureKind,
};
use std::collections::{HashMap, HashSet};

pub(super) struct QuestUiState {
    pub expanded: bool,
    pub context_summary_expanded: bool,
    pub pending_plan_expanded: bool,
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
    /// Editable per-plan copies of `party_members` keyed by `plan.id`, preserved across
    /// session switches until the plan is approved or superseded.
    pub draft_members_by_plan: HashMap<String, Vec<PlannedPartyMember>>,
    /// Currently selected question for free-text answer input.
    pub answering_question_id: Option<String>,
    pub question_answer_input: Entity<InputState>,
    /// Inline additional instruction target: `None` = closed, `Some(None)` = Leader, `Some(Some(member_id))` = Member.
    pub instruction_target: Option<Option<String>>,
    pub instruction_input: Entity<InputState>,
    /// Inline provider/model override target for a runtime Party Member.
    pub editing_member_model_id: Option<String>,
    pub member_model_input: Entity<InputState>,
}

impl QuestUiState {
    pub fn new(window: &mut Window, cx: &mut Context<SameAppView>) -> Self {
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
        Self {
            expanded: true,
            context_summary_expanded: false,
            pending_plan_expanded: true,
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
            draft_members_by_plan: HashMap::new(),
            answering_question_id: None,
            question_answer_input,
            instruction_target: None,
            instruction_input,
            editing_member_model_id: None,
            member_model_input,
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

fn preview_context_summary(text: &str, max_chars: usize, max_lines: usize) -> (String, bool) {
    let mut lines_out = Vec::new();
    let mut chars_used = 0usize;
    let mut truncated = false;

    for (idx, line) in text.lines().enumerate() {
        if idx >= max_lines {
            truncated = true;
            break;
        }
        let line_chars = line.chars().count();
        if chars_used + line_chars > max_chars {
            let remaining = max_chars.saturating_sub(chars_used);
            let cut: String = line.chars().take(remaining).collect();
            if !cut.is_empty() {
                lines_out.push(cut);
            }
            truncated = true;
            break;
        }
        lines_out.push(line.to_string());
        chars_used += line_chars + 1;
    }

    let mut preview = lines_out.join("\n");
    if truncated {
        preview.push('…');
    }
    (preview, truncated)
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
            .any(|q| q.leader_session_id.as_deref() == Some(session_id))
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

    /// Refreshes project quests and the active quest's latest plan & structured questions from SQLite.
    /// Called on session switch, `SameEvent::Quest*`, and MCP `quest_*` tool completion.
    pub(super) fn refresh_active_quest_state(&mut self) {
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
        let latest_run = self
            .storage
            .get_latest_quest_run(&qid, &pid)
            .ok()
            .flatten();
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
        let is_planning_compatible = |id: &str| {
            self.config.find_provider(id).is_some_and(|p| {
                p.enabled && same_agent::AgentManager::capabilities_for(p.kind).supports_read_only
            })
        };
        if !is_planning_compatible(&provider_id) {
            let lang = self.config.language;
            if let Some(fallback) = self
                .config
                .providers
                .iter()
                .find(|p| p.enabled && same_agent::AgentManager::capabilities_for(p.kind).supports_read_only)
            {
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
                        "現在のプロバイダは計画策定（Read Only / Plan モード）に非対応の可能性があります。設定で対応プロバイダを有効にしてください。",
                        "The selected provider may not support planning (Read Only / Plan mode). Switch to a compatible provider in settings.",
                    ),
                );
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
                    .or_else(|| self.current_project().map(|p| p.workdir.clone()));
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
        if session.quest_id.is_some() {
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
            lines.push(format!("Promoted from session '{}' ({})", title, session.id));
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

        let inherited_workdir = self
            .session_workdirs
            .get(&session.id)
            .filter(|w| w.is_worktree || w.mode == same_core::WorkdirMode::ReadOnly)
            .cloned();

        match self
            .storage
            .create_quest_clarifying(&pid, &title, &initial_request, &context_summary)
        {
            Ok(quest) => {
                if self
                    .create_quest_leader_session(&pid, &quest, inherited_workdir, window, cx)
                    .is_some()
                {
                    self.quest_ui.expanded = true;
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
                    self.refresh_active_quest_state();
                }
            }
            Err(e) => self.note(NoteKind::Error, format!("{e:#}")),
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
        match self.storage.approve_quest_plan(
            quest_id,
            &pid,
            plan_id,
            expected_revision,
            members,
        ) {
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

    pub(super) fn cycle_draft_member_provider(&mut self, plan_id: &str, member_idx: usize) {
        let Some(members) = self.quest_ui.draft_members_by_plan.get_mut(plan_id) else {
            return;
        };
        let Some(member) = members.get_mut(member_idx) else {
            return;
        };
        let ids: Vec<String> = self
            .config
            .providers
            .iter()
            .filter(|p| p.enabled)
            .map(|p| p.id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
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

    /// Renders the collapsible Quest Overview, Structured Questions, and Plan Approval panel
    /// above the chat feed whenever the active session belongs to a Quest.
    pub(super) fn render_quest_panel(
        &self,
        session: &Session,
        running: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let qid = session.quest_id.as_deref()?;
        let quest = self.quests.iter().find(|q| q.id == qid)?.clone();
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let is_leader = quest.leader_session_id.as_deref() == Some(session.id.as_str());
        let has_leader_assigned = quest.leader_session_id.is_some();
        let expanded = self.quest_ui.expanded;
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
        let cached_run_members: &[PartyMemberRuntime] = if cached_run.is_some() {
            &self.quest_ui.run_members
        } else {
            &[]
        };
        let cached_run_tasks: &[QuestTaskRuntime] = if cached_run.is_some() {
            &self.quest_ui.run_tasks
        } else {
            &[]
        };
        let cached_run_attempts: &[TaskAttempt] = if cached_run.is_some() {
            &self.quest_ui.run_attempts
        } else {
            &[]
        };
        let pending_leader_event_count = if cached_run.is_some() {
            self.quest_ui.pending_leader_events.len()
        } else {
            0
        };
        let leader_is_running = quest
            .leader_session_id
            .as_deref()
            .is_some_and(|lid| self.is_session_running(lid));
        let priority = compute_quest_priority_summary(&quest, cached_questions, cached_plan);
        let open_questions: Vec<&QuestQuestion> = cached_questions
            .iter()
            .filter(|q| q.status == QuestQuestionStatus::Open)
            .collect();
        let resolved_questions: Vec<&QuestQuestion> = cached_questions
            .iter()
            .filter(|q| q.status != QuestQuestionStatus::Open)
            .collect();

        let status_color = match quest.status {
            QuestStatus::Approved | QuestStatus::Completed => status_green(),
            QuestStatus::AwaitingApproval | QuestStatus::AwaitingCompletion => status_amber(),
            QuestStatus::Archived | QuestStatus::Paused => theme.muted_foreground.into(),
            _ => accent_text(),
        };

        let qid_handover = quest.id.clone();
        let qid_open_board = quest.id.clone();
        let any_quest_session_running = self
            .sessions
            .iter()
            .any(|s| s.quest_id.as_deref() == Some(qid) && self.is_session_running(&s.id));

        let mut panel = div()
            .v_flex()
            .bg(theme.sidebar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                // Compact header row (always visible)
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_4()
                    .py_1p5()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .flex_1()
                            .min_w_0()
                            .child(
                                Button::new("quest-panel-toggle")
                                    .xsmall()
                                    .ghost()
                                    .tooltip(t(
                                        lang,
                                        "クエスト詳細コンテキストを表示 / 折りたたむ",
                                        "Show / collapse quest context details",
                                    ))
                                    .label(if expanded { "▾" } else { "▸" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.quest_ui.expanded = !this.quest_ui.expanded;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(accent_text())
                                    .truncate()
                                    .child(format!("🎯 {}", quest.title)),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(status_color.opacity(0.16))
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(status_color)
                                    .child(quest_status_badge_label(quest.status, lang)),
                            )
                            .when(is_leader, |el| {
                                let tip = party_leader_read_only_tooltip(lang).to_string();
                                el.child(
                                    div()
                                        .id("quest-panel-leader-badge")
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(theme.primary.opacity(0.14))
                                        .text_xs()
                                        .text_color(accent_text())
                                        .tooltip(move |window, cx| {
                                            gpui_component::tooltip::Tooltip::new(tip.clone())
                                                .build(window, cx)
                                        })
                                        .child(format!(
                                            "Party Leader · {}",
                                            party_leader_read_only_badge_label(lang)
                                        )),
                                )
                            })
                            .when(!is_leader && has_leader_assigned, |el| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(status_red().opacity(0.14))
                                        .text_xs()
                                        .text_color(status_red())
                                        .child(t(
                                            lang,
                                            "旧 Leader (変更不可)",
                                            "Former Leader (Read-Only)",
                                        )),
                                )
                            })
                            .when(priority.open_question_count > 0, |el| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(status_amber().opacity(0.18))
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(status_amber())
                                        .child(format!(
                                            "{} {}",
                                            priority.open_question_count,
                                            t(lang, "件の質問", "open question(s)")
                                        )),
                                )
                            })
                            .when(priority.has_pending_plan_approval, |el| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(status_amber().opacity(0.18))
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(status_amber())
                                        .child(t(lang, "計画承認待ち", "Plan awaiting approval")),
                                )
                            })
                            .when(
                                !expanded
                                    && !priority.any_priority_action()
                                    && (!quest.goal.is_empty()
                                        || !quest.initial_request.is_empty()),
                                |el| {
                                    let preview = if !quest.goal.is_empty() {
                                        quest.goal.clone()
                                    } else {
                                        quest.initial_request.clone()
                                    };
                                    el.child(
                                        div()
                                            .text_xs()
                                            .truncate()
                                            .text_color(theme.muted_foreground)
                                            .child(preview),
                                    )
                                },
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .child(
                                Button::new("quest-panel-open-board-btn")
                                    .xsmall()
                                    .outline()
                                    .label(t(lang, "ボード", "Board"))
                                    .tooltip(t(
                                        lang,
                                        "専用クエストボード画面を開く（カンバン / DAG / タイムライン / 成果物 / パーティ）",
                                        "Open Quest Board (Kanban / DAG / Timeline / Artifacts / Party)",
                                    ))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.open_quest_board(Some(qid_open_board.clone()), None);
                                        cx.notify();
                                    })),
                            )
                            .when(
                                quest.status == QuestStatus::Approved
                                    && quest.approved_plan_id.is_some()
                                    && cached_run.is_none_or(|r| !r.status.is_active()),
                                |el| {
                                    let qid_start = quest.id.clone();
                                    el.child(
                                        Button::new("quest-start-run-btn")
                                            .xsmall()
                                            .primary()
                                            .disabled(running || any_quest_session_running)
                                            .label(t(lang, "▶ クエストを実行", "▶ Start Quest"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.start_quest_execution(&qid_start, cx);
                                            })),
                                    )
                                },
                            )
                            .when_some(
                                cached_run.filter(|r| r.status == QuestRunStatus::Running),
                                |el, run| {
                                    let rid = run.id.clone();
                                    el.child(
                                        Button::new("quest-pause-run-btn")
                                            .xsmall()
                                            .outline()
                                            .label(t(lang, "⏸ 一時停止", "⏸ Pause"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.pause_quest_execution(&rid, cx);
                                            })),
                                    )
                                },
                            )
                            .when(
                                cached_run.is_some_and(|r| r.status == QuestRunStatus::Pausing),
                                |el| {
                                    el.child(
                                        Button::new("quest-pausing-run-btn")
                                            .xsmall()
                                            .outline()
                                            .disabled(true)
                                            .label(t(lang, "⏸ 停止中...", "⏸ Pausing...")),
                                    )
                                },
                            )
                            .when_some(
                                cached_run.filter(|r| r.status == QuestRunStatus::Paused),
                                |el, run| {
                                    let rid = run.id.clone();
                                    el.child(
                                        Button::new("quest-resume-run-btn")
                                            .xsmall()
                                            .primary()
                                            .label(t(lang, "▶ 再開", "▶ Resume"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.resume_quest_execution(&rid, cx);
                                            })),
                                    )
                                },
                            )
                            .when_some(
                                cached_run.filter(|r| {
                                    matches!(
                                        r.status,
                                        QuestRunStatus::Running
                                            | QuestRunStatus::Pausing
                                            | QuestRunStatus::Paused
                                            | QuestRunStatus::AwaitingCompletion
                                    )
                                }),
                                |el, run| {
                                    let rid_cancel = run.id.clone();
                                    el.child(
                                        Button::new("quest-cancel-run-btn")
                                            .xsmall()
                                            .ghost()
                                            .label(t(lang, "✕ 中止", "✕ Cancel"))
                                            .tooltip(t(
                                                lang,
                                                "現在のクエスト実行を中止し、実行中メンバーを停止します（Worktree は保持されます）",
                                                "Cancel the current Quest run and stop active members (worktrees are preserved)",
                                            ))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.cancel_quest_run_execution(
                                                    &rid_cancel,
                                                    None,
                                                    cx,
                                                );
                                            })),
                                    )
                                },
                            )
                            .when(quest.status == QuestStatus::AwaitingCompletion, |el| {
                                let qid_complete = quest.id.clone();
                                el.child(
                                    Button::new("quest-complete-run-btn")
                                        .xsmall()
                                        .primary()
                                        .disabled(running || any_quest_session_running)
                                        .label(t(lang, "✓ 完了確認…", "✓ Review & Clear…"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_quest_clear_confirmation(
                                                &qid_complete,
                                                window,
                                                cx,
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
                                    let is_extracting = self
                                        .quest_ui
                                        .consolidating_quest_ids
                                        .contains(&quest.id);
                                    el.child(
                                        Button::new("quest-extract-memory-btn")
                                            .xsmall()
                                            .outline()
                                            .disabled(is_extracting)
                                            .label(if is_extracting {
                                                t(lang, "メモリー抽出中…", "Extracting…")
                                            } else {
                                                t(lang, "メモリー抽出", "Extract Memory")
                                            })
                                            .tooltip(t(
                                                lang,
                                                "完了したクエストからプロジェクトメモリー候補（承認待ち）を生成します",
                                                "Extract pending Project Memory proposals from this completed Quest",
                                            ))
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
                            .when(
                                matches!(
                                    quest.status,
                                    QuestStatus::Completed
                                        | QuestStatus::Paused
                                        | QuestStatus::AwaitingCompletion
                                ),
                                |el| {
                                    let qid_inh = quest.id.clone();
                                    el.child(
                                        Button::new("quest-panel-inherit-btn")
                                            .xsmall()
                                            .ghost()
                                            .label(t(lang, "継承…", "Inherit…"))
                                            .tooltip(t(
                                                lang,
                                                "このクエストから項目を選んで新しいクエストを作成します",
                                                "Create a new Quest by selectively inheriting from this Quest",
                                            ))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.open_quest_inherit_modal(
                                                    &qid_inh, window, cx,
                                                );
                                            })),
                                    )
                                },
                            )
                            .child(
                                Button::new("quest-handover-leader-btn")
                                    .xsmall()
                                    .ghost()
                                    .disabled(running || any_quest_session_running)
                                    .label(t(lang, "Leader 交代", "Handover Leader"))
                                    .tooltip(t(
                                        lang,
                                        "新しいセッションを Party Leader に任命し、クエスト文脈を引き継ぎます",
                                        "Appoint a new session as Party Leader with inherited Quest context",
                                    ))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.handover_quest_leader(&qid_handover, window, cx);
                                        cx.notify();
                                    })),
                            ),
                    ),
            );

        // Priority Action Dock: ALWAYS pinned directly beneath the header (outside/above
        // the collapsible & scrollable context details body) so open questions, pending
        // plan approvals, and completion confirmations are never buried by long context.
        if priority.any_priority_action() {
            panel = panel.child(self.render_quest_priority_dock(
                &quest,
                &open_questions,
                cached_plan,
                cached_run,
                &priority,
                running,
                any_quest_session_running,
                cx,
            ));
        }

        if expanded {
            let mut body = div()
                .id("quest-panel-body")
                .v_flex()
                .gap_2()
                .px_4()
                .pb_3()
                .pt_2()
                .border_t_1()
                .border_color(theme.border)
                .max_h(px(260.0))
                .overflow_y_scroll();

            // 1. Objective / Initial Request / Criteria / Constraints / Context
            if !quest.goal.is_empty()
                || !quest.initial_request.is_empty()
                || !quest.background.is_empty()
                || !quest.success_criteria.is_empty()
                || !quest.constraints.is_empty()
                || !quest.context_summary.is_empty()
            {
                let mut def_box = div()
                    .v_flex()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border);

                if !quest.goal.is_empty() {
                    def_box = def_box.child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(format!(
                                "{}: {}",
                                t(lang, "目的", "Objective"),
                                quest.goal
                            )),
                    );
                } else if !quest.initial_request.is_empty() {
                    def_box = def_box.child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(format!(
                                "{}: {}",
                                t(lang, "初期依頼", "Initial Request"),
                                quest.initial_request
                            )),
                    );
                }
                if !quest.background.is_empty() {
                    def_box = def_box.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "{}: {}",
                                t(lang, "背景", "Background"),
                                quest.background
                            )),
                    );
                }
                if !quest.success_criteria.is_empty() {
                    def_box = def_box.child(
                        div()
                            .text_xs()
                            .text_color(theme.foreground)
                            .child(format!(
                                "{}: {}",
                                t(lang, "成功条件", "Success Criteria"),
                                quest.success_criteria.join(" / ")
                            )),
                    );
                }
                if !quest.constraints.is_empty() {
                    def_box = def_box.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "{}: {}",
                                t(lang, "制約", "Constraints"),
                                quest.constraints.join(" / ")
                            )),
                    );
                }
                if !quest.context_summary.is_empty() {
                    let (preview, truncated) =
                        preview_context_summary(&quest.context_summary, 220, 3);
                    let show_full = self.quest_ui.context_summary_expanded || !truncated;
                    let text_to_show = if show_full {
                        quest.context_summary.clone()
                    } else {
                        preview
                    };
                    def_box = def_box.child(
                        div()
                            .v_flex()
                            .gap_0p5()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.muted_foreground)
                                            .child(t(
                                                lang,
                                                "引き継ぎコンテキスト",
                                                "Context Summary",
                                            )),
                                    )
                                    .when(truncated, |el| {
                                        el.child(
                                            Button::new("quest-context-summary-toggle")
                                                .xsmall()
                                                .ghost()
                                                .label(if self.quest_ui.context_summary_expanded {
                                                    t(lang, "折りたたむ", "Collapse")
                                                } else {
                                                    t(lang, "全文を表示", "Show full")
                                                })
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.quest_ui.context_summary_expanded =
                                                        !this.quest_ui.context_summary_expanded;
                                                    cx.notify();
                                                })),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(text_to_show),
                            ),
                    );
                }
                if !quest.context_sources.is_empty() {
                    def_box = def_box.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "{}: {}",
                                t(lang, "参照コンテキスト", "Sources"),
                                quest.context_sources.join(", ")
                            )),
                    );
                }
                body = body.child(def_box);
            }

            // 2. Answered / Dismissed Questions History (Open questions are pinned above)
            if !resolved_questions.is_empty() {
                let mut q_section = div()
                    .v_flex()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "{} ({})",
                                t(lang, "回答済みの確認事項", "Resolved Questions"),
                                resolved_questions.len()
                            )),
                    );

                for q in resolved_questions {
                    let mut row = div().v_flex().gap_0p5().py_0p5();
                    row = row.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "{} {}",
                                match q.status {
                                    QuestQuestionStatus::Answered => "✅",
                                    QuestQuestionStatus::Dismissed => "—",
                                    QuestQuestionStatus::Open => "❓",
                                },
                                q.question
                            )),
                    );
                    if let Some(ref ans) = q.answer {
                        row = row.child(
                            div()
                                .pl_3()
                                .text_xs()
                                .text_color(status_green())
                                .child(format!("↳ {ans}")),
                        );
                    }
                    q_section = q_section.child(row);
                }
                body = body.child(q_section);
            }

            // 3. Approved / Historical Execution Plan (Proposed pending-approval plans are pinned above)
            if !priority.has_pending_plan_approval {
                if let Some(plan) = cached_plan {
                    body = body.child(self.render_quest_plan_card(&quest, plan, false, running, cx));
                }
            }

            // 4. Active / Latest Quest Run Execution Monitor
            if let Some(run) = cached_run {
                let run_status_color = match run.status {
                    QuestRunStatus::Running => accent_text(),
                    QuestRunStatus::AwaitingCompletion | QuestRunStatus::Completed => {
                        status_green()
                    }
                    QuestRunStatus::Pausing | QuestRunStatus::Paused => status_amber(),
                    QuestRunStatus::Failed | QuestRunStatus::Cancelled => status_red(),
                };
                let base_label = run
                    .base_commit
                    .as_deref()
                    .map(|c| format!("base: {}", &c[..c.len().min(7)]))
                    .unwrap_or_else(|| "no-git".to_string());
                let leader_state_label = if leader_is_running {
                    t(lang, "Leader: 応答中", "Leader: Working")
                } else {
                    t(lang, "Leader: 待機中", "Leader: Idle")
                };

                let mut run_box = div()
                    .v_flex()
                    .gap_1p5()
                    .p_2()
                    .rounded_md()
                    .bg(theme.background)
                    .border_1()
                    .border_color(run_status_color.opacity(0.5))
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
                                    .text_color(run_status_color)
                                    .child(format!(
                                        "{} [{}] (plan v{} | {})",
                                        t(lang, "パーティ実行", "Party Execution"),
                                        run.status.as_str(),
                                        run.plan_revision,
                                        base_label
                                    )),
                            )
                            .child({
                                let rid_deliver = run.id.clone();
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(if pending_leader_event_count > 0 {
                                                format!(
                                                    "{} ({} {})",
                                                    leader_state_label,
                                                    pending_leader_event_count,
                                                    t(lang, "件待機", "queued")
                                                )
                                            } else {
                                                leader_state_label.to_string()
                                            }),
                                    )
                                    .when(
                                        pending_leader_event_count > 0 && !leader_is_running,
                                        |el| {
                                            el.child(
                                                Button::new("quest-run-deliver-leader-btn")
                                                    .xsmall()
                                                    .ghost()
                                                    .label(t(lang, "Leader へ送信", "Deliver"))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.deliver_pending_leader_events(
                                                            &rid_deliver,
                                                            cx,
                                                        );
                                                        this.refresh_active_quest_state();
                                                        cx.notify();
                                                    })),
                                            )
                                        },
                                    )
                                    .when(
                                        matches!(
                                            run.status,
                                            QuestRunStatus::Running
                                                | QuestRunStatus::Paused
                                                | QuestRunStatus::AwaitingCompletion
                                        ),
                                        |el| {
                                            el.child(
                                                Button::new("quest-run-instruct-leader-btn")
                                                    .xsmall()
                                                    .ghost()
                                                    .label(t(
                                                        lang,
                                                        "Leader へ指示",
                                                        "Instruct Leader",
                                                    ))
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.quest_ui.instruction_target =
                                                                Some(None);
                                                            this.quest_ui.instruction_input.update(
                                                                cx,
                                                                |s, cx| {
                                                                    s.set_value("", window, cx);
                                                                    s.focus(window, cx);
                                                                },
                                                            );
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                        },
                                    )
                            }),
                    );

                // Startup crash recovery notice if this run was recovered on app launch
                if let Some(ref rec_report) = self.quest_ui.startup_recovery_report {
                    if let Some(rec) = rec_report.recovered_runs.iter().find(|r| r.run_id == run.id)
                    {
                        let interrupted_label = if rec.interrupted_planned_task_ids.is_empty() {
                            String::new()
                        } else {
                            format!(" [{}]", rec.interrupted_planned_task_ids.join(", "))
                        };
                        run_box = run_box.child(
                            div()
                                .h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .p_1p5()
                                .rounded_sm()
                                .bg(status_amber().opacity(0.12))
                                .border_1()
                                .border_color(status_amber().opacity(0.4))
                                .child(
                                    div()
                                        .text_xs()
                                        .flex_1()
                                        .text_color(theme.foreground)
                                        .child(match lang {
                                            same_core::Language::Ja => format!(
                                                "前回の未完了実行{interrupted_label}を安全に一時停止状態で復元しました。「再開」で続行できます。"
                                            ),
                                            same_core::Language::En => format!(
                                                "Recovered interrupted run{interrupted_label} in Paused state on startup. Click Resume to continue."
                                            ),
                                        }),
                                )
                                .child(
                                    Button::new("quest-recovery-dismiss-btn")
                                        .xsmall()
                                        .ghost()
                                        .label(t(lang, "閉じる", "Dismiss"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.dismiss_startup_recovery_report(cx);
                                        })),
                                ),
                        );
                    }
                }

                // QuotaExceeded safe-pause recovery guidance banner
                if let Some(guidance) = self.quest_ui.quota_pause_guidance.get(&run.id).cloned() {
                    run_box = run_box.child(
                        div()
                            .p_1p5()
                            .rounded_sm()
                            .bg(status_red().opacity(0.1))
                            .border_1()
                            .border_color(status_red().opacity(0.4))
                            .text_xs()
                            .text_color(theme.foreground)
                            .child(guidance),
                    );
                }

                if let Some(ref eval_summary) = run.leader_summary {
                    run_box = run_box.child(
                        div()
                            .p_1p5()
                            .rounded_sm()
                            .bg(status_green().opacity(0.1))
                            .text_xs()
                            .text_color(theme.foreground)
                            .child(format!(
                                "{}: {}",
                                t(lang, "Leader 評価", "Leader Evaluation"),
                                eval_summary
                            )),
                    );
                }

                // Runtime Party Members
                let run_can_intervene = matches!(
                    run.status,
                    QuestRunStatus::Running
                        | QuestRunStatus::Paused
                        | QuestRunStatus::AwaitingCompletion
                );
                let run_id_for_members = run.id.clone();
                for (m_idx, m) in cached_run_members.iter().enumerate() {
                    let m_color = match m.status {
                        PartyMemberStatus::Working => accent_text(),
                        PartyMemberStatus::Completed => status_green(),
                        PartyMemberStatus::Blocked | PartyMemberStatus::Paused => status_amber(),
                        PartyMemberStatus::Failed => status_red(),
                        _ => theme.muted_foreground.into(),
                    };
                    let prov_label = m.provider_id.as_deref().unwrap_or("default");
                    let model_label = m
                        .model
                        .as_deref()
                        .map(|md| format!("/{md}"))
                        .unwrap_or_default();
                    let wt_label = m
                        .branch_name
                        .as_deref()
                        .map(|b| format!(" [{b}]"))
                        .unwrap_or_default();
                    let member_sid = m.session_id.clone();
                    let member_id_for_inst = m.id.clone();
                    let member_id_for_model = m.id.clone();
                    let member_current_model = m.model.clone().unwrap_or_default();
                    let member_for_wt_merge = m.id.clone();
                    let run_id_for_merge = run_id_for_members.clone();
                    let member_clone_for_open = m.clone();
                    let member_is_wt = m.is_worktree && m.workdir_path.is_some();
                    let member_running = member_sid
                        .as_deref()
                        .is_some_and(|sid| self.is_session_running(sid));

                    let mut m_container = div()
                        .v_flex()
                        .gap_1()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(theme.sidebar)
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
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.foreground)
                                                .child(format!("{} [{}]", m.name, m.role)),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(m_color)
                                                .child(m.status.as_str()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .truncate()
                                                .text_color(theme.muted_foreground)
                                                .child(format!(
                                                    "{prov_label}{model_label}{wt_label}"
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_1()
                                        .flex_shrink_0()
                                        .when(run_can_intervene, |el| {
                                            let mid_edit = member_id_for_model.clone();
                                            let cur_m = member_current_model.clone();
                                            let mid_inst = member_id_for_inst.clone();
                                            el.child(
                                                Button::new(("quest-run-member-model", m_idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .label(t(lang, "モデル", "Model"))
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            if this
                                                                .quest_ui
                                                                .editing_member_model_id
                                                                .as_deref()
                                                                == Some(mid_edit.as_str())
                                                            {
                                                                this.quest_ui
                                                                    .editing_member_model_id = None;
                                                            } else {
                                                                this.quest_ui
                                                                    .editing_member_model_id =
                                                                    Some(mid_edit.clone());
                                                                let init_val = cur_m.clone();
                                                                this.quest_ui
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
                                                Button::new(("quest-run-member-instruct", m_idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .label(t(lang, "指示", "Instruct"))
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.quest_ui.instruction_target =
                                                                Some(Some(mid_inst.clone()));
                                                            this.quest_ui.instruction_input.update(
                                                                cx,
                                                                |s, cx| {
                                                                    s.set_value("", window, cx);
                                                                    s.focus(window, cx);
                                                                },
                                                            );
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                        })
                                        .when(member_is_wt, |el| {
                                            let rid_m = run_id_for_merge.clone();
                                            let mid_m = member_for_wt_merge.clone();
                                            let m_open = member_clone_for_open.clone();
                                            el.child(
                                                Button::new(("quest-run-member-wt-open", m_idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .label(t(lang, "フォルダ", "Folder"))
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            this.open_member_worktree_in_file_manager(
                                                                &m_open,
                                                            );
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new(("quest-run-member-wt-merge", m_idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .disabled(member_running)
                                                    .label(t(lang, "マージ…", "Merge…"))
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            this.request_merge_member_worktree(
                                                                &rid_m, &mid_m, cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                        })
                                        .when_some(member_sid, |el, sid| {
                                            el.child(
                                                Button::new(("quest-run-member-open", m_idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .label(t(
                                                        lang,
                                                        "セッションを開く",
                                                        "Open Session",
                                                    ))
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.select_session(
                                                                sid.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                        }),
                                ),
                        );

                    // Inline provider/model override controls (strictly preserves approved permissions)
                    if self.quest_ui.editing_member_model_id.as_deref() == Some(m.id.as_str()) {
                        let enabled_providers: Vec<String> = self
                            .config
                            .providers
                            .iter()
                            .filter(|p| p.enabled)
                            .map(|p| p.id.clone())
                            .collect();
                        let next_provider: Option<String> = if enabled_providers.is_empty() {
                            None
                        } else {
                            let cur_idx = m
                                .provider_id
                                .as_deref()
                                .and_then(|cp| enabled_providers.iter().position(|id| id == cp));
                            match cur_idx {
                                Some(i) => {
                                    Some(enabled_providers[(i + 1) % enabled_providers.len()].clone())
                                }
                                None => enabled_providers.first().cloned(),
                            }
                        };
                        let rid_prov = run_id_for_members.clone();
                        let mid_prov = m.id.clone();
                        let rid_apply = run_id_for_members.clone();
                        let mid_apply = m.id.clone();
                        m_container = m_container.child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1p5()
                                .pt_1()
                                .when_some(next_provider, |el, np| {
                                    el.child(
                                        Button::new(("quest-member-cycle-provider", m_idx))
                                            .xsmall()
                                            .outline()
                                            .label(format!(
                                                "{}: {prov_label} → {np}",
                                                t(lang, "プロバイダ", "Provider")
                                            ))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.override_quest_member_model(
                                                    &rid_prov,
                                                    &mid_prov,
                                                    Some(Some(np.clone())),
                                                    None,
                                                    cx,
                                                );
                                            })),
                                    )
                                })
                                .child(
                                    div().flex_1().child(
                                        Input::new(&self.quest_ui.member_model_input).xsmall(),
                                    ),
                                )
                                .child(
                                    Button::new(("quest-member-apply-model", m_idx))
                                        .xsmall()
                                        .primary()
                                        .label(t(lang, "適用", "Apply"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let val = this
                                                .quest_ui
                                                .member_model_input
                                                .read(cx)
                                                .value()
                                                .trim()
                                                .to_string();
                                            let model_opt = if val.is_empty() {
                                                None
                                            } else {
                                                Some(val)
                                            };
                                            this.override_quest_member_model(
                                                &rid_apply,
                                                &mid_apply,
                                                None,
                                                Some(model_opt),
                                                cx,
                                            );
                                            this.quest_ui.editing_member_model_id = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new(("quest-member-cancel-model", m_idx))
                                        .xsmall()
                                        .ghost()
                                        .label(t(lang, "閉じる", "Close"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.quest_ui.editing_member_model_id = None;
                                            cx.notify();
                                        })),
                                ),
                        );
                    }

                    run_box = run_box.child(m_container);
                }

                // Inline additional instruction composer for Leader or a specific Party Member
                if let Some(ref target) = self.quest_ui.instruction_target {
                    let target_label = match target {
                        None => t(lang, "Party Leader への追加指示", "Additional instruction for Party Leader")
                            .to_string(),
                        Some(mid) => {
                            let m_name = cached_run_members
                                .iter()
                                .find(|m| &m.id == mid)
                                .map(|m| m.name.as_str())
                                .unwrap_or("Member");
                            match lang {
                                same_core::Language::Ja => format!("{m_name} への追加指示"),
                                same_core::Language::En => {
                                    format!("Additional instruction for {m_name}")
                                }
                            }
                        }
                    };
                    let target_clone = target.clone();
                    let rid_send = run.id.clone();
                    let qid_send = quest.id.clone();
                    run_box = run_box.child(
                        div()
                            .v_flex()
                            .gap_1()
                            .p_2()
                            .rounded_sm()
                            .bg(theme.sidebar)
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(target_label),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div().flex_1().child(
                                            Input::new(&self.quest_ui.instruction_input).xsmall(),
                                        ),
                                    )
                                    .child(
                                        Button::new("quest-run-send-instruction-btn")
                                            .xsmall()
                                            .primary()
                                            .label(t(lang, "送信", "Send"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                let text = this
                                                    .quest_ui
                                                    .instruction_input
                                                    .read(cx)
                                                    .value()
                                                    .to_string();
                                                let ok = match &target_clone {
                                                    None => this
                                                        .send_additional_instruction_to_leader(
                                                            &qid_send, &text, cx,
                                                        ),
                                                    Some(mid) => this
                                                        .send_additional_instruction_to_member(
                                                            &rid_send, mid, None, &text, cx,
                                                        ),
                                                };
                                                if ok {
                                                    this.quest_ui.instruction_target = None;
                                                    this.quest_ui.instruction_input.update(
                                                        cx,
                                                        |s, cx| s.set_value("", window, cx),
                                                    );
                                                }
                                            })),
                                    )
                                    .child(
                                        Button::new("quest-run-cancel-instruction-btn")
                                            .xsmall()
                                            .ghost()
                                            .label(t(lang, "閉じる", "Close"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.quest_ui.instruction_target = None;
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    );
                }

                // Runtime Tasks + Dependencies + Artifacts + Attempts
                let run_can_retry = matches!(
                    run.status,
                    QuestRunStatus::Running | QuestRunStatus::Paused
                );
                let run_is_running = run.status == QuestRunStatus::Running;
                let run_id_for_tasks = run.id.clone();
                for (t_idx, t_item) in cached_run_tasks.iter().enumerate() {
                    let t_color = match t_item.status {
                        QuestTaskStatus::Completed => status_green(),
                        QuestTaskStatus::Running | QuestTaskStatus::CompletionReported => {
                            accent_text()
                        }
                        QuestTaskStatus::Blocked | QuestTaskStatus::Interrupted => status_amber(),
                        QuestTaskStatus::Failed | QuestTaskStatus::Cancelled => status_red(),
                        _ => theme.muted_foreground.into(),
                    };
                    let deps_str = if t_item.depends_on.is_empty() {
                        String::new()
                    } else {
                        format!(" ← {}", t_item.depends_on.join(", "))
                    };
                    let task_attempts: Vec<&TaskAttempt> = cached_run_attempts
                        .iter()
                        .filter(|a| a.task_id == t_item.id)
                        .collect();
                    let attempts_summary = if task_attempts.is_empty() {
                        String::new()
                    } else {
                        let list: Vec<String> = task_attempts
                            .iter()
                            .map(|a| format!("#{}({})", a.attempt_number, a.status.as_str()))
                            .collect();
                        format!(" | attempts: {}", list.join(", "))
                    };
                    let can_retry_task = run_can_retry
                        && matches!(
                            t_item.status,
                            QuestTaskStatus::Failed | QuestTaskStatus::Blocked
                        )
                        && t_item.active_attempt_id.is_none()
                        && (t_item.attempt_count <= t_item.max_retries
                            || t_item.failure_kind == Some(TaskFailureKind::QuotaExhausted))
                        && !same_core::is_dependency_blocked(t_item, cached_run_tasks);
                    let can_dispatch_ready = run_is_running
                        && t_item.status == QuestTaskStatus::Ready
                        && t_item.active_attempt_id.is_none();
                    let retry_tid = t_item.id.clone();
                    let dispatch_rid = run_id_for_tasks.clone();

                    let mut t_row = div()
                        .v_flex()
                        .gap_0p5()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(theme.sidebar.opacity(0.6))
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(format!(
                                            "[{}] {}{}",
                                            t_item.planned_task_id, t_item.title, deps_str
                                        )),
                                )
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(t_color)
                                                .child(format!(
                                                    "{}{}",
                                                    t_item.status.as_str(),
                                                    attempts_summary
                                                )),
                                        )
                                        .when(can_dispatch_ready, |el| {
                                            el.child(
                                                Button::new(("quest-run-task-dispatch", t_idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .label(t(lang, "実行", "Dispatch"))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.dispatch_ready_quest_tasks(
                                                            &dispatch_rid,
                                                            cx,
                                                        );
                                                        this.refresh_active_quest_state();
                                                        cx.notify();
                                                    })),
                                            )
                                        })
                                        .when(can_retry_task, |el| {
                                            el.child(
                                                Button::new(("quest-run-task-retry", t_idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .label(t(lang, "再試行", "Retry"))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.retry_quest_task_execution(
                                                            &retry_tid,
                                                            cx,
                                                        );
                                                    })),
                                            )
                                        }),
                                ),
                        );

                    if let Some(ref res) = t_item.result_summary {
                        t_row = t_row.child(
                            div()
                                .pl_2()
                                .text_xs()
                                .text_color(status_green())
                                .child(format!("✓ {res}")),
                        );
                    }
                    if let Some(ref reason) = t_item.blocker_reason {
                        t_row = t_row.child(
                            div()
                                .pl_2()
                                .text_xs()
                                .text_color(status_amber())
                                .child(format!("⚠ {reason}")),
                        );
                    }
                    if let Some(ref err) = t_item.error {
                        let fk = t_item
                            .failure_kind
                            .map(|k| format!("[{}] ", k.as_str()))
                            .unwrap_or_default();
                        t_row = t_row.child(
                            div()
                                .pl_2()
                                .text_xs()
                                .text_color(status_red())
                                .child(format!("✖ {fk}{err}")),
                        );
                    }
                    for art in &t_item.artifacts {
                        t_row = t_row.child(
                            div()
                                .pl_2()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!(
                                    "📎 [{}] {}: {}",
                                    art.kind.as_str(),
                                    art.label,
                                    art.value
                                )),
                        );
                    }
                    run_box = run_box.child(t_row);
                }

                body = body.child(run_box);
            }

            panel = panel.child(body);
        }

        Some(panel.into_any_element())
    }

    /// Priority Action Dock pinned at the top of the Quest panel (always visible even when
    /// context details are collapsed, and separate from the scrollable details area).
    /// Renders in priority order:
    /// 1. Completion confirmation banner (`AwaitingCompletion`)
    /// 2. Open unanswered question cards (`QuestQuestionStatus::Open`)
    /// 3. Pending plan approval card (`QuestPlanStatus::Proposed` + `AwaitingApproval`)
    #[allow(clippy::too_many_arguments)]
    fn render_quest_priority_dock(
        &self,
        quest: &Quest,
        open_questions: &[&QuestQuestion],
        cached_plan: Option<&QuestPlan>,
        cached_run: Option<&QuestRun>,
        priority: &QuestPrioritySummary,
        running: bool,
        any_quest_session_running: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;

        let mut dock = div()
            .id("quest-priority-dock")
            .v_flex()
            .gap_2()
            .px_4()
            .py_2()
            .bg(theme.background)
            .border_t_1()
            .border_color(theme.border)
            .max_h(px(300.0))
            .overflow_y_scroll();

        // 1. Completion Confirmation Banner
        if priority.needs_completion_confirmation {
            let qid_complete = quest.id.clone();
            let qid_artifacts = quest.id.clone();
            let eval_summary = cached_run.and_then(|r| r.leader_summary.as_deref());

            let mut banner = div()
                .v_flex()
                .gap_1p5()
                .p_2p5()
                .rounded_md()
                .bg(status_green().opacity(0.08))
                .border_1()
                .border_color(status_green().opacity(0.6))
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
                                        .text_color(status_green())
                                        .child(t(
                                            lang,
                                            "完了確認待ち — クエスト完了を承認してください",
                                            "Awaiting Completion — Review deliverables and confirm",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(t(
                                            lang,
                                            "Party Leader が全タスクの評価を完了しました。成果物を確認してから完了を確定できます。",
                                            "Party Leader has evaluated all tasks. Inspect artifacts and confirm Quest completion.",
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1p5()
                                .flex_shrink_0()
                                .child(
                                    Button::new("quest-priority-inspect-artifacts-btn")
                                        .xsmall()
                                        .outline()
                                        .label(t(lang, "成果物を確認", "Inspect Artifacts"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.open_quest_board(
                                                Some(qid_artifacts.clone()),
                                                Some(super::quest_board::QuestBoardTab::Artifacts),
                                            );
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("quest-priority-complete-btn")
                                        .xsmall()
                                        .primary()
                                        .disabled(running || any_quest_session_running)
                                        .label(t(lang, "✓ 完了確認ビュー…", "✓ Review & Clear…"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_quest_clear_confirmation(
                                                &qid_complete,
                                                window,
                                                cx,
                                            );
                                        })),
                                ),
                        ),
                );

            if let Some(summary) = eval_summary {
                banner = banner.child(
                    div()
                        .p_1p5()
                        .rounded_sm()
                        .bg(theme.sidebar)
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(format!(
                            "{}: {}",
                            t(lang, "Leader 評価", "Leader Evaluation"),
                            summary
                        )),
                );
            }
            dock = dock.child(banner);
        }

        // 2. Unanswered Open Questions Card
        if !open_questions.is_empty() {
            let mut q_card = div()
                .v_flex()
                .gap_1p5()
                .p_2p5()
                .rounded_md()
                .bg(status_amber().opacity(0.07))
                .border_1()
                .border_color(status_amber().opacity(0.65))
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
                                    "{} ({})",
                                    t(
                                        lang,
                                        "要回答: Party Leader からの確認事項",
                                        "Action Required: Open Questions from Party Leader",
                                    ),
                                    open_questions.len()
                                )),
                        ),
                );

            for (idx, q) in open_questions.iter().enumerate() {
                let qid_btn = q.id.clone();
                let qid_dismiss = q.id.clone();
                let qid_toggle = q.id.clone();
                let is_answering =
                    self.quest_ui.answering_question_id.as_deref() == Some(q.id.as_str());

                let mut row = div()
                    .v_flex()
                    .gap_1()
                    .p_2()
                    .rounded_sm()
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border);

                row = row.child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .child(format!("❓ {}", q.question)),
                        )
                        .child(
                            div()
                                .h_flex()
                                .gap_1()
                                .flex_shrink_0()
                                .child(
                                    Button::new(("quest-q-reply-toggle", idx))
                                        .xsmall()
                                        .outline()
                                        .label(t(lang, "自由回答", "Reply"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            if this.quest_ui.answering_question_id.as_deref()
                                                == Some(qid_toggle.as_str())
                                            {
                                                this.quest_ui.answering_question_id = None;
                                            } else {
                                                this.quest_ui.answering_question_id =
                                                    Some(qid_toggle.clone());
                                                this.quest_ui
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
                                    Button::new(("quest-q-dismiss", idx))
                                        .xsmall()
                                        .ghost()
                                        .label(t(lang, "スキップ", "Dismiss"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.dismiss_quest_question_ui(&qid_dismiss, cx);
                                        })),
                                ),
                        ),
                );

                if !q.options.is_empty() {
                    let mut opts_row = div().h_flex().flex_wrap().gap_1();
                    for (opt_idx, opt) in q.options.iter().enumerate() {
                        let qid_opt = q.id.clone();
                        let opt_val = opt.clone();
                        opts_row = opts_row.child(
                            Button::new(("quest-q-opt", idx * 32 + opt_idx))
                                .xsmall()
                                .outline()
                                .label(opt.clone())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.answer_quest_question_ui(&qid_opt, opt_val.clone(), cx);
                                })),
                        );
                    }
                    row = row.child(opts_row);
                }

                if is_answering {
                    row = row.child(
                        div()
                            .h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                div().flex_1().child(
                                    Input::new(&self.quest_ui.question_answer_input).small(),
                                ),
                            )
                            .child(
                                Button::new(("quest-q-submit", idx))
                                    .xsmall()
                                    .primary()
                                    .label(t(lang, "送信", "Save"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let val = this
                                            .quest_ui
                                            .question_answer_input
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_string();
                                        if !val.is_empty() {
                                            this.answer_quest_question_ui(&qid_btn, val, cx);
                                        }
                                    })),
                            ),
                    );
                }

                q_card = q_card.child(row);
            }
            dock = dock.child(q_card);
        }

        // 3. Pending Plan Approval Card
        if priority.has_pending_plan_approval {
            if let Some(plan) = cached_plan {
                dock = dock.child(self.render_quest_plan_card(quest, plan, true, running, cx));
            }
        }

        dock.into_any_element()
    }

    fn render_quest_plan_card(
        &self,
        quest: &Quest,
        plan: &QuestPlan,
        can_edit_and_approve: bool,
        running: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let members_to_show = if can_edit_and_approve {
            self.quest_ui
                .draft_members_by_plan
                .get(&plan.id)
                .filter(|m| !m.is_empty())
                .map(Vec::as_slice)
                .unwrap_or(&plan.party_members)
        } else {
            &plan.party_members
        };
        let show_details = !can_edit_and_approve || self.quest_ui.pending_plan_expanded;

        let qid_dag = quest.id.clone();
        let qid_revise = quest.id.clone();
        let qid_approve = quest.id.clone();
        let pid_approve = plan.id.clone();
        let rev_approve = plan.revision;

        let mut plan_box = div()
            .v_flex()
            .gap_1p5()
            .p_2p5()
            .rounded_md()
            .bg(if can_edit_and_approve {
                status_amber().opacity(0.06)
            } else {
                theme.background.into()
            })
            .border_1()
            .border_color(if can_edit_and_approve {
                status_amber().opacity(0.65)
            } else if plan.status == QuestPlanStatus::Approved {
                status_green().opacity(0.5)
            } else {
                theme.border.into()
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
                            .gap_1p5()
                            .min_w_0()
                            .when(can_edit_and_approve, |el| {
                                el.child(
                                    Button::new("quest-pending-plan-toggle")
                                        .xsmall()
                                        .ghost()
                                        .label(if show_details { "▾" } else { "▸" })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.quest_ui.pending_plan_expanded =
                                                !this.quest_ui.pending_plan_expanded;
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(if can_edit_and_approve {
                                        status_amber()
                                    } else {
                                        theme.foreground.into()
                                    })
                                    .child(if can_edit_and_approve {
                                        format!(
                                            "{} v{}",
                                            t(lang, "承認待ちの実行計画", "Pending Plan Approval"),
                                            plan.revision
                                        )
                                    } else {
                                        format!(
                                            "{} v{} [{}]",
                                            t(lang, "実行計画", "Execution Plan"),
                                            plan.revision,
                                            plan.status.as_str()
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "{} {} · {} {}",
                                        members_to_show.len(),
                                        t(lang, "メンバー", "members"),
                                        plan.tasks.len(),
                                        t(lang, "タスク", "tasks"),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1p5()
                            .flex_shrink_0()
                            .when(plan.status == QuestPlanStatus::Approved, |el| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(status_green())
                                        .child(t(
                                            lang,
                                            "✓ 承認済み（変更時は新リビジョンを作成）",
                                            "✓ Approved (immutable; edits create a new revision)",
                                        )),
                                )
                            })
                            .when(can_edit_and_approve, |el| {
                                let qid_reject = quest.id.clone();
                                let pid_reject = plan.id.clone();
                                let running_run_id = self
                                    .quest_ui
                                    .latest_run
                                    .as_ref()
                                    .filter(|r| {
                                        quest.status == QuestStatus::Running
                                            && r.status == QuestRunStatus::Running
                                    })
                                    .map(|r| r.id.clone());
                                el.child(
                                    Button::new("quest-plan-inspect-dag-btn")
                                        .xsmall()
                                        .outline()
                                        .label(t(lang, "DAG で確認", "Inspect DAG"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.open_quest_board(
                                                Some(qid_dag.clone()),
                                                Some(super::quest_board::QuestBoardTab::Dag),
                                            );
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("quest-reject-plan-btn")
                                        .xsmall()
                                        .ghost()
                                        .disabled(running)
                                        .label(t(lang, "却下", "Reject"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.reject_quest_plan_proposal(
                                                &qid_reject,
                                                &pid_reject,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("quest-request-revision-btn")
                                        .xsmall()
                                        .ghost()
                                        .disabled(running)
                                        .label(t(lang, "修正を依頼", "Request Revision"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.request_plan_revision(&qid_revise, window, cx);
                                            cx.notify();
                                        })),
                                )
                                .child(if let Some(rid_p) = running_run_id {
                                    Button::new("quest-pause-approve-plan-btn")
                                        .xsmall()
                                        .primary()
                                        .label(format!(
                                            "{} (v{})",
                                            t(lang, "一時停止して承認", "Pause & Approve"),
                                            rev_approve
                                        ))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.pause_and_approve_quest_plan(
                                                &qid_approve,
                                                &rid_p,
                                                &pid_approve,
                                                rev_approve,
                                                cx,
                                            );
                                        }))
                                } else {
                                    Button::new("quest-approve-plan-btn")
                                        .xsmall()
                                        .primary()
                                        .disabled(running)
                                        .label(format!(
                                            "{} (v{})",
                                            t(lang, "計画を承認", "Approve Plan"),
                                            rev_approve
                                        ))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.approve_active_quest_plan(
                                                &qid_approve,
                                                &pid_approve,
                                                rev_approve,
                                                cx,
                                            );
                                        }))
                                })
                            }),
                    ),
            );

        if show_details {
            if !plan.summary.is_empty() {
                plan_box = plan_box.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(plan.summary.clone()),
                );
            }

            // Party members header + 1-click "All Full Access" button
            let pid_all_fa = plan.id.clone();
            plan_box = plan_box.child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(format!(
                                "{} ({})",
                                t(lang, "パーティ編成案", "Party Roster"),
                                members_to_show.len()
                            )),
                    )
                    .when(
                        plan.status == QuestPlanStatus::Proposed && !members_to_show.is_empty(),
                        |el| {
                            el.child(
                                Button::new(gpui::SharedString::from(format!(
                                    "quest-plan-all-full-access-{}",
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
            );

            for (m_idx, m) in members_to_show.iter().enumerate() {
                let provider_label = m
                    .provider_id
                    .as_deref()
                    .unwrap_or("default-provider")
                    .to_string();
                let model_suffix = m
                    .model
                    .as_deref()
                    .map(|md| format!(" / {md}"))
                    .unwrap_or_default();
                let mode_label = approval_mode_short(m.approval_mode);
                plan_box = plan_box.child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(theme.sidebar)
                        .child(
                            div()
                                .v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(format!("{} [{}] ({})", m.name, m.role, m.id)),
                                )
                                .when(!m.description.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(m.description.clone()),
                                    )
                                })
                                .when(!m.skills.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(format!("Skills: {}", m.skills.join(", "))),
                                    )
                                })
                                .when(!m.constraints.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(format!(
                                                "{}: {}",
                                                t(lang, "制約", "Constraints"),
                                                m.constraints.join(" / ")
                                            )),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1()
                                .flex_shrink_0()
                                .child(if can_edit_and_approve {
                                    let pid_cycle = plan.id.clone();
                                    Button::new(("quest-member-provider", m_idx))
                                        .xsmall()
                                        .outline()
                                        .label(format!("{provider_label}{model_suffix}"))
                                        .tooltip(t(
                                            lang,
                                            "クリックでプロバイダを切り替え",
                                            "Click to cycle provider",
                                        ))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.cycle_draft_member_provider(&pid_cycle, m_idx);
                                            cx.notify();
                                        }))
                                        .into_any_element()
                                } else {
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(format!("{provider_label}{model_suffix}"))
                                        .into_any_element()
                                })
                                .child(if can_edit_and_approve {
                                    let pid_mode = plan.id.clone();
                                    Button::new(("quest-member-mode", m_idx))
                                        .xsmall()
                                        .ghost()
                                        .label(mode_label)
                                        .tooltip(t(
                                            lang,
                                            "クリックで権限モードを切り替え",
                                            "Click to cycle permission mode",
                                        ))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.cycle_draft_member_approval_mode(&pid_mode, m_idx);
                                            cx.notify();
                                        }))
                                        .into_any_element()
                                } else {
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(mode_label)
                                        .into_any_element()
                                }),
                        ),
                );
            }

            // Planned tasks
            plan_box = plan_box.child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(format!(
                        "{} ({})",
                        t(lang, "タスク計画", "Planned Tasks"),
                        plan.tasks.len()
                    )),
            );

            for task in &plan.tasks {
                let deps = if task.depends_on.is_empty() {
                    String::new()
                } else {
                    format!(" ← {}", task.depends_on.join(", "))
                };
                let parallel_tag = if task.can_run_parallel {
                    " [Parallel]"
                } else {
                    ""
                };
                plan_box = plan_box.child(
                    div()
                        .v_flex()
                        .gap_0p5()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(theme.sidebar.opacity(0.6))
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(format!(
                                            "• [{}] {}{}{}",
                                            task.id, task.title, deps, parallel_tag
                                        )),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .flex_shrink_0()
                                        .text_color(theme.muted_foreground)
                                        .child(format!("@{}", task.assigned_member_id)),
                                ),
                        )
                        .when(!task.description.is_empty(), |el| {
                            el.child(
                                div()
                                    .pl_3()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(task.description.clone()),
                            )
                        })
                        .when(!task.acceptance_criteria.is_empty(), |el| {
                            el.child(
                                div()
                                    .pl_3()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "{}: {}",
                                        t(lang, "受入条件", "Acceptance"),
                                        task.acceptance_criteria.join(" / ")
                                    )),
                            )
                        }),
                );
            }
        }

        plan_box.into_any_element()
    }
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
        let summary3 = compute_quest_priority_summary(&q_running, &questions[1..], Some(&p_approved));
        assert!(!summary3.any_priority_action());
    }

    #[test]
    fn context_summary_preview_truncates_by_lines_and_chars_safely() {
        let short = "line 1\nline 2";
        let (out, trunc) = preview_context_summary(short, 200, 3);
        assert_eq!(out, short);
        assert!(!trunc);

        let multi = "一\n二\n三\n四";
        let (out2, trunc2) = preview_context_summary(multi, 200, 3);
        assert_eq!(out2, "一\n二\n三…");
        assert!(trunc2);

        let long_jp = "あいうえおかきくけこ";
        let (out3, trunc3) = preview_context_summary(long_jp, 5, 3);
        assert_eq!(out3, "あいうえお…");
        assert!(trunc3);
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
}
