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
    ApprovalMode, ContextManager, LeaderEvent, PartyMemberRuntime, PartyMemberStatus,
    PlannedPartyMember, Quest, QuestPlan, QuestPlanStatus, QuestQuestion, QuestQuestionStatus,
    QuestRun, QuestRunStatus, QuestStatus, QuestTaskRuntime, QuestTaskStatus, Session, TaskAttempt,
};
use std::collections::HashMap;

pub(super) struct QuestUiState {
    pub expanded: bool,
    pub active_quest_id: Option<String>,
    pub latest_plan: Option<QuestPlan>,
    pub questions: Vec<QuestQuestion>,
    pub latest_run: Option<QuestRun>,
    pub run_members: Vec<PartyMemberRuntime>,
    pub run_tasks: Vec<QuestTaskRuntime>,
    pub run_attempts: Vec<TaskAttempt>,
    pub pending_leader_events: Vec<LeaderEvent>,
    /// Leader event IDs currently in flight per leader session; only marked delivered in SQLite
    /// after the corresponding Leader turn finishes with `Succeeded`.
    pub in_flight_leader_events: HashMap<String, Vec<String>>,
    /// Quest run IDs that have tasks deferred due to temporary global concurrency limits,
    /// tracked independently of the currently selected project in the UI.
    pub deferred_dispatch_runs: Vec<String>,
    /// Coalesces deferred-dispatch retry timers so at most one timer is pending at a time.
    pub deferred_retry_scheduled: bool,
    /// Editable per-plan copies of `party_members` keyed by `plan.id`, preserved across
    /// session switches until the plan is approved or superseded.
    pub draft_members_by_plan: HashMap<String, Vec<PlannedPartyMember>>,
    /// Currently selected question for free-text answer input.
    pub answering_question_id: Option<String>,
    pub question_answer_input: Entity<InputState>,
}

impl QuestUiState {
    pub fn new(window: &mut Window, cx: &mut Context<SameAppView>) -> Self {
        let question_answer_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("回答を入力... / Type your answer...")
        });
        Self {
            expanded: true,
            active_quest_id: None,
            latest_plan: None,
            questions: Vec::new(),
            latest_run: None,
            run_members: Vec::new(),
            run_tasks: Vec::new(),
            run_attempts: Vec::new(),
            pending_leader_events: Vec::new(),
            in_flight_leader_events: HashMap::new(),
            deferred_dispatch_runs: Vec::new(),
            deferred_retry_scheduled: false,
            draft_members_by_plan: HashMap::new(),
            answering_question_id: None,
            question_answer_input,
        }
    }
}

fn quest_status_badge_label(status: QuestStatus, lang: same_core::Language) -> &'static str {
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

