//! `same.quest` part of the global inbox and the per-Quest digest cache it shares with the
//! sidebar Quest rows and the Quest Board left rail.
//!
//! * [`QuestDigest`] — one cheap summary per Quest of **every** project (status, open
//!   questions, pending plan, task progress, run). Refreshed from SQLite together with the
//!   active Quest state, so render never queries storage.
//! * [`quest_inbox_items`] — the Quest lines of the global inbox (pure, over plain data).
//!   Their targets ([`QuestNavTarget`]) only open review surfaces: plan review, Quest Clear
//!   confirmation, a Leader question card, or the Board. Nothing is approved from the inbox.

use same_ext_quest::{QuestCrud, QuestRuntimeStore};

use super::chat_strip::{
    compute_quest_priority_summary, quest_task_progress, QuestPrioritySummary,
};
use crate::app::ext::{ExtInboxKind, ExtNavTarget};
use crate::app::global_inbox::{InboxItem, InboxKind, InboxSession, InboxSeverity, InboxTarget};
use crate::app::*;
use gpui_kit_assets::IconName as LucideIcon;

use same_ext_quest::{
    QuestPlanStatus, QuestQuestionStatus, QuestRunStatus, QuestStatus, QUEST_EXTENSION_ID,
};

// ---------------------------------------------------------------------------------------
// Quest digest (shared by sidebar rows, Board rail and the inbox)
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(in crate::app) struct QuestDigest {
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
    pub(in crate::app) fn minimal(q: &Quest) -> Self {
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
    pub(in crate::app) fn gate_count(&self) -> usize {
        usize::from(self.priority.needs_completion_confirmation)
            + usize::from(self.priority.has_pending_plan_approval)
            + self.priority.open_question_count
    }

    pub(in crate::app) fn group(&self, extra_actions: usize) -> RailGroup {
        rail_group(
            self.status,
            self.run_status,
            self.gate_count() + extra_actions,
        )
    }

    pub(in crate::app) fn progress_label(&self) -> Option<String> {
        self.progress.map(|(d, t)| format!("{d}/{t}"))
    }
}

/// Status groups of the sidebar Quest list and the Board left rail, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(in crate::app) enum RailGroup {
    NeedsAction,
    Running,
    Planning,
    Done,
}

impl RailGroup {
    pub(in crate::app) const ALL: [RailGroup; 4] = [
        RailGroup::NeedsAction,
        RailGroup::Running,
        RailGroup::Planning,
        RailGroup::Done,
    ];

    pub(in crate::app) fn label(self, lang: Language) -> &'static str {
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
pub(in crate::app) fn rail_group(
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
pub(in crate::app) fn quest_dot_color(status: QuestStatus, muted: Hsla) -> Hsla {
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

/// Quest inbox item kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum QuestInboxKind {
    Quota,
    PlanApproval,
    Completion,
    Question,
    Recovery,
    Triage,
}

impl QuestInboxKind {
    const ALL: [QuestInboxKind; 6] = [
        Self::Quota,
        Self::PlanApproval,
        Self::Completion,
        Self::Question,
        Self::Recovery,
        Self::Triage,
    ];

    fn key(self) -> &'static str {
        match self {
            Self::Quota => "quota",
            Self::PlanApproval => "plan_approval",
            Self::Completion => "completion",
            Self::Question => "question",
            Self::Recovery => "recovery",
            Self::Triage => "triage",
        }
    }

    pub(in crate::app) fn kind(self) -> InboxKind {
        let (label_ja, label_en) = match self {
            Self::Quota => ("利用枠超過", "Quota exceeded"),
            Self::PlanApproval => ("計画の承認", "Plan approval"),
            Self::Completion => ("完了確認", "Completion"),
            Self::Question => ("質問", "Question"),
            Self::Recovery => ("中断から復旧", "Recovered run"),
            Self::Triage => ("Leader 判断中", "Leader triaging"),
        };
        InboxKind::Extension(ExtInboxKind {
            extension_id: QUEST_EXTENSION_ID,
            key: self.key(),
            label_ja,
            label_en,
            // The Leader's triage is listed but does not wait for the user.
            actionable: self != Self::Triage,
        })
    }

    #[cfg(test)]
    pub(in crate::app) fn from_kind(kind: InboxKind) -> Option<Self> {
        match kind {
            InboxKind::Extension(k) if k.extension_id == QUEST_EXTENSION_ID => {
                Self::ALL.into_iter().find(|q| q.key() == k.key)
            }
            _ => None,
        }
    }

    pub(in crate::app) fn icon_for_key(key: &str) -> Icon {
        match Self::ALL.into_iter().find(|q| q.key() == key) {
            Some(Self::Quota) => Icon::new(IconName::CircleX),
            Some(Self::PlanApproval) => Icon::new(LucideIcon::Zap),
            Some(Self::Completion) => Icon::new(IconName::CircleCheck),
            Some(Self::Question) => Icon::new(LucideIcon::CircleQuestionMark),
            Some(Self::Recovery) => Icon::new(IconName::TriangleAlert),
            Some(Self::Triage) => Icon::new(LucideIcon::Loader),
            None => Icon::new(IconName::Bell),
        }
    }
}

/// Where a Quest inbox item navigates. Every variant is a review surface, never an approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) enum QuestNavTarget {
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
}

