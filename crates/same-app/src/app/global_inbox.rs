//! Global "needs action" inbox and the per-Quest digest cache it shares with the sidebar
//! Quest rows and the Quest Board left rail.
//!
//! * [`QuestDigest`] — one cheap summary per Quest of **every** project (status, open
//!   questions, pending plan, task progress, run). Refreshed from SQLite together with the
//!   active Quest state, so render never queries storage.
//! * [`InboxItem`] — one line of the global inbox. [`build_inbox_items`] is a pure function
//!   over plain data; [`SameAppView::collect_inbox_items`] only gathers that data.
//! * Title bar indicator (bell + count) and an anchored panel with j/k/↑/↓ + Enter.
//!
//! Human in Control: activating an item only **navigates** to the existing review surface
//! (plan review, Quest Clear confirmation, the permission / question card in its session,
//! the worktree confirmation banner). Nothing is approved from the inbox itself.

use super::quest::{compute_quest_priority_summary, quest_task_progress, QuestPrioritySummary};
use super::*;
use gpui_kit_assets::IconName as LucideIcon;
use same_core::{QuestPlanStatus, QuestQuestionStatus, QuestRunStatus, QuestStatus};

// ---------------------------------------------------------------------------------------
// Quest digest (shared by sidebar rows, Board rail and the inbox)
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct QuestDigest {
    pub project_id: String,
    pub quest_id: String,
    pub title: String,
    pub status: QuestStatus,
    pub has_parent: bool,
    pub leader_session_id: Option<String>,
    pub priority: QuestPrioritySummary,
    /// `(done, total)` of the latest run's live tasks.
    pub progress: Option<(usize, usize)>,
    pub stuck: usize,
    pub run_id: Option<String>,
    pub run_status: Option<QuestRunStatus>,
    /// First open Leader question `(question id, text)`.
    pub first_question: Option<(String, String)>,
    pub plan_revision: Option<i64>,
    pub member_proposal: bool,
}

impl QuestDigest {
    /// A digest with only the Quest's own fields (no plan / questions / run loaded).
    pub(super) fn minimal(q: &Quest) -> Self {
        Self {
            project_id: q.project_id.clone(),
            quest_id: q.id.clone(),
            title: q.title.clone(),
            status: q.status,
            has_parent: q.parent_quest_id.is_some(),
            leader_session_id: q.leader_session_id.clone(),
            priority: QuestPrioritySummary {
                needs_completion_confirmation: q.status == QuestStatus::AwaitingCompletion,
                open_question_count: 0,
                has_pending_plan_approval: false,
            },
            progress: None,
            stuck: 0,
            run_id: None,
            run_status: None,
            first_question: None,
            plan_revision: None,
            member_proposal: false,
        }
    }

    /// Number of Quest-level gate items (plan approval, completion, open questions).
    pub(super) fn gate_count(&self) -> usize {
        usize::from(self.priority.needs_completion_confirmation)
            + usize::from(self.priority.has_pending_plan_approval)
            + self.priority.open_question_count
    }

    pub(super) fn group(&self, extra_actions: usize) -> RailGroup {
        rail_group(
            self.status,
            self.run_status,
            self.gate_count() + extra_actions,
        )
    }

    pub(super) fn progress_label(&self) -> Option<String> {
        self.progress.map(|(d, t)| format!("{d}/{t}"))
    }
}

/// Status groups of the sidebar Quest list and the Board left rail, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum RailGroup {
    NeedsAction,
    Running,
    Planning,
    Done,
}

impl RailGroup {
    pub(super) const ALL: [RailGroup; 4] = [
        RailGroup::NeedsAction,
        RailGroup::Running,
        RailGroup::Planning,
        RailGroup::Done,
    ];

    pub(super) fn label(self, lang: Language) -> &'static str {
        match self {
            RailGroup::NeedsAction => t(lang, "要対応", "Needs action"),
            RailGroup::Running => t(lang, "実行中", "Running"),
            RailGroup::Planning => t(lang, "計画中", "Planning"),
            RailGroup::Done => t(lang, "完了", "Done"),
        }
    }
}

/// Groups a Quest for the rail: anything waiting for the user first, then running,
/// planning, and finished (collapsed by default).
pub(super) fn rail_group(
    status: QuestStatus,
    run_status: Option<QuestRunStatus>,
    action_count: usize,
) -> RailGroup {
    if matches!(status, QuestStatus::Completed | QuestStatus::Archived) {
        return RailGroup::Done;
    }
    if action_count > 0 {
        return RailGroup::NeedsAction;
    }
    let run_live = matches!(
        run_status,
        Some(QuestRunStatus::Running | QuestRunStatus::Pausing | QuestRunStatus::Paused)
    );
    if run_live
        || matches!(
            status,
            QuestStatus::Running
                | QuestStatus::Active
                | QuestStatus::Paused
                | QuestStatus::AwaitingCompletion
        )
    {
        RailGroup::Running
    } else {
        RailGroup::Planning
    }
}