fn approval_mode_short(mode: Option<ApprovalMode>) -> &'static str {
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
        let (run_members, run_tasks, run_attempts, pending_leader_events) =
            if let Some(ref run) = latest_run {
                (
                    self.storage.list_party_members(&run.id).unwrap_or_default(),
                    self.storage.list_quest_tasks(&run.id).unwrap_or_default(),
                    self.storage.list_task_attempts(&run.id).unwrap_or_default(),
                    self.storage
                        .list_pending_leader_events(&run.id)
                        .unwrap_or_default(),
                )
            } else {
                (Vec::new(), Vec::new(), Vec::new(), Vec::new())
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
    }

    /// Creates a new session bound as the Party Leader for `quest` and selects it.
    /// When `inherited_workdir` is provided (e.g. promoting an isolated worktree session),
    /// the leader session points to the same workspace path in `Shared` mode (without taking
    /// worktree deletion ownership) so it can inspect the promoted context directly.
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
                let default_mode = self.config.default_approval_mode;
                let _ = self
                    .storage
                    .set_session_approval_mode(&sess.id, Some(default_mode));
                sess.approval_mode = Some(default_mode);
                if effort.is_some() {
                    let _ = self.storage.set_session_effort(&sess.id, effort.as_deref());
                    sess.effort = effort;
                }
                if let Some(src_wd) = inherited_workdir {
                    let inherited_mode = if src_wd.mode == same_core::WorkdirMode::ReadOnly {
                        same_core::WorkdirMode::ReadOnly
                    } else {
                        same_core::WorkdirMode::Shared
                    };
                    let sw = same_core::SessionWorkdir {
                        session_id: sess.id.clone(),
                        mode: inherited_mode,
                        path: src_wd.path,
                        base_branch: src_wd.base_branch,
                        branch_name: src_wd.branch_name,
                        is_worktree: false,
                        created_at: chrono::Utc::now(),
                    };
                    let _ = self.storage.upsert_session_workdir(&sw);
                    self.session_workdirs.insert(sess.id.clone(), sw);
                } else if let Some(workdir) = self.current_project().map(|p| p.workdir.clone()) {
                    self.apply_default_workdir_mode(&sess.id, &workdir);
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
            let t_str = self.session_title(&session);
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
        let Some(pid) = self.selected_project_id.clone() else {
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
        let Some(pid) = self.selected_project_id.clone() else {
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
                self.refresh_active_quest_state();
                cx.notify();
            }
            Err(err) => self.note(NoteKind::Warning, format!("{err:#}")),
        }
    }

    pub(super) fn dismiss_quest_question_ui(&mut self, question_id: &str, cx: &mut Context<Self>) {
        let Some(pid) = self.selected_project_id.clone() else {
            return;
        };
        match self.storage.dismiss_quest_question(question_id, &pid) {
            Ok(_) => {
                if self.quest_ui.answering_question_id.as_deref() == Some(question_id) {
                    self.quest_ui.answering_question_id = None;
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
        let open_question_count = cached_questions
            .iter()
            .filter(|q| q.status == QuestQuestionStatus::Open)
            .count();

        let status_color = match quest.status {
            QuestStatus::Approved | QuestStatus::Completed => status_green(),
            QuestStatus::AwaitingApproval | QuestStatus::AwaitingCompletion => status_amber(),
            QuestStatus::Archived | QuestStatus::Paused => theme.muted_foreground.into(),
            _ => accent_text(),
        };

        let qid_handover = quest.id.clone();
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
                                    .child(format!("🎯 {}", quest.title)),
                            )
                            .child(
                                div()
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
                                el.child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(theme.primary.opacity(0.14))
                                        .text_xs()
                                        .text_color(accent_text())
                                        .child("Party Leader"),
                                )
                            })
                            .when(!is_leader && has_leader_assigned, |el| {
                                el.child(
                                    div()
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
                            .when(open_question_count > 0, |el| {
                                el.child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(status_amber().opacity(0.18))
                                        .text_xs()
                                        .text_color(status_amber())
                                        .child(format!(
                                            "{} {}",
                                            open_question_count,
                                            t(lang, "件の質問", "open question(s)")
                                        )),
                                )
                            })
                            .when(
                                !expanded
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
                            .when(quest.status == QuestStatus::AwaitingCompletion, |el| {
                                let qid_complete = quest.id.clone();
                                el.child(
                                    Button::new("quest-complete-run-btn")
                                        .xsmall()
                                        .primary()
                                        .disabled(running || any_quest_session_running)
                                        .label(t(lang, "✓ クエストを完了", "✓ Complete Quest"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.complete_quest_execution(&qid_complete, cx);
                                        })),
                                )
                            })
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

        if expanded {
            let mut body = div()
                .id("quest-panel-body")
                .v_flex()
                .gap_2()
                .px_4()
                .pb_3()
                .pt_1()
                .max_h(px(320.0))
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
                    def_box = def_box.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "{}: {}",
                                t(lang, "引き継ぎコンテキスト", "Context Summary"),
                                quest.context_summary
                            )),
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

            // 2. Structured Questions (Open & Answered)
            if !cached_questions.is_empty() {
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
                            .text_color(theme.foreground)
                            .child(t(
                                lang,
                                "確認事項 (Party Leader からの質問)",
                                "Structured Questions",
                            )),
                    );

                for (idx, q) in cached_questions.iter().enumerate() {
                    let qid_btn = q.id.clone();
                    let qid_dismiss = q.id.clone();
                    let qid_toggle = q.id.clone();
                    let is_answering =
                        self.quest_ui.answering_question_id.as_deref() == Some(q.id.as_str());

                    let mut row = div().v_flex().gap_1().py_1();
                    row = row.child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(match q.status {
                                        QuestQuestionStatus::Open => theme.foreground,
                                        _ => theme.muted_foreground,
                                    })
                                    .child(format!(
                                        "{} {}",
                                        match q.status {
                                            QuestQuestionStatus::Open => "❓",
                                            QuestQuestionStatus::Answered => "✅",
                                            QuestQuestionStatus::Dismissed => "—",
                                        },
                                        q.question
                                    )),
                            )
                            .when(q.status == QuestQuestionStatus::Open, |el| {
                                el.child(
                                    div()
                                        .h_flex()
                                        .gap_1()
                                        .child(
                                            Button::new(("quest-q-reply-toggle", idx))
                                                .xsmall()
                                                .ghost()
                                                .label(t(lang, "回答", "Reply"))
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
                                                    this.dismiss_quest_question_ui(
                                                        &qid_dismiss,
                                                        cx,
                                                    );
                                                })),
                                        ),
                                )
                            }),
                    );

                    if q.status == QuestQuestionStatus::Open && !q.options.is_empty() {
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
                                        this.answer_quest_question_ui(
                                            &qid_opt,
                                            opt_val.clone(),
                                            cx,
                                        );
                                    })),
                            );
                        }
                        row = row.child(opts_row);
                    }

                    if q.status == QuestQuestionStatus::Open && is_answering {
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

                    if let Some(ref ans) = q.answer {
                        row = row.child(
                            div()
                                .text_xs()
                                .text_color(status_green())
                                .child(format!("↳ {ans}")),
                        );
                    }
                    q_section = q_section.child(row);
                }
                body = body.child(q_section);
            }

            // 3. Latest Execution Plan (Party Roster + Task DAG + Approval Bar)
            if let Some(plan) = cached_plan {
                let can_edit_and_approve = plan.status == QuestPlanStatus::Proposed
                    && quest.status == QuestStatus::AwaitingApproval;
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

                let mut plan_box = div()
                    .v_flex()
                    .gap_1p5()
                    .p_2()
                    .rounded_md()
                    .bg(theme.background)
                    .border_1()
                    .border_color(if can_edit_and_approve {
                        status_amber().opacity(0.6)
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
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.foreground)
                                    .child(format!(
                                        "{} v{} [{}]",
                                        t(lang, "実行計画", "Execution Plan"),
                                        plan.revision,
                                        plan.status.as_str()
                                    )),
                            )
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
                            }),
                    );

                if !plan.summary.is_empty() {
                    plan_box = plan_box.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(plan.summary.clone()),
                    );
                }

                // Party members
                plan_box = plan_box.child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(format!(
                            "{} ({})",
                            t(lang, "パーティ編成案", "Party Roster"),
                            members_to_show.len()
                        )),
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
                                                this.cycle_draft_member_provider(
                                                    &pid_cycle, m_idx,
                                                );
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
                                                this.cycle_draft_member_approval_mode(
                                                    &pid_mode, m_idx,
                                                );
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

                // Explicit Approval Action Bar
                if can_edit_and_approve {
                    let qid_revise = quest.id.clone();
                    let qid_approve = quest.id.clone();
                    let pid_approve = plan.id.clone();
                    let rev_approve = plan.revision;
                    plan_box = plan_box.child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .pt_1()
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
                            .child(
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
                                    })),
                            ),
                    );
                }

                body = body.child(plan_box);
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
                                    })
                            }),
                    );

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

                    run_box = run_box.child(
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
                                            .child(format!("{prov_label}{model_label}{wt_label}")),
                                    ),
                            )
                            .when_some(member_sid, |el, sid| {
                                el.child(
                                    Button::new(("quest-run-member-open", m_idx))
                                        .xsmall()
                                        .ghost()
                                        .label(t(lang, "セッションを開く", "Open Session"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.select_session(sid.clone(), window, cx);
                                            cx.notify();
                                        })),
                                )
                            }),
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
                        && t_item.attempt_count <= t_item.max_retries
                        && !same_core::is_dependency_blocked(t_item, &cached_run_tasks);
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
}