impl QuestNavTarget {
    pub(in crate::app) fn into_target(self) -> InboxTarget {
        let (route, args, action_ja, action_en) = match self {
            Self::PlanReview {
                project_id,
                quest_id,
            } => (
                "plan_review",
                vec![project_id, quest_id],
                "確認して承認…",
                "Review & Approve…",
            ),
            Self::QuestClear {
                project_id,
                quest_id,
            } => (
                "quest_clear",
                vec![project_id, quest_id],
                "完了を確認…",
                "Review Clear…",
            ),
            Self::QuestQuestion {
                project_id,
                quest_id,
                question_id,
            } => (
                "question",
                vec![project_id, quest_id, question_id],
                "回答…",
                "Answer…",
            ),
            Self::QuestBoard {
                project_id,
                quest_id,
            } => (
                "board",
                vec![project_id, quest_id],
                "ボードで確認",
                "Open Board",
            ),
        };
        InboxTarget::Extension(ExtNavTarget {
            extension_id: QUEST_EXTENSION_ID,
            route,
            args,
            action_ja,
            action_en,
        })
    }

    pub(in crate::app) fn from_ext(target: &ExtNavTarget) -> Option<Self> {
        if target.extension_id != QUEST_EXTENSION_ID {
            return None;
        }
        let arg = |i: usize| target.args.get(i).cloned();
        let (project_id, quest_id) = (arg(0)?, arg(1)?);
        Some(match target.route {
            "plan_review" => Self::PlanReview {
                project_id,
                quest_id,
            },
            "quest_clear" => Self::QuestClear {
                project_id,
                quest_id,
            },
            "question" => Self::QuestQuestion {
                project_id,
                quest_id,
                question_id: arg(2)?,
            },
            "board" => Self::QuestBoard {
                project_id,
                quest_id,
            },
            _ => return None,
        })
    }
}

/// Plain data the Quest inbox items are built from (no `SameAppView` needed in tests).
#[derive(Default)]
pub(in crate::app) struct QuestInboxSources<'a> {
    pub digests: Vec<&'a QuestDigest>,
    /// `(session_id, title)` of member permission requests the Leader is triaging.
    pub triaging: Vec<(&'a str, &'a str)>,
    /// `run_id -> guidance` of quota-paused runs.
    pub quota_guidance: Vec<(&'a str, &'a str)>,
    /// Run ids recovered at startup (interrupted and safely paused).
    pub recovered_runs: Vec<&'a str>,
}