/// Dot color of a Quest status (shared by sidebar rows and the Board rail).
pub(super) fn quest_dot_color(status: QuestStatus, muted: Hsla) -> Hsla {
    match status {
        QuestStatus::Approved | QuestStatus::Completed => status_green().into(),
        QuestStatus::AwaitingApproval | QuestStatus::AwaitingCompletion => status_amber().into(),
        QuestStatus::Archived | QuestStatus::Paused => muted,
        _ => accent_text().into(),
    }
}

// ---------------------------------------------------------------------------------------
// Inbox items
// ---------------------------------------------------------------------------------------

/// Urgency; the derived order (`Critical` first) is the display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum InboxSeverity {
    Critical,
    Warning,
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InboxKind {
    Permission,
    UserInput,
    Worktree,
    Quota,
    PlanApproval,
    Completion,
    Question,
    Recovery,
    Triage,
    Alert,
}

impl InboxKind {
    fn label(self, lang: Language) -> &'static str {
        match self {
            InboxKind::Permission => t(lang, "権限要求", "Permission"),
            InboxKind::UserInput => t(lang, "入力待ち", "Input needed"),
            InboxKind::Worktree => t(lang, "Worktree 確認", "Worktree"),
            InboxKind::Quota => t(lang, "利用枠超過", "Quota exceeded"),
            InboxKind::PlanApproval => t(lang, "計画の承認", "Plan approval"),
            InboxKind::Completion => t(lang, "完了確認", "Completion"),
            InboxKind::Question => t(lang, "質問", "Question"),
            InboxKind::Recovery => t(lang, "中断から復旧", "Recovered run"),
            InboxKind::Triage => t(lang, "Leader 判断中", "Leader triaging"),
            InboxKind::Alert => t(lang, "通知", "Notice"),
        }
    }

    fn icon(self) -> Icon {
        match self {
            InboxKind::Permission => Icon::new(LucideIcon::Lock),
            InboxKind::UserInput | InboxKind::Question => Icon::new(LucideIcon::CircleQuestionMark),
            InboxKind::Worktree => Icon::new(IconName::GalleryVerticalEnd),
            InboxKind::Quota => Icon::new(IconName::CircleX),
            InboxKind::PlanApproval => Icon::new(LucideIcon::Zap),
            InboxKind::Completion => Icon::new(IconName::CircleCheck),
            InboxKind::Recovery => Icon::new(IconName::TriangleAlert),
            InboxKind::Triage => Icon::new(LucideIcon::Loader),
            InboxKind::Alert => Icon::new(IconName::Bell),
        }
    }
}

/// Where Enter / click on an item goes. Every target is a review surface, never an approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum InboxTarget {
    PlanReview {
        project_id: String,
        quest_id: String,
    },
    QuestClear {
        project_id: String,
        quest_id: String,
    },
    QuestQuestion {
        project_id: String,
        quest_id: String,
        question_id: String,
    },
    QuestBoard {
        project_id: String,
        quest_id: String,
    },
    Session {
        project_id: Option<String>,
        session_id: String,
    },
    WorktreeBanner,
    Alert {
        alert_id: String,
        project_id: String,
        session_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct InboxItem {
    pub severity: InboxSeverity,
    pub kind: InboxKind,
    pub text: String,
    /// Quest / session the item belongs to.
    pub context: String,
    pub target: InboxTarget,
}

impl InboxItem {
    pub(super) fn action_label(&self, lang: Language) -> &'static str {
        match self.target {
            InboxTarget::PlanReview { .. } => t(lang, "確認して承認…", "Review & Approve…"),
            InboxTarget::QuestClear { .. } => t(lang, "完了を確認…", "Review Clear…"),
            InboxTarget::QuestQuestion { .. } => t(lang, "回答…", "Answer…"),
            InboxTarget::QuestBoard { .. } => t(lang, "ボードで確認", "Open Board"),
            InboxTarget::Session { .. } | InboxTarget::Alert { .. } => t(lang, "開く", "Open"),
            InboxTarget::WorktreeBanner => t(lang, "確認…", "Review…"),
        }
    }
}

/// A session referenced by an inbox source (title / project / Quest), resolved by the caller.
#[derive(Debug, Clone, Default)]
pub(super) struct InboxSession {
    pub title: String,
    pub project_id: Option<String>,
}

