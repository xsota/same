//! Quest Board "needs action" strip: every operational banner (permission requests,
//! triage, startup recovery, quota pause, completion, plan approval, questions) is a
//! common [`InboxItem`] rendered one line per item, at most [`INBOX_VISIBLE_MAX`] lines
//! plus a "他 n 件 / n more" popover menu. Hidden when there is nothing to do.
//!
//! Gate items never approve from the strip: plan approval opens the plan review, Quest
//! Clear opens the confirmation view, a permission request expands its full card (Allow /
//! Deny with the whole description) and a question opens its answer card in the Leader tab.

use super::super::chat_strip::{
    icon_label, label_close, label_inherit, label_resume, label_review_clear, QuestInboxItem,
};
use super::{BoardRightTab, QuestBoardTab};
use crate::app::usage::QUOTA_REFRESH_SOON;
use crate::app::SameAppView;
use crate::i18n::t;
use crate::theme::{
    accent_text, status_amber, status_border, status_green, status_red, status_surface,
};
use gpui::{
    div, prelude::FluentBuilder as _, px, relative, AnyElement, Context, FontWeight, Hsla,
    InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
};
use gpui_kit_assets::IconName as LucideIcon;
use same_core::Language;
use same_ext_quest::{Quest, QuestPlanStatus, QuestRun, QuestRunStatus, TaskFailureKind};
use std::collections::HashSet;
use std::time::Duration;

/// Lines shown in the strip before the rest folds into "他 n 件".
pub(super) const INBOX_VISIBLE_MAX: usize = 3;
/// Height of one strip line.
pub(super) const INBOX_ROW_HEIGHT: f32 = 28.0;

/// Urgency; the derived order (`Critical` first) is the display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum InboxSeverity {
    Critical,
    Warning,
    Success,
    Info,
}