/// The Quest inbox items in source order (the shell sorts by severity).
pub(in crate::app) fn quest_inbox_items(
    src: &QuestInboxSources<'_>,
    sessions: &HashMap<&str, InboxSession>,
    lang: Language,
) -> Vec<InboxItem> {
    let mut items = Vec::new();
    let session = |sid: &str| sessions.get(sid).cloned().unwrap_or_default();
    for d in &src.digests {
        let quest_target = || {
            QuestNavTarget::QuestBoard {
                project_id: d.project_id.clone(),
                quest_id: d.quest_id.clone(),
            }
            .into_target()
        };
        if let Some(run_id) = d.run_id.as_deref() {
            if let Some((_, guidance)) = src.quota_guidance.iter().find(|(r, _)| *r == run_id) {
                items.push(InboxItem {
                    severity: InboxSeverity::Critical,
                    kind: QuestInboxKind::Quota.kind(),
                    text: (*guidance).to_string(),
                    context: d.title.clone(),
                    target: quest_target(),
                });
            }
            if src.recovered_runs.contains(&run_id) {
                items.push(InboxItem {
                    severity: InboxSeverity::Warning,
                    kind: QuestInboxKind::Recovery.kind(),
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
                kind: QuestInboxKind::Completion.kind(),
                text: t(
                    lang,
                    "成果物と成功条件を確認してください",
                    "Review deliverables and success criteria",
                )
                .to_string(),
                context: d.title.clone(),
                target: QuestNavTarget::QuestClear {
                    project_id: d.project_id.clone(),
                    quest_id: d.quest_id.clone(),
                }
                .into_target(),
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
                kind: QuestInboxKind::PlanApproval.kind(),
                text: match d.plan_revision {
                    Some(rev) => format!("{what} (v{rev})"),
                    None => what.to_string(),
                },
                context: d.title.clone(),
                target: QuestNavTarget::PlanReview {
                    project_id: d.project_id.clone(),
                    quest_id: d.quest_id.clone(),
                }
                .into_target(),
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
                kind: QuestInboxKind::Question.kind(),
                text,
                context: d.title.clone(),
                target: QuestNavTarget::QuestQuestion {
                    project_id: d.project_id.clone(),
                    quest_id: d.quest_id.clone(),
                    question_id: qid,
                }
                .into_target(),
            });
        }
    }
    for (sid, title) in &src.triaging {
        let s = session(sid);
        items.push(InboxItem {
            severity: InboxSeverity::Info,
            kind: QuestInboxKind::Triage.kind(),
            text: (*title).to_string(),
            context: s.title,
            target: InboxTarget::Session {
                project_id: s.project_id,
                session_id: (*sid).to_string(),
            },
        });
    }
    items
}

impl SameAppView {
    /// Builds the digest of one Quest from SQLite (4 small queries).
    pub(in crate::app) fn load_quest_digest(&self, quest: &Quest) -> QuestDigest {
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
    pub(in crate::app) fn refresh_quest_digests(&mut self) {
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
    pub(in crate::app) fn refresh_board_quest_digest(&mut self) {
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
    pub(in crate::app) fn refresh_quest_digest_by_id(&mut self, quest_id: &str) {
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
    pub(in crate::app) fn project_digests(&self, project_id: Option<&str>) -> Vec<QuestDigest> {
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
    pub(in crate::app) fn quest_sessions<'a>(
        &'a self,
        quest_id: &'a str,
    ) -> impl Iterator<Item = &'a Session> + 'a {
        self.sessions
            .iter()
            .chain(self.active_session_meta.values())
            .filter(move |s| s.group_id.as_deref() == Some(quest_id))
    }

    /// Whether any session of the Quest (in any project) is currently running.
    pub(in crate::app) fn quest_has_running_session(&self, quest_id: &str) -> bool {
        self.quest_sessions(quest_id)
            .any(|s| self.is_session_running(&s.id))
    }

    /// Session-level items (permission / input requests) waiting in a Quest's sessions.
    pub(in crate::app) fn quest_session_action_count(&self, quest_id: &str) -> usize {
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

    /// The Quest inbox items of every project (empty while `same.quest` is disabled).
    pub(in crate::app) fn collect_quest_inbox_items(
        &self,
        sessions: &HashMap<&str, InboxSession>,
        lang: Language,
    ) -> Vec<InboxItem> {
        if !self.is_quest_enabled() {
            return Vec::new();
        }
        let mut digests: Vec<&QuestDigest> = self
            .quest_digests
            .values()
            .filter(|d| self.projects.iter().any(|p| p.id == d.project_id))
            .collect();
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
        let src = QuestInboxSources {
            digests,
            triaging: self
                .quest_ui
                .triaging_permissions
                .values()
                .map(|p| (p.session_id.as_str(), p.title.as_str()))
                .collect(),
            quota_guidance: self
                .quest_ui
                .quota_pause_guidance
                .iter()
                .map(|(r, g)| (r.as_str(), g.as_str()))
                .collect(),
            recovered_runs: self
                .quest_ui
                .startup_recovery_report
                .as_ref()
                .map(|r| r.recovered_runs.iter().map(|s| s.run_id.as_str()).collect())
                .unwrap_or_default(),
        };
        quest_inbox_items(&src, sessions, lang)
    }

    /// Hashes every input [`Self::collect_quest_inbox_items`] reads (besides `sessions` and
    /// `lang`, hashed by the shell), so the cached inbox is rebuilt whenever one changes.
    pub(in crate::app) fn hash_quest_inbox_inputs(
        &self,
        state: &mut std::collections::hash_map::DefaultHasher,
    ) {
        use crate::app::global_inbox::hash_unordered;
        use std::hash::Hash as _;
        let enabled = self.is_quest_enabled();
        enabled.hash(state);
        if !enabled {
            return;
        }
        // Digest filter (known projects) and sort key (current project first).
        for p in &self.projects {
            p.id.hash(state);
        }
        self.selected_project_id.hash(state);
        hash_unordered(state, self.quest_digests.values());
        hash_unordered(
            state,
            self.quest_ui
                .triaging_permissions
                .values()
                .map(|p| (p.session_id.as_str(), p.title.as_str())),
        );
        hash_unordered(state, self.quest_ui.quota_pause_guidance.iter());
        match &self.quest_ui.startup_recovery_report {
            Some(r) => {
                for s in &r.recovered_runs {
                    s.run_id.hash(state);
                }
            }
            None => usize::MAX.hash(state),
        }
    }

    /// Opens the Quest Board on `quest_id` of `project_id` (which may differ from the
    /// selected project).
    pub(in crate::app) fn open_quest_board_in(&mut self, project_id: &str, quest_id: &str) {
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

    /// Navigates to a Quest inbox target (never approves anything). Returns `true` when the
    /// shell should focus its root (the question card takes focus itself).
    pub(in crate::app) fn open_quest_nav_target(
        &mut self,
        target: &ExtNavTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_quest_enabled() {
            return true;
        }
        let Some(target) = QuestNavTarget::from_ext(target) else {
            return true;
        };
        match target {
            QuestNavTarget::PlanReview {
                project_id,
                quest_id,
            } => {
                self.open_quest_board_in(&project_id, &quest_id);
                self.open_plan_review(&quest_id);
                true
            }
            QuestNavTarget::QuestClear {
                project_id,
                quest_id,
            } => {
                self.open_quest_board_in(&project_id, &quest_id);
                self.open_quest_clear_confirmation(&quest_id, window, cx);
                true
            }
            QuestNavTarget::QuestQuestion {
                project_id,
                quest_id,
                question_id,
            } => {
                self.open_quest_board_in(&project_id, &quest_id);
                if !question_id.is_empty() {
                    self.open_board_question(&question_id, window, cx);
                }
                false
            }
            QuestNavTarget::QuestBoard {
                project_id,
                quest_id,
            } => {
                self.open_quest_board_in(&project_id, &quest_id);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::global_inbox::{actionable_count, build_inbox_items, InboxSources};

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

    fn quest_kind(item: &InboxItem) -> Option<QuestInboxKind> {
        QuestInboxKind::from_kind(item.kind)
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
        let quest_src = QuestInboxSources {
            digests: vec![&plan, &done, &ask],
            triaging: vec![("s1", "Write file")],
            quota_guidance: vec![("r1", "Quota exceeded; switch provider")],
            recovered_runs: vec![],
        };
        let ext_items = quest_inbox_items(&quest_src, &sessions, Language::En);
        let src = InboxSources {
            permissions: vec![("req1", "s1", "Run cargo test")],
            inputs: vec![("s1", "Pick one".into())],
            worktree: Some("Merge".into()),
            alerts: vec![("a1", "p2", "s9", false, "Done", "")],
            sessions,
        };
        let items = build_inbox_items(&src, ext_items);
        let kinds: Vec<InboxKind> = items.iter().map(|i| i.kind).collect();
        assert_eq!(
            kinds,
            vec![
                InboxKind::Permission,
                InboxKind::UserInput,
                QuestInboxKind::Quota.kind(),
                InboxKind::Worktree,
                QuestInboxKind::PlanApproval.kind(),
                QuestInboxKind::Completion.kind(),
                QuestInboxKind::Question.kind(),
                QuestInboxKind::Triage.kind(),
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
            .find(|i| quest_kind(i) == Some(QuestInboxKind::Question))
            .unwrap();
        assert_eq!(q.text, "Which DB? (+1 more)");
        assert_eq!(actionable_count(&items), 7);
    }

    #[test]
    fn gate_items_only_navigate_to_review_surfaces() {
        let mut d = digest("x", QuestStatus::AwaitingCompletion);
        d.priority.needs_completion_confirmation = true;
        d.priority.has_pending_plan_approval = true;
        d.priority.open_question_count = 1;
        let src = QuestInboxSources {
            digests: vec![&d],
            ..Default::default()
        };
        let items = quest_inbox_items(&src, &HashMap::new(), Language::Ja);
        let targets: Vec<QuestNavTarget> = items
            .iter()
            .map(|i| match &i.target {
                InboxTarget::Extension(t) => QuestNavTarget::from_ext(t).unwrap(),
                other => panic!("unexpected target {other:?}"),
            })
            .collect();
        assert!(targets
            .iter()
            .any(|t| matches!(t, QuestNavTarget::QuestClear { .. })));
        assert!(targets
            .iter()
            .any(|t| matches!(t, QuestNavTarget::PlanReview { .. })));
        assert!(targets
            .iter()
            .any(|t| matches!(t, QuestNavTarget::QuestQuestion { .. })));
    }

    #[test]
    fn nav_targets_round_trip_and_reject_other_extensions() {
        let all = [
            QuestNavTarget::PlanReview {
                project_id: "p".into(),
                quest_id: "q".into(),
            },
            QuestNavTarget::QuestClear {
                project_id: "p".into(),
                quest_id: "q".into(),
            },
            QuestNavTarget::QuestQuestion {
                project_id: "p".into(),
                quest_id: "q".into(),
                question_id: "x".into(),
            },
            QuestNavTarget::QuestBoard {
                project_id: "p".into(),
                quest_id: "q".into(),
            },
        ];
        for t in all {
            let InboxTarget::Extension(ext) = t.clone().into_target() else {
                panic!("not an extension target");
            };
            assert_eq!(QuestNavTarget::from_ext(&ext), Some(t));
            let foreign = ExtNavTarget {
                extension_id: "dev.example.sample",
                ..ext
            };
            assert_eq!(QuestNavTarget::from_ext(&foreign), None);
        }
    }

    #[test]
    fn inbox_kinds_round_trip() {
        for k in QuestInboxKind::ALL {
            assert_eq!(QuestInboxKind::from_kind(k.kind()), Some(k));
        }
        assert_eq!(QuestInboxKind::from_kind(InboxKind::Alert), None);
    }
}