/// Plain data the inbox is built from (no `SameAppView` needed in tests).
#[derive(Default)]
pub(super) struct InboxSources<'a> {
    pub digests: Vec<&'a QuestDigest>,
    /// `(request_id, session_id, title)`.
    pub permissions: Vec<(&'a str, &'a str, &'a str)>,
    /// `(session_id, first question)`.
    pub inputs: Vec<(&'a str, String)>,
    /// `(session_id, title)` of member permission requests the Leader is triaging.
    pub triaging: Vec<(&'a str, &'a str)>,
    pub worktree: Option<String>,
    /// `(alert id, project id, session id, is error, title, detail)`.
    pub alerts: Vec<(&'a str, &'a str, &'a str, bool, &'a str, &'a str)>,
    /// `run_id -> guidance` of quota-paused runs.
    pub quota_guidance: Vec<(&'a str, &'a str)>,
    /// Run ids recovered at startup (interrupted and safely paused).
    pub recovered_runs: Vec<&'a str>,
    pub sessions: HashMap<&'a str, InboxSession>,
}

/// Builds every inbox item, sorted by severity (stable within a severity).
pub(super) fn build_inbox_items(src: &InboxSources<'_>, lang: Language) -> Vec<InboxItem> {
    let mut items = Vec::new();
    let session = |sid: &str| src.sessions.get(sid).cloned().unwrap_or_default();

    for (_, sid, title) in &src.permissions {
        let s = session(sid);
        items.push(InboxItem {
            severity: InboxSeverity::Critical,
            kind: InboxKind::Permission,
            text: (*title).to_string(),
            context: s.title,
            target: InboxTarget::Session {
                project_id: s.project_id,
                session_id: (*sid).to_string(),
            },
        });
    }
    for (sid, question) in &src.inputs {
        let s = session(sid);
        items.push(InboxItem {
            severity: InboxSeverity::Critical,
            kind: InboxKind::UserInput,
            text: question.clone(),
            context: s.title,
            target: InboxTarget::Session {
                project_id: s.project_id,
                session_id: (*sid).to_string(),
            },
        });
    }
    if let Some(msg) = &src.worktree {
        items.push(InboxItem {
            severity: InboxSeverity::Warning,
            kind: InboxKind::Worktree,
            text: msg.clone(),
            context: String::new(),
            target: InboxTarget::WorktreeBanner,
        });
    }
    for d in &src.digests {
        let quest_target = || InboxTarget::QuestBoard {
            project_id: d.project_id.clone(),
            quest_id: d.quest_id.clone(),
        };
        if let Some(run_id) = d.run_id.as_deref() {
            if let Some((_, guidance)) = src.quota_guidance.iter().find(|(r, _)| *r == run_id) {
                items.push(InboxItem {
                    severity: InboxSeverity::Critical,
                    kind: InboxKind::Quota,
                    text: (*guidance).to_string(),
                    context: d.title.clone(),
                    target: quest_target(),
                });
            }
            if src.recovered_runs.contains(&run_id) {
                items.push(InboxItem {
                    severity: InboxSeverity::Warning,
                    kind: InboxKind::Recovery,
                    text: t(
                        lang,
                        "起動時に中断された実行を安全に一時停止しました",
                        "An interrupted run was safely paused at startup",
                    )
                    .to_string(),
                    context: d.title.clone(),
                    target: quest_target(),
                });
            }
        }
        if d.priority.needs_completion_confirmation {
            items.push(InboxItem {
                severity: InboxSeverity::Warning,
                kind: InboxKind::Completion,
                text: t(
                    lang,
                    "成果物と成功条件を確認してください",
                    "Review deliverables and success criteria",
                )
                .to_string(),
                context: d.title.clone(),
                target: InboxTarget::QuestClear {
                    project_id: d.project_id.clone(),
                    quest_id: d.quest_id.clone(),
                },
            });
        }
        if d.priority.has_pending_plan_approval {
            let what = if d.member_proposal {
                t(
                    lang,
                    "メンバー / 権限変更の提案",
                    "Member / permission proposal",
                )
            } else {
                t(lang, "計画の承認待ち", "Plan awaiting approval")
            };
            items.push(InboxItem {
                severity: InboxSeverity::Warning,
                kind: InboxKind::PlanApproval,
                text: match d.plan_revision {
                    Some(rev) => format!("{what} (v{rev})"),
                    None => what.to_string(),
                },
                context: d.title.clone(),
                target: InboxTarget::PlanReview {
                    project_id: d.project_id.clone(),
                    quest_id: d.quest_id.clone(),
                },
            });
        }
        if d.priority.open_question_count > 0 {
            let (qid, text) = d.first_question.clone().unwrap_or_default();
            let text = if d.priority.open_question_count > 1 {
                match lang {
                    Language::Ja => {
                        format!("{text}（他 {} 件）", d.priority.open_question_count - 1)
                    }
                    Language::En => {
                        format!("{text} (+{} more)", d.priority.open_question_count - 1)
                    }
                }
            } else {
                text
            };
            items.push(InboxItem {
                severity: InboxSeverity::Warning,
                kind: InboxKind::Question,
                text,
                context: d.title.clone(),
                target: InboxTarget::QuestQuestion {
                    project_id: d.project_id.clone(),
                    quest_id: d.quest_id.clone(),
                    question_id: qid,
                },
            });
        }
    }
    for (sid, title) in &src.triaging {
        let s = session(sid);
        items.push(InboxItem {
            severity: InboxSeverity::Info,
            kind: InboxKind::Triage,
            text: (*title).to_string(),
            context: s.title,
            target: InboxTarget::Session {
                project_id: s.project_id,
                session_id: (*sid).to_string(),
            },
        });
    }
    for (aid, pid, sid, is_error, title, detail) in &src.alerts {
        items.push(InboxItem {
            severity: if *is_error {
                InboxSeverity::Warning
            } else {
                InboxSeverity::Info
            },
            kind: InboxKind::Alert,
            text: if detail.is_empty() {
                (*title).to_string()
            } else {
                format!("{title}: {detail}")
            },
            context: session(sid).title,
            target: InboxTarget::Alert {
                alert_id: (*aid).to_string(),
                project_id: (*pid).to_string(),
                session_id: (*sid).to_string(),
            },
        });
    }
    items.sort_by_key(|i| i.severity);
    items
}

/// Items that block someone until the user acts (the bell count); triage and plain
/// notifications are listed but not counted.
pub(super) fn actionable_count(items: &[InboxItem]) -> usize {
    items
        .iter()
        .filter(|i| !matches!(i.kind, InboxKind::Triage | InboxKind::Alert))
        .count()
}

/// Moves a list cursor by `delta`, clamped to `0..len` (no wrap).
pub(super) fn move_cursor(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let max = len as isize - 1;
    (current as isize + delta).clamp(0, max) as usize
}

// ---------------------------------------------------------------------------------------
// View state + rendering
// ---------------------------------------------------------------------------------------

pub(super) struct GlobalInboxState {
    pub open: bool,
    pub selected: usize,
    pub focus: FocusHandle,
    pub scroll: gpui::ScrollHandle,
}

impl GlobalInboxState {
    pub(super) fn new(cx: &mut Context<SameAppView>) -> Self {
        Self {
            open: false,
            selected: 0,
            focus: cx.focus_handle(),
            scroll: gpui::ScrollHandle::new(),
        }
    }
}

impl SameAppView {
    /// Builds the digest of one Quest from SQLite (4 small queries).
    fn load_quest_digest(&self, quest: &Quest) -> QuestDigest {
        let pid = quest.project_id.as_str();
        let plan = self
            .storage
            .get_latest_quest_plan(&quest.id, pid)
            .ok()
            .flatten();
        let questions = self
            .storage
            .list_quest_questions(&quest.id, pid)
            .unwrap_or_default();
        let run = self
            .storage
            .get_latest_quest_run(&quest.id, pid)
            .ok()
            .flatten();
        let tasks = run
            .as_ref()
            .map(|r| self.storage.list_quest_tasks(&r.id).unwrap_or_default())
            .unwrap_or_default();
        let priority = compute_quest_priority_summary(quest, &questions, plan.as_ref());
        let progress = quest_task_progress(&tasks);
        let first_question = questions
            .iter()
            .find(|q| q.status == QuestQuestionStatus::Open)
            .map(|q| (q.id.clone(), q.question.clone()));
        let proposed = plan
            .as_ref()
            .filter(|p| p.status == QuestPlanStatus::Proposed);
        QuestDigest {
            priority,
            progress: progress.map(|(d, t, _)| (d, t)),
            stuck: progress.map(|(_, _, s)| s).unwrap_or(0),
            run_id: run.as_ref().map(|r| r.id.clone()),
            run_status: run.as_ref().map(|r| r.status),
            first_question,
            plan_revision: proposed.map(|p| p.revision),
            member_proposal: proposed.is_some_and(|p| p.summary.starts_with("[Member Proposal]")),
            ..QuestDigest::minimal(quest)
        }
    }

    /// Rebuilds [`QuestDigest`]s for the Quests of every project from SQLite.
    pub(super) fn refresh_quest_digests(&mut self) {
        if !self.is_quest_enabled() {
            self.quest_digests.clear();
            return;
        }
        let mut digests = HashMap::new();
        for project in &self.projects {
            let pid = project.id.as_str();
            let quests = if self.selected_project_id.as_deref() == Some(pid) {
                self.quests.clone()
            } else {
                self.storage.list_quests(pid).unwrap_or_default()
            };
            for quest in &quests {
                digests.insert(quest.id.clone(), self.load_quest_digest(quest));
            }
        }
        self.quest_digests = digests;
    }

    /// Refreshes only the digest of the Quest selected on the Board (Board mutations such
    /// as plan approval, answers, run control and Clear go through `refresh_quest_board_state`).
    pub(super) fn refresh_board_quest_digest(&mut self) {
        if !self.is_quest_enabled() {
            return;
        }
        let Some(quest) = self.quest_board_selected_quest().cloned() else {
            return;
        };
        let digest = self.load_quest_digest(&quest);
        self.quest_digests.insert(quest.id.clone(), digest);
    }

    /// Updates a single Quest's cached [`QuestDigest`] from SQLite (or removes it if deleted
    /// or its project no longer exists).
    pub(super) fn refresh_quest_digest_by_id(&mut self, quest_id: &str) {
        if !self.is_quest_enabled() {
            self.quest_digests.remove(quest_id);
            return;
        }
        match self.storage.get_quest(quest_id).ok().flatten() {
            Some(q) if self.projects.iter().any(|p| p.id == q.project_id) => {
                let digest = self.load_quest_digest(&q);
                self.quest_digests.insert(q.id.clone(), digest);
            }
            _ => {
                self.quest_digests.remove(quest_id);
            }
        }
    }

    /// Digests of the given project's Quests in list order. A Quest whose digest is not
    /// cached yet (created since the last refresh) gets a minimal one so it never vanishes.
    pub(super) fn project_digests(&self, project_id: Option<&str>) -> Vec<QuestDigest> {
        let Some(pid) = project_id else {
            return Vec::new();
        };
        let order: Vec<&Quest> = if self.selected_project_id.as_deref() == Some(pid) {
            self.quests.iter().collect()
        } else {
            self.quest_board_ui
                .quests
                .iter()
                .filter(|q| q.project_id == pid)
                .collect()
        };
        order
            .into_iter()
            .map(|q| match self.quest_digests.get(&q.id) {
                Some(d) => QuestDigest {
                    title: q.title.clone(),
                    status: q.status,
                    leader_session_id: q.leader_session_id.clone(),
                    ..d.clone()
                },
                None => QuestDigest::minimal(q),
            })
            .collect()
    }

    /// Every known session of a Quest: the selected project's sessions plus the
    /// active sessions of other projects (a Quest opened from the Global Inbox may live
    /// in a non-selected project). May yield the same session twice; callers only use
    /// `any` / set semantics.
    pub(super) fn quest_sessions<'a>(
        &'a self,
        quest_id: &'a str,
    ) -> impl Iterator<Item = &'a Session> + 'a {
        self.sessions
            .iter()
            .chain(self.active_session_meta.values())
            .filter(move |s| s.quest_id.as_deref() == Some(quest_id))
    }

    /// Whether any session of the Quest (in any project) is currently running.
    pub(super) fn quest_has_running_session(&self, quest_id: &str) -> bool {
        self.quest_sessions(quest_id)
            .any(|s| self.is_session_running(&s.id))
    }

    /// Session-level items (permission / input requests) waiting in a Quest's sessions.
    pub(super) fn quest_session_action_count(&self, quest_id: &str) -> usize {
        let in_quest = |sid: &str| self.quest_sessions(quest_id).any(|s| s.id == sid);
        self.pending_permissions
            .iter()
            .filter(|p| in_quest(&p.session_id))
            .count()
            + self
                .pending_inputs
                .iter()
                .filter(|p| in_quest(&p.request.session_id))
                .count()
    }

    /// Everything across all Quests and sessions that waits for the user.
    pub(super) fn collect_inbox_items(&self) -> Vec<InboxItem> {
        let lang = self.config.language;
        let mut sessions: HashMap<&str, InboxSession> = HashMap::new();
        for s in self
            .active_session_meta
            .values()
            .chain(self.sessions.iter())
        {
            sessions.insert(
                s.id.as_str(),
                InboxSession {
                    title: self.session_title(s),
                    project_id: Some(s.project_id.clone()),
                },
            );
        }
        let worktree = self.pending_worktree_confirm.as_ref().map(|c| match c {
            parallel::PendingWorktreeConfirm::Merge {
                branch,
                target_branch,
                ..
            } => match lang {
                Language::Ja => format!("'{branch}' を '{target_branch}' へマージ"),
                Language::En => format!("Merge '{branch}' into '{target_branch}'"),
            },
            parallel::PendingWorktreeConfirm::Remove { path, .. } => match lang {
                Language::Ja => format!("Worktree '{}' を削除", path.display()),
                Language::En => format!("Remove worktree '{}'", path.display()),
            },
        });
        let quest_enabled = self.is_quest_enabled();
        let mut digests: Vec<&QuestDigest> = if quest_enabled {
            self.quest_digests
                .values()
                .filter(|d| self.projects.iter().any(|p| p.id == d.project_id))
                .collect()
        } else {
            Vec::new()
        };
        // Stable order: current project first, then by project / title.
        let current = self.selected_project_id.as_deref();
        digests.sort_by(|a, b| {
            (
                Some(a.project_id.as_str()) != current,
                &a.project_id,
                &a.title,
            )
                .cmp(&(
                    Some(b.project_id.as_str()) != current,
                    &b.project_id,
                    &b.title,
                ))
        });
        let src = InboxSources {
            digests,
            permissions: self
                .pending_permissions
                .iter()
                .map(|p| {
                    (
                        p.request_id.as_str(),
                        p.session_id.as_str(),
                        p.title.as_str(),
                    )
                })
                .collect(),
            inputs: self
                .pending_inputs
                .iter()
                .map(|p| {
                    (
                        p.request.session_id.as_str(),
                        p.request
                            .questions
                            .first()
                            .map(|q| q.question.clone())
                            .unwrap_or_default(),
                    )
                })
                .collect(),
            triaging: if quest_enabled {
                self.quest_ui
                    .triaging_permissions
                    .values()
                    .map(|p| (p.session_id.as_str(), p.title.as_str()))
                    .collect()
            } else {
                Vec::new()
            },
            worktree,
            alerts: self
                .background_alerts
                .iter()
                .map(|a| {
                    (
                        a.id.as_str(),
                        a.project_id.as_str(),
                        a.session_id.as_str(),
                        matches!(a.kind, NoteKind::Error | NoteKind::Warning),
                        a.title.as_str(),
                        a.detail.as_str(),
                    )
                })
                .collect(),
            quota_guidance: if quest_enabled {
                self.quest_ui
                    .quota_pause_guidance
                    .iter()
                    .map(|(r, g)| (r.as_str(), g.as_str()))
                    .collect()
            } else {
                Vec::new()
            },
            recovered_runs: if quest_enabled {
                self.quest_ui
                    .startup_recovery_report
                    .as_ref()
                    .map(|r| r.recovered_runs.iter().map(|s| s.run_id.as_str()).collect())
                    .unwrap_or_default()
            } else {
                Vec::new()
            },
            sessions,
        };
        build_inbox_items(&src, lang)
    }

    /// Opens the Quest Board on `quest_id` of `project_id` (which may differ from the
    /// selected project).
    pub(super) fn open_quest_board_in(&mut self, project_id: &str, quest_id: &str) {
        if !self.is_quest_enabled() {
            return;
        }
        self.open_quest_board(Some(quest_id.to_string()), None);
        if self.quest_board_ui.viewing_project_id.as_deref() != Some(project_id) {
            self.quest_board_ui.viewing_project_id = Some(project_id.to_string());
            self.quest_board_ui.selected_quest_id = Some(quest_id.to_string());
            self.refresh_quest_board_state();
        }
    }

    pub(super) fn toggle_global_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.global_inbox.open {
            self.close_global_inbox(window, cx);
        } else {
            self.command_palette.open = false;
            self.global_inbox.open = true;
            self.global_inbox.selected = 0;
            window.focus(&self.global_inbox.focus, cx);
        }
    }

    pub(super) fn close_global_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.global_inbox.open = false;
        window.focus(&self.focus_handle, cx);
    }

    /// Navigates to the review surface of `item` (never approves anything).
    pub(super) fn activate_inbox_item(
        &mut self,
        item: &InboxItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.global_inbox.open = false;
        match &item.target {
            InboxTarget::PlanReview {
                project_id,
                quest_id,
            } => {
                if !self.is_quest_enabled() {
                    return;
                }
                self.open_quest_board_in(project_id, quest_id);
                self.open_plan_review(quest_id);
            }
            InboxTarget::QuestClear {
                project_id,
                quest_id,
            } => {
                if !self.is_quest_enabled() {
                    return;
                }
                self.open_quest_board_in(project_id, quest_id);
                self.open_quest_clear_confirmation(quest_id, window, cx);
            }
            InboxTarget::QuestQuestion {
                project_id,
                quest_id,
                question_id,
            } => {
                if !self.is_quest_enabled() {
                    return;
                }
                self.open_quest_board_in(project_id, quest_id);
                if !question_id.is_empty() {
                    self.open_board_question(question_id, window, cx);
                }
            }
            InboxTarget::QuestBoard {
                project_id,
                quest_id,
            } => self.open_quest_board_in(project_id, quest_id),
            InboxTarget::Session {
                project_id,
                session_id,
            } => {
                self.jump_to_session(project_id.clone(), session_id.clone(), window, cx);
                self.active_view = MainView::Chat;
            }
            InboxTarget::WorktreeBanner => {
                // The confirmation banner is shown on Chat and the Board; switching the
                // session would discard it, so only leave Settings.
                if self.active_view == MainView::Settings {
                    self.close_settings(window, cx);
                }
            }
            InboxTarget::Alert {
                alert_id,
                project_id,
                session_id,
            } => {
                let aid = alert_id.clone();
                self.background_alerts.retain(|a| a.id != aid);
                self.jump_to_session(Some(project_id.clone()), session_id.clone(), window, cx);
                self.active_view = MainView::Chat;
            }
        }
        if !matches!(
            item.target,
            InboxTarget::QuestQuestion { .. }
                | InboxTarget::Session { .. }
                | InboxTarget::Alert { .. }
        ) {
            window.focus(&self.focus_handle, cx);
        }
    }

    /// Title bar bell with the actionable count (always visible).
    pub(super) fn render_inbox_indicator(
        &self,
        items: &[InboxItem],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let count = actionable_count(items);
        let total = items.len();
        let open = self.global_inbox.open;
        div()
            .id("tb-inbox")
            .h_flex()
            .items_center()
            .gap_1()
            .h(px(24.0))
            .px_1p5()
            .rounded(px(6.0))
            .flex_shrink_0()
            .cursor_pointer()
            .when(open, |d| d.bg(theme.list_active))
            .hover(|s| s.bg(theme.list_hover))
            .child(Icon::new(IconName::Bell).small().text_color(if count > 0 {
                Hsla::from(status_amber())
            } else {
                theme.muted_foreground
            }))
            .when(total > 0, |d| {
                d.child(
                    div()
                        .min_w(px(16.0))
                        .h(px(16.0))
                        .px_1()
                        .rounded_full()
                        .h_flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .when(count > 0, |d| {
                            d.bg(status_amber()).text_color(gpui::black())
                        })
                        .when(count == 0, |d| {
                            d.bg(theme.muted).text_color(theme.muted_foreground)
                        })
                        .child(if count > 0 { count } else { total }.to_string()),
                )
            })
            .tooltip(move |window, cx| {
                let key = if cfg!(target_os = "macos") {
                    "Cmd+Shift+A"
                } else {
                    "Ctrl+Shift+A"
                };
                gpui_component::tooltip::Tooltip::new(match lang {
                    Language::Ja => format!("要対応 {count} 件 ({key})"),
                    Language::En => format!("{count} need action ({key})"),
                })
                .build(window, cx)
            })
            .on_mouse_down(gpui::MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_global_inbox(window, cx);
                cx.notify();
            }))
            .into_any_element()
    }

    /// The anchored inbox panel under the title bar (root overlay).
    pub(super) fn render_inbox_panel(
        &self,
        items: Vec<InboxItem>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.global_inbox.open {
            return None;
        }
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let selected = self
            .global_inbox
            .selected
            .min(items.len().saturating_sub(1));
        let width = self.modal_w(440.0);
        let rows: Vec<AnyElement> = items
            .into_iter()
            .enumerate()
            .map(|(ix, item)| {
                let active = ix == selected;
                let color: Hsla = match item.severity {
                    InboxSeverity::Critical => status_red().into(),
                    InboxSeverity::Warning => status_amber().into(),
                    InboxSeverity::Info => theme.muted_foreground,
                };
                let action = item.action_label(lang);
                let kind_label = item.kind.label(lang);
                let item_click = item.clone();
                div()
                    .id(("global-inbox-row", ix))
                    .h_flex()
                    .items_start()
                    .gap_2()
                    .px_2()
                    .py_1p5()
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .when(active, |d| d.bg(theme.list_active))
                    .hover(|s| s.bg(theme.list_hover))
                    .child(
                        div()
                            .pt(px(2.0))
                            .child(item.kind.icon().small().text_color(color)),
                    )
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .truncate()
                                    .child(if item.context.is_empty() {
                                        kind_label.to_string()
                                    } else {
                                        format!("{kind_label} · {}", item.context)
                                    }),
                            )
                            .child(div().text_sm().line_clamp(2).child(item.text.clone())),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(if active {
                                Hsla::from(accent_text())
                            } else {
                                theme.muted_foreground
                            })
                            .child(action),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.activate_inbox_item(&item_click, window, cx);
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        let empty = rows.is_empty();
        Some(
            div()
                .absolute()
                .top(TITLE_BAR_HEIGHT)
                .right(px(8.0))
                .w(width)
                .max_h(px(480.0))
                .v_flex()
                .occlude()
                .rounded(px(8.0))
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .shadow_lg()
                .track_focus(&self.global_inbox.focus)
                .key_context("GlobalInbox")
                .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                    let items = this.collect_inbox_items();
                    let len = items.len();
                    match ev.keystroke.key.as_str() {
                        "j" | "down" => {
                            this.global_inbox.selected =
                                move_cursor(this.global_inbox.selected, 1, len);
                        }
                        "k" | "up" => {
                            this.global_inbox.selected =
                                move_cursor(this.global_inbox.selected, -1, len);
                        }
                        "enter" => {
                            if let Some(item) =
                                items.get(this.global_inbox.selected.min(len.saturating_sub(1)))
                            {
                                let item = item.clone();
                                this.activate_inbox_item(&item, window, cx);
                            }
                        }
                        "escape" => {
                            this.escape_held = true;
                            this.close_global_inbox(window, cx);
                        }
                        _ => return,
                    }
                    this.global_inbox
                        .scroll
                        .scroll_to_item(this.global_inbox.selected);
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t(
                            lang,
                            "要対応インボックス",
                            "Needs action",
                        )))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(t(
                                    lang,
                                    "j/k で移動 · Enter で開く · Esc で閉じる",
                                    "j/k move · Enter open · Esc close",
                                )),
                        ),
                )
                .child(
                    div()
                        .id("global-inbox-list")
                        .track_scroll(&self.global_inbox.scroll)
                        .v_flex()
                        .p_1()
                        .gap_0p5()
                        .overflow_y_scroll()
                        .when(empty, |d| {
                            d.child(
                                div()
                                    .px_3()
                                    .py_4()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child(t(
                                        lang,
                                        "対応が必要な項目はありません",
                                        "Nothing needs your attention",
                                    )),
                            )
                        })
                        .children(rows),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(id: &str, status: QuestStatus) -> QuestDigest {
        QuestDigest {
            project_id: "p1".into(),
            quest_id: id.into(),
            title: format!("Quest {id}"),
            status,
            has_parent: false,
            leader_session_id: None,
            priority: QuestPrioritySummary {
                needs_completion_confirmation: false,
                open_question_count: 0,
                has_pending_plan_approval: false,
            },
            progress: None,
            stuck: 0,
            run_id: None,
            run_status: None,
            first_question: None,
            plan_revision: None,
            member_proposal: false,
        }
    }

    #[test]
    fn rail_groups_put_actions_first_and_done_last() {
        assert_eq!(
            rail_group(QuestStatus::Planning, None, 1),
            RailGroup::NeedsAction
        );
        assert_eq!(rail_group(QuestStatus::Completed, None, 3), RailGroup::Done);
        assert_eq!(rail_group(QuestStatus::Archived, None, 0), RailGroup::Done);
        assert_eq!(
            rail_group(QuestStatus::Approved, Some(QuestRunStatus::Paused), 0),
            RailGroup::Running
        );
        assert_eq!(
            rail_group(QuestStatus::Running, None, 0),
            RailGroup::Running
        );
        assert_eq!(
            rail_group(QuestStatus::Clarifying, None, 0),
            RailGroup::Planning
        );
        assert_eq!(
            rail_group(QuestStatus::Approved, None, 0),
            RailGroup::Planning
        );
        assert!(RailGroup::NeedsAction < RailGroup::Running);
        assert!(RailGroup::Planning < RailGroup::Done);
    }

    #[test]
    fn digest_gate_count_and_progress_label() {
        let mut d = digest("a", QuestStatus::AwaitingApproval);
        d.priority.has_pending_plan_approval = true;
        d.priority.open_question_count = 2;
        d.progress = Some((5, 9));
        assert_eq!(d.gate_count(), 3);
        assert_eq!(d.progress_label().as_deref(), Some("5/9"));
        assert_eq!(d.group(0), RailGroup::NeedsAction);
    }

    #[test]
    fn inbox_aggregates_all_sources_and_sorts_by_severity() {
        let mut plan = digest("plan", QuestStatus::AwaitingApproval);
        plan.priority.has_pending_plan_approval = true;
        plan.plan_revision = Some(2);
        let mut done = digest("done", QuestStatus::AwaitingCompletion);
        done.priority.needs_completion_confirmation = true;
        done.run_id = Some("r1".into());
        let mut ask = digest("ask", QuestStatus::Running);
        ask.priority.open_question_count = 2;
        ask.first_question = Some(("q1".into(), "Which DB?".into()));
        let mut sessions = HashMap::new();
        sessions.insert(
            "s1",
            InboxSession {
                title: "Member A".into(),
                project_id: Some("p1".into()),
            },
        );
        let src = InboxSources {
            digests: vec![&plan, &done, &ask],
            permissions: vec![("req1", "s1", "Run cargo test")],
            inputs: vec![("s1", "Pick one".into())],
            triaging: vec![("s1", "Write file")],
            worktree: Some("Merge".into()),
            alerts: vec![("a1", "p2", "s9", false, "Done", "")],
            quota_guidance: vec![("r1", "Quota exceeded; switch provider")],
            recovered_runs: vec![],
            sessions,
        };
        let items = build_inbox_items(&src, Language::En);
        let kinds: Vec<InboxKind> = items.iter().map(|i| i.kind).collect();
        assert_eq!(
            kinds,
            vec![
                InboxKind::Permission,
                InboxKind::UserInput,
                InboxKind::Quota,
                InboxKind::Worktree,
                InboxKind::PlanApproval,
                InboxKind::Completion,
                InboxKind::Question,
                InboxKind::Triage,
                InboxKind::Alert,
            ]
        );
        assert_eq!(items[0].context, "Member A");
        assert_eq!(
            items[0].target,
            InboxTarget::Session {
                project_id: Some("p1".into()),
                session_id: "s1".into()
            }
        );
        let q = items
            .iter()
            .find(|i| i.kind == InboxKind::Question)
            .unwrap();
        assert_eq!(q.text, "Which DB? (+1 more)");
        assert_eq!(actionable_count(&items), 7);
    }

    #[test]
    fn gate_items_only_navigate_to_review_surfaces() {
        let mut d = digest("x", QuestStatus::AwaitingCompletion);
        d.priority.needs_completion_confirmation = true;
        d.priority.has_pending_plan_approval = true;
        let src = InboxSources {
            digests: vec![&d],
            ..Default::default()
        };
        let items = build_inbox_items(&src, Language::Ja);
        assert!(items
            .iter()
            .any(|i| matches!(i.target, InboxTarget::QuestClear { .. })));
        assert!(items
            .iter()
            .any(|i| matches!(i.target, InboxTarget::PlanReview { .. })));
    }

    #[test]
    fn cursor_moves_are_clamped() {
        assert_eq!(move_cursor(0, -1, 3), 0);
        assert_eq!(move_cursor(0, 1, 3), 1);
        assert_eq!(move_cursor(2, 1, 3), 2);
        assert_eq!(move_cursor(5, 1, 0), 0);
    }
}