impl InboxSeverity {
    fn color(self, muted: Hsla) -> Hsla {
        match self {
            InboxSeverity::Critical => status_red().into(),
            InboxSeverity::Warning => status_amber().into(),
            InboxSeverity::Success => status_green().into(),
            InboxSeverity::Info => {
                let _ = muted;
                accent_text().into()
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InboxIcon {
    Permission,
    Triage,
    Recovery,
    Quota,
    Completed,
    Completion,
    Plan,
    Question,
}

impl InboxIcon {
    fn icon(self) -> Icon {
        match self {
            InboxIcon::Permission => Icon::new(LucideIcon::Lock),
            InboxIcon::Triage => Icon::new(LucideIcon::Loader),
            InboxIcon::Recovery => Icon::new(IconName::TriangleAlert),
            InboxIcon::Quota => Icon::new(IconName::CircleX),
            InboxIcon::Completed => Icon::new(IconName::Check),
            InboxIcon::Completion => Icon::new(IconName::CircleCheck),
            InboxIcon::Plan => Icon::new(LucideIcon::Zap),
            InboxIcon::Question => Icon::new(LucideIcon::CircleQuestionMark),
        }
    }
}

/// What a strip button does. Data only, so overflow menu items can reuse it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum InboxAction {
    /// Open the Quest Clear confirmation view (the completion gate).
    OpenClear,
    /// Open the plan review overlay (the plan approval gate).
    OpenPlanReview,
    /// Expand the full permission card (Allow / Deny) under the strip.
    ReviewPermission {
        request_id: String,
    },
    /// Jump to a Quest session (user-input requests live in their session).
    OpenSession {
        session_id: String,
    },
    /// Open the question's answer card in the Leader tab.
    AnswerQuestion {
        question_id: String,
    },
    ResumeRun {
        run_id: String,
    },
    DismissRecovery,
    RetryTask {
        task_id: String,
    },
    OpenPartyQuota,
    ReviewMemory,
    Inherit,
}

impl InboxAction {
    pub(super) fn label(&self, lang: Language) -> &'static str {
        match self {
            InboxAction::OpenClear => label_review_clear(lang),
            InboxAction::OpenPlanReview => t(lang, "確認して承認…", "Review & Approve…"),
            InboxAction::ReviewPermission { .. } => t(lang, "確認…", "Review…"),
            InboxAction::OpenSession { .. } => t(lang, "開く", "Open"),
            InboxAction::AnswerQuestion { .. } => t(lang, "回答…", "Answer…"),
            InboxAction::ResumeRun { .. } => label_resume(lang),
            InboxAction::DismissRecovery => label_close(lang),
            InboxAction::RetryTask { .. } => t(lang, "復旧して再試行", "Recover & Retry"),
            InboxAction::OpenPartyQuota => t(lang, "モデル/プロバイダ変更", "Switch Provider"),
            InboxAction::ReviewMemory => t(lang, "メモリーを確認", "Review Memory"),
            InboxAction::Inherit => label_inherit(lang),
        }
    }
}

/// One line of the needs-action strip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct InboxItem {
    pub severity: InboxSeverity,
    pub icon: InboxIcon,
    /// One-line summary (truncated in the strip).
    pub text: String,
    /// Full text shown as tooltip.
    pub detail: Option<String>,
    pub primary_action: Option<InboxAction>,
    pub primary_disabled: bool,
    pub secondary_action: Option<InboxAction>,
}

impl InboxItem {
    fn new(severity: InboxSeverity, icon: InboxIcon, text: String) -> Self {
        Self {
            severity,
            icon,
            text,
            detail: None,
            primary_action: None,
            primary_disabled: false,
            secondary_action: None,
        }
    }
    fn detail(mut self, detail: Option<String>) -> Self {
        self.detail = detail.filter(|d| !d.trim().is_empty());
        self
    }
    fn primary(mut self, action: InboxAction) -> Self {
        self.primary_action = Some(action);
        self
    }
    fn secondary(mut self, action: InboxAction) -> Self {
        self.secondary_action = Some(action);
        self
    }
}

/// Sorts by severity (stable, so same-severity items keep their source order) and splits
/// into the visible lines and the overflow folded behind "他 n 件".
pub(super) fn split_inbox(mut items: Vec<InboxItem>) -> (Vec<InboxItem>, Vec<InboxItem>) {
    items.sort_by_key(|i| i.severity);
    let overflow = if items.len() > INBOX_VISIBLE_MAX {
        items.split_off(INBOX_VISIBLE_MAX)
    } else {
        Vec::new()
    };
    (items, overflow)
}

fn more_label(n: usize, lang: Language) -> String {
    match lang {
        Language::Ja => format!("他 {n} 件"),
        Language::En => format!("{n} more"),
    }
}

impl SameAppView {
    /// Everything on the selected Quest that needs the user, as strip items.
    pub(super) fn board_inbox_items(
        &self,
        quest: &Quest,
        run: Option<&QuestRun>,
        busy: bool,
    ) -> Vec<InboxItem> {
        let lang = self.config.language;
        let ui = &self.quest_board_ui;
        let mut items = Vec::new();

        let quest_session_ids: HashSet<&str> = self
            .quest_sessions(&quest.id)
            .map(|s| s.id.as_str())
            .collect();

        // Escalated permission requests (a member is blocked until the user decides).
        for perm in self
            .pending_permissions
            .iter()
            .filter(|p| quest_session_ids.contains(p.session_id.as_str()))
        {
            let session_title = self.session_title_by_id(&perm.session_id);
            items.push(
                InboxItem::new(
                    InboxSeverity::Critical,
                    InboxIcon::Permission,
                    format!(
                        "{}: {} — {session_title}",
                        t(lang, "権限要求", "Permission"),
                        perm.title
                    ),
                )
                .detail(Some(perm.description.clone()))
                .primary(InboxAction::ReviewPermission {
                    request_id: perm.request_id.clone(),
                }),
            );
        }

        // Quota pause guidance.
        if let Some(r) = run {
            if let Some(guidance) = self.quest_ui.quota_pause_guidance.get(&r.id) {
                let mut item =
                    InboxItem::new(InboxSeverity::Critical, InboxIcon::Quota, guidance.clone())
                        .detail(Some(guidance.clone()))
                        .secondary(InboxAction::OpenPartyQuota);
                if let Some(task) = ui
                    .run_tasks
                    .iter()
                    .find(|t| t.failure_kind == Some(TaskFailureKind::QuotaExhausted))
                {
                    item = item.primary(InboxAction::RetryTask {
                        task_id: task.id.clone(),
                    });
                } else {
                    item.primary_action = item.secondary_action.take();
                }
                items.push(item);
            }
        }

        // Chat-inbox detectors shared with the chat strip (completion, plan, inputs, questions).
        for entry in self.quest_inbox_items(quest, &ui.questions, ui.latest_plan.as_ref()) {
            match entry {
                QuestInboxItem::Completion => {
                    let summary = run.and_then(|r| {
                        r.completion_report
                            .as_ref()
                            .map(|rep| rep.summary.clone())
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| r.leader_summary.clone())
                    });
                    // Warning (not Success) so the completion gate never folds into "他 n 件"
                    // behind lower-priority lines.
                    let mut item = InboxItem::new(
                        InboxSeverity::Warning,
                        InboxIcon::Completion,
                        t(
                            lang,
                            "完了確認待ち — 最終報告と成功条件を確認して確定してください",
                            "Awaiting completion — review the final report and criteria to confirm",
                        )
                        .to_string(),
                    )
                    .detail(summary)
                    .primary(InboxAction::OpenClear);
                    item.primary_disabled = busy;
                    items.push(item);
                }
                QuestInboxItem::PlanApproval {
                    revision,
                    member_proposal,
                } => {
                    let what = if member_proposal {
                        t(
                            lang,
                            "メンバー / 権限変更の提案",
                            "Member / permission proposal",
                        )
                    } else {
                        t(lang, "計画の承認待ち", "Plan awaiting approval")
                    };
                    let escalations = ui
                        .latest_plan
                        .as_ref()
                        .filter(|p| p.status == QuestPlanStatus::Proposed)
                        .map(|p| self.board_plan_review_data(p).1)
                        .unwrap_or_default();
                    let (severity, text) = if escalations.is_empty() {
                        (InboxSeverity::Warning, format!("{what} (v{revision})"))
                    } else {
                        (
                            InboxSeverity::Critical,
                            format!(
                                "{what} (v{revision}) — {}",
                                t(lang, "権限の拡大を含みます", "includes wider permissions")
                            ),
                        )
                    };
                    items.push(
                        InboxItem::new(severity, InboxIcon::Plan, text)
                            .detail(ui.latest_plan.as_ref().map(|p| p.summary.clone()))
                            .primary(InboxAction::OpenPlanReview),
                    );
                }
                QuestInboxItem::Permission { .. } => {
                    // Already listed above with its request id.
                }
                QuestInboxItem::UserInput {
                    session_id,
                    session_title,
                    question,
                } => items.push(
                    InboxItem::new(
                        InboxSeverity::Warning,
                        InboxIcon::Question,
                        format!(
                            "{}: {question} — {session_title}",
                            t(lang, "入力待ち", "Input needed")
                        ),
                    )
                    .detail(Some(question.clone()))
                    .primary(InboxAction::OpenSession { session_id }),
                ),
                QuestInboxItem::Question { question_id, text } => items.push(
                    InboxItem::new(
                        InboxSeverity::Warning,
                        InboxIcon::Question,
                        format!("{}: {text}", t(lang, "質問", "Question")),
                    )
                    .detail(Some(text.clone()))
                    .primary(InboxAction::AnswerQuestion { question_id }),
                ),
            }
        }

        // Startup recovery notice.
        if let (Some(r), Some(rec_report)) = (run, self.quest_ui.startup_recovery_report.as_ref()) {
            if let Some(rec) = rec_report
                .recovered_runs
                .iter()
                .find(|rr| rr.run_id == r.id)
            {
                let ids = if rec.interrupted_planned_task_ids.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", rec.interrupted_planned_task_ids.join(", "))
                };
                let mut item = InboxItem::new(
                    InboxSeverity::Warning,
                    InboxIcon::Recovery,
                    match lang {
                        Language::Ja => format!(
                            "前回の未完了実行{ids}を一時停止状態で復元しました — 確認して再開できます"
                        ),
                        Language::En => format!(
                            "Interrupted run{ids} was restored paused — review and resume"
                        ),
                    },
                )
                .secondary(InboxAction::DismissRecovery);
                if r.status == QuestRunStatus::Paused {
                    item = item.primary(InboxAction::ResumeRun {
                        run_id: r.id.clone(),
                    });
                } else {
                    item.primary_action = item.secondary_action.take();
                }
                items.push(item);
            }
        }

        // Completed Quest: memory review / follow-up.
        if quest.status == same_ext_quest::QuestStatus::Completed {
            let pending = ui.pending_memory_proposals_count;
            let mem_enabled = self.is_project_memory_enabled(&quest.project_id);
            let text = if mem_enabled && pending > 0 {
                match lang {
                    Language::Ja => format!("クエスト完了 — 承認待ちメモリー候補 {pending} 件"),
                    Language::En => {
                        format!("Quest completed — {pending} pending memory proposal(s)")
                    }
                }
            } else {
                t(
                    lang,
                    "クエスト完了 — 後継クエストを作成できます",
                    "Quest completed — you can create a follow-up Quest",
                )
                .to_string()
            };
            let summary = run.and_then(|r| {
                r.completion_report
                    .as_ref()
                    .map(|rep| rep.summary.clone())
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| r.leader_summary.clone())
            });
            let item =
                InboxItem::new(InboxSeverity::Success, InboxIcon::Completed, text).detail(summary);
            items.push(if mem_enabled && pending > 0 {
                item.primary(InboxAction::ReviewMemory)
                    .secondary(InboxAction::Inherit)
            } else {
                item.primary(InboxAction::Inherit)
            });
        }

        // Leader triage in progress (informational).
        let triaging = self
            .quest_ui
            .triaging_permissions
            .values()
            .filter(|p| quest_session_ids.contains(p.session_id.as_str()))
            .count();
        if triaging > 0 {
            items.push(InboxItem::new(
                InboxSeverity::Info,
                InboxIcon::Triage,
                match lang {
                    Language::Ja => format!(
                        "Party Leader がメンバーの権限要求（{triaging} 件）を一次確認中です…"
                    ),
                    Language::En => {
                        format!("Party Leader is triaging {triaging} member permission request(s)…")
                    }
                },
            ));
        }

        items
    }

    /// Runs a strip action. Every gate action only opens the gate's own surface.
    pub(super) fn run_board_inbox_action(
        &mut self,
        quest_id: &str,
        action: &InboxAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            InboxAction::OpenClear => self.open_quest_clear_confirmation(quest_id, window, cx),
            InboxAction::OpenPlanReview => self.open_plan_review(quest_id),
            InboxAction::ReviewPermission { request_id } => {
                let ui = &mut self.quest_board_ui;
                if ui.inbox_expanded_permission.as_deref() == Some(request_id.as_str()) {
                    ui.inbox_expanded_permission = None;
                } else {
                    ui.inbox_expanded_permission = Some(request_id.clone());
                }
            }
            InboxAction::OpenSession { session_id } => {
                if let Some(quest) = self.quest_board_selected_quest().cloned() {
                    self.open_quest_session_from_board(
                        &quest.project_id,
                        &quest.id,
                        Some(session_id.clone()),
                        window,
                        cx,
                    );
                }
            }
            InboxAction::AnswerQuestion { question_id } => {
                self.open_board_question(question_id, window, cx);
            }
            InboxAction::ResumeRun { run_id } => {
                self.resume_quest_execution(run_id, cx);
                self.refresh_quest_board_state();
            }
            InboxAction::DismissRecovery => self.dismiss_startup_recovery_report(cx),
            InboxAction::RetryTask { task_id } => {
                self.retry_quest_task_execution(task_id, cx);
                self.refresh_quest_board_state();
            }
            InboxAction::OpenPartyQuota => {
                self.quest_board_ui.active_tab = QuestBoardTab::PartyQuota;
                self.quest_board_ui.quota_section_open = true;
                self.refresh_quotas(Duration::ZERO, None);
                self.refresh_stats(QUOTA_REFRESH_SOON);
            }
            InboxAction::ReviewMemory => {
                if let Some(pid) = self
                    .quest_board_selected_quest()
                    .map(|q| q.project_id.clone())
                {
                    self.open_project_pending_memory(&pid);
                }
            }
            InboxAction::Inherit => self.open_quest_inherit_modal(quest_id, window, cx),
        }
        cx.notify();
    }

    /// Shows an open Leader question's answer card in the right pane's Leader tab.
    pub(in crate::app) fn open_board_question(
        &mut self,
        question_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_board_root = false;
        let ui = &mut self.quest_board_ui;
        ui.right_pane_open = true;
        ui.right_tab = BoardRightTab::Leader;
        ui.answering_question_id = Some(question_id.to_string());
        let input = ui.question_answer_input.clone();
        input.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
    }

    /// The needs-action strip (`None` when empty).
    pub(super) fn render_board_inbox_strip(
        &self,
        quest: &Quest,
        run: Option<&QuestRun>,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let items = self.board_inbox_items(quest, run, busy);
        if items.is_empty() {
            return None;
        }
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let (visible, overflow) = split_inbox(items);

        let permission_card = self.render_board_permission_card(quest, cx);
        let mut strip = div()
            .v_flex()
            .flex_shrink_0()
            // Leave room for the board and let the expanded card shrink before the rows.
            .when(permission_card.is_some(), |el| el.max_h(relative(0.5)))
            .px_4()
            .py_0p5()
            .bg(theme.background)
            .border_b_1()
            .border_color(theme.border);

        for (ix, item) in visible.iter().enumerate() {
            let color = item.severity.color(theme.muted_foreground);
            let qid_p = quest.id.clone();
            let qid_s = quest.id.clone();
            let primary = item.primary_action.clone();
            let secondary = item.secondary_action.clone();
            let detail: Option<SharedString> = item.detail.clone().map(SharedString::from);
            let expanded = matches!(
                &item.primary_action,
                Some(InboxAction::ReviewPermission { request_id })
                    if self.quest_board_ui.inbox_expanded_permission.as_deref() == Some(request_id.as_str())
            );
            strip = strip.child(
                div()
                    .id(("qb-inbox-row", ix))
                    .h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_2()
                    .h(px(INBOX_ROW_HEIGHT))
                    .child(item.icon.icon().small().text_color(color))
                    .child(
                        div()
                            .id(("qb-inbox-text", ix))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(theme.foreground)
                            .child(item.text.clone())
                            .when_some(detail, |el, d| {
                                el.tooltip(move |window, cx| {
                                    gpui_component::tooltip::Tooltip::new(d.clone())
                                        .build(window, cx)
                                })
                            }),
                    )
                    .when_some(secondary, |el, action| {
                        el.child(
                            Button::new(("qb-inbox-secondary", ix))
                                .xsmall()
                                .ghost()
                                .label(action.label(lang))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.run_board_inbox_action(&qid_s, &action, window, cx);
                                })),
                        )
                    })
                    .when_some(primary, |el, action| {
                        el.child(
                            Button::new(("qb-inbox-primary", ix))
                                .xsmall()
                                .when(expanded, |b| b.outline())
                                .when(!expanded, |b| b.primary())
                                .disabled(item.primary_disabled)
                                .when(expanded, |b| b.icon(IconName::ChevronUp))
                                .label(action.label(lang))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.run_board_inbox_action(&qid_p, &action, window, cx);
                                })),
                        )
                    }),
            );
        }

        if !overflow.is_empty() {
            let view = cx.entity().downgrade();
            let qid = quest.id.clone();
            let entries: Vec<(String, Option<InboxAction>, bool)> = overflow
                .iter()
                .map(|i| {
                    let label: String = if i.text.chars().count() > 80 {
                        format!("{}…", i.text.chars().take(80).collect::<String>())
                    } else {
                        i.text.clone()
                    };
                    (label, i.primary_action.clone(), i.primary_disabled)
                })
                .collect();
            strip = strip.child(
                div()
                    .h_flex()
                    .flex_shrink_0()
                    .h(px(INBOX_ROW_HEIGHT))
                    .items_center()
                    .child(
                        Button::new("qb-inbox-more")
                            .xsmall()
                            .ghost()
                            .icon(IconName::ChevronDown)
                            .label(more_label(overflow.len(), lang))
                            .dropdown_menu(move |menu, _, _| {
                                let mut menu = menu;
                                for (label, action, disabled) in entries.iter().cloned() {
                                    let v = view.clone();
                                    let qid = qid.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(label)
                                            .disabled(disabled || action.is_none())
                                            .on_click(move |_, window, cx| {
                                                if let Some(action) = action.as_ref() {
                                                    let _ = v.update(cx, |this, cx| {
                                                        this.run_board_inbox_action(
                                                            &qid, action, window, cx,
                                                        );
                                                    });
                                                }
                                            }),
                                    );
                                }
                                menu
                            }),
                    ),
            );
        }

        if let Some(card) = permission_card {
            strip = strip.child(card);
        }

        Some(strip.into_any_element())
    }

    /// Full card of the permission request expanded from the strip: whole description,
    /// Allow / Deny (the same decision the session card offers) and a session jump.
    fn render_board_permission_card(
        &self,
        quest: &Quest,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let rid = self.quest_board_ui.inbox_expanded_permission.as_deref()?;
        let perm = self
            .pending_permissions
            .iter()
            .find(|p| p.request_id == rid)?;
        let in_quest = self
            .quest_sessions(&quest.id)
            .any(|s| s.id == perm.session_id);
        if !in_quest {
            return None;
        }
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let rid_allow = perm.request_id.clone();
        let rid_deny = perm.request_id.clone();
        let allow_opt = super::super::runtime::pick_permission_option_id(&perm.options, true);
        let deny_opt = super::super::runtime::pick_permission_option_id(&perm.options, false);
        let sid_open = perm.session_id.clone();
        let pid_open = quest.project_id.clone();
        let qid_open = quest.id.clone();
        let session_title = self.session_title_by_id(&perm.session_id);
        Some(
            div()
                .v_flex()
                .min_h_0()
                .gap_1()
                .mb_1()
                .p_2()
                .rounded(px(6.0))
                .bg(status_surface(status_amber()))
                .border_1()
                .border_color(status_border(status_amber()))
                .child(
                    div()
                        .id(SharedString::from(format!("qb-perm-body-{rid}")))
                        .v_flex()
                        .min_h_0()
                        .gap_1()
                        .overflow_y_scroll()
                        .text_xs()
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_weight(FontWeight::BOLD)
                                .text_color(status_amber())
                                .child(icon_label(
                                    IconName::TriangleAlert,
                                    format!(
                                        "{} — [{session_title}] {}",
                                        t(
                                            lang,
                                            "ユーザーの判断が必要です",
                                            "User decision required"
                                        ),
                                        perm.title
                                    ),
                                )),
                        )
                        .when(!perm.description.trim().is_empty(), |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(theme.foreground)
                                    .child(perm.description.clone()),
                            )
                        }),
                )
                .child(
                    div()
                        .h_flex()
                        .flex_shrink_0()
                        .flex_wrap()
                        .items_center()
                        .justify_end()
                        .gap_1()
                        .child(
                            Button::new("qb-perm-card-open")
                                .xsmall()
                                .ghost()
                                .icon(IconName::ExternalLink)
                                .label(t(lang, "セッションを開く", "Open session"))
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
                        )
                        .child(
                            Button::new("qb-perm-card-deny")
                                .xsmall()
                                .outline()
                                .label(t(lang, "拒否", "Deny"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.quest_board_ui.inbox_expanded_permission = None;
                                    this.answer_permission(&rid_deny, deny_opt.clone(), window, cx);
                                })),
                        )
                        .when_some(allow_opt, |el, opt_id| {
                            el.child(
                                Button::new("qb-perm-card-allow")
                                    .xsmall()
                                    .primary()
                                    .label(t(lang, "許可", "Allow"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.quest_board_ui.inbox_expanded_permission = None;
                                        this.answer_permission(
                                            &rid_allow,
                                            Some(opt_id.clone()),
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                        }),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(sev: InboxSeverity, text: &str) -> InboxItem {
        InboxItem::new(sev, InboxIcon::Question, text.to_string())
    }

    #[test]
    fn inbox_split_sorts_by_severity_and_caps_visible_lines() {
        let items = vec![
            item(InboxSeverity::Info, "triage"),
            item(InboxSeverity::Warning, "q1"),
            item(InboxSeverity::Critical, "perm"),
            item(InboxSeverity::Success, "done"),
            item(InboxSeverity::Warning, "q2"),
        ];
        let (visible, overflow) = split_inbox(items);
        let v: Vec<&str> = visible.iter().map(|i| i.text.as_str()).collect();
        let o: Vec<&str> = overflow.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(v, ["perm", "q1", "q2"]);
        assert_eq!(o, ["done", "triage"]);

        let (visible, overflow) = split_inbox(vec![item(InboxSeverity::Info, "a")]);
        assert_eq!(visible.len(), 1);
        assert!(overflow.is_empty());
        let (visible, overflow) = split_inbox(Vec::new());
        assert!(visible.is_empty() && overflow.is_empty());
    }

    #[test]
    fn inbox_labels_are_localized_and_gate_actions_never_approve() {
        let actions = [
            InboxAction::OpenClear,
            InboxAction::OpenPlanReview,
            InboxAction::ReviewPermission {
                request_id: "r".into(),
            },
            InboxAction::OpenSession {
                session_id: "s".into(),
            },
            InboxAction::AnswerQuestion {
                question_id: "q".into(),
            },
            InboxAction::ResumeRun { run_id: "r".into() },
            InboxAction::DismissRecovery,
            InboxAction::RetryTask {
                task_id: "t".into(),
            },
            InboxAction::OpenPartyQuota,
            InboxAction::ReviewMemory,
            InboxAction::Inherit,
        ];
        for a in &actions {
            let ja = a.label(Language::Ja);
            let en = a.label(Language::En);
            assert!(!ja.is_empty() && !en.is_empty());
            assert_ne!(ja, en, "{a:?}");
            // No strip label approves or allows directly.
            assert!(!en.eq_ignore_ascii_case("approve") && !en.eq_ignore_ascii_case("allow"));
        }
        assert_eq!(more_label(4, Language::Ja), "他 4 件");
        assert_eq!(more_label(4, Language::En), "4 more");
    }
}
