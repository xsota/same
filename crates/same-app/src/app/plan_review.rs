//! Plan approval review (M5): a diff of a proposed plan against the previous
//! revision, a permission-widening warning computed against the last state the
//! user approved, and one shared review surface with a fixed footer
//! (Reject / Request Revision / Pause & Approve | Approve) used by the Quest
//! Board's plan review overlay. The chat inbox opens the same overlay.

use super::model_picker::{ModelPicker, ModelPickerChange};
use super::quest::{approval_mode_short, icon_label, QUEST_STRIP_HEIGHT};
use super::SameAppView;
use crate::i18n::t;
use crate::theme::{
    status_amber, status_border, status_green, status_red, status_surface, TextScale as _,
};
use gpui::{
    div, prelude::FluentBuilder as _, px, AnyElement, Context, FontWeight, Hsla,
    InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _};
use gpui_kit_assets::IconName as LucideIcon;
use same_core::{
    ApprovalMode, PartyMemberRuntime, PlannedPartyMember, PlannedTask, Quest, QuestPlan,
    QuestPlanStatus, QuestRun, QuestRunStatus, QuestStatus,
};

/// How a plan item compares with the previous revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ItemChange {
    Added,
    Modified,
    Unchanged,
}

/// Item-level diff of a proposed plan against the previous revision.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct PlanDiffSummary {
    /// Whether there was a previous revision to compare with.
    pub has_baseline: bool,
    pub added_tasks: Vec<String>,
    pub modified_tasks: Vec<String>,
    pub removed_tasks: Vec<String>,
    pub added_members: Vec<String>,
    pub modified_members: Vec<String>,
    pub removed_members: Vec<String>,
}

impl PlanDiffSummary {
    pub(super) fn member_change_count(&self) -> usize {
        self.added_members.len() + self.modified_members.len() + self.removed_members.len()
    }

    pub(super) fn task_change(&self, id: &str) -> ItemChange {
        change_of(
            id,
            self.has_baseline,
            &self.added_tasks,
            &self.modified_tasks,
        )
    }

    pub(super) fn member_change(&self, id: &str) -> ItemChange {
        change_of(
            id,
            self.has_baseline,
            &self.added_members,
            &self.modified_members,
        )
    }
}

fn change_of(id: &str, has_baseline: bool, added: &[String], modified: &[String]) -> ItemChange {
    if !has_baseline {
        ItemChange::Unchanged
    } else if added.iter().any(|a| a == id) {
        ItemChange::Added
    } else if modified.iter().any(|m| m == id) {
        ItemChange::Modified
    } else {
        ItemChange::Unchanged
    }
}

/// Diffs `members` / `tasks` (the plan as the user will approve it, i.e. with draft
/// edits applied) against `previous` (the previous revision). Items match by id;
/// "modified" is any field difference.
pub(super) fn compute_plan_diff(
    previous: Option<&QuestPlan>,
    members: &[PlannedPartyMember],
    tasks: &[PlannedTask],
) -> PlanDiffSummary {
    let Some(prev) = previous else {
        return PlanDiffSummary::default();
    };
    let mut out = PlanDiffSummary {
        has_baseline: true,
        ..Default::default()
    };
    for t in tasks {
        match prev.tasks.iter().find(|p| p.id == t.id) {
            None => out.added_tasks.push(t.id.clone()),
            Some(p) if p != t => out.modified_tasks.push(t.id.clone()),
            Some(_) => {}
        }
    }
    out.removed_tasks = prev
        .tasks
        .iter()
        .filter(|p| !tasks.iter().any(|t| t.id == p.id))
        .map(|p| p.id.clone())
        .collect();
    for m in members {
        match prev.party_members.iter().find(|p| p.id == m.id) {
            None => out.added_members.push(m.id.clone()),
            Some(p) if p != m => out.modified_members.push(m.id.clone()),
            Some(_) => {}
        }
    }
    out.removed_members = prev
        .party_members
        .iter()
        .filter(|p| !members.iter().any(|m| m.id == p.id))
        .map(|p| p.id.clone())
        .collect();
    out
}

/// Breadth of an approval mode: Read Only < Ask < Accept Edits < Full Access.
pub(super) fn approval_mode_rank(mode: ApprovalMode) -> u8 {
    match mode {
        ApprovalMode::Plan => 0,
        ApprovalMode::Ask => 1,
        ApprovalMode::AcceptEdits => 2,
        ApprovalMode::FullAccess => 3,
    }
}

/// A member whose effective approval mode would become wider than approved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PermissionEscalation {
    pub member_id: String,
    pub member_name: String,
    pub from: ApprovalMode,
    pub to: ApprovalMode,
}

/// The approval modes the user has already approved, per planned member id.
/// The baseline is the latest approved plan; failing that, the live run's members.
pub(super) fn approved_mode_baseline(
    approved_plan: Option<&QuestPlan>,
    run_members: &[PartyMemberRuntime],
) -> Vec<(String, Option<ApprovalMode>)> {
    if let Some(plan) = approved_plan {
        return plan
            .party_members
            .iter()
            .map(|m| (m.id.clone(), m.approval_mode))
            .collect();
    }
    run_members
        .iter()
        .map(|m| (m.planned_member_id.clone(), m.approval_mode))
        .collect()
}

/// Members whose effective mode (`None` resolves to `default_mode`, as the runtime
/// does) would be wider than what was approved. Members without an approved
/// counterpart are compared with `default_mode`.
pub(super) fn compute_permission_escalations(
    baseline: &[(String, Option<ApprovalMode>)],
    members: &[PlannedPartyMember],
    default_mode: ApprovalMode,
) -> Vec<PermissionEscalation> {
    members
        .iter()
        .filter_map(|m| {
            let to = m.approval_mode.unwrap_or(default_mode);
            let from = baseline
                .iter()
                .find(|(id, _)| id == &m.id)
                .map(|(_, mode)| mode.unwrap_or(default_mode))
                .unwrap_or(default_mode);
            (approval_mode_rank(to) > approval_mode_rank(from)).then(|| PermissionEscalation {
                member_id: m.id.clone(),
                member_name: m.name.clone(),
                from,
                to,
            })
        })
        .collect()
}

/// Picks the previous revision (highest revision below `current`) and the latest
/// approved revision below `current` out of a quest's plan history.
pub(super) fn pick_plan_baselines(
    plans: &[QuestPlan],
    current_revision: i64,
) -> (Option<QuestPlan>, Option<QuestPlan>) {
    let older = || plans.iter().filter(|p| p.revision < current_revision);
    let previous = older().max_by_key(|p| p.revision).cloned();
    let approved = older()
        .filter(|p| p.status == QuestPlanStatus::Approved || p.approved_at.is_some())
        .max_by_key(|p| p.revision)
        .cloned();
    (previous, approved)
}

impl SameAppView {
    /// The members of `plan` as they will be approved (the user's draft edits applied).
    pub(super) fn plan_members_for_review<'a>(
        &'a self,
        plan: &'a QuestPlan,
    ) -> &'a [PlannedPartyMember] {
        self.quest_ui
            .draft_members_by_plan
            .get(&plan.id)
            .filter(|m| !m.is_empty())
            .map(Vec::as_slice)
            .unwrap_or(&plan.party_members)
    }

    /// Diff + escalations for the Board's selected pending plan.
    pub(super) fn board_plan_review_data(
        &self,
        plan: &QuestPlan,
    ) -> (PlanDiffSummary, Vec<PermissionEscalation>) {
        let members = self.plan_members_for_review(plan);
        let diff = compute_plan_diff(
            self.quest_board_ui.previous_plan.as_ref(),
            members,
            &plan.tasks,
        );
        let baseline = approved_mode_baseline(
            self.quest_board_ui.approved_plan.as_ref(),
            &self.quest_board_ui.run_members,
        );
        let escalations =
            compute_permission_escalations(&baseline, members, self.config.default_approval_mode);
        (diff, escalations)
    }

    /// One-line "+N tasks / ~N changed / members" summary chips.
    pub(super) fn render_plan_diff_chips(
        &self,
        diff: &PlanDiffSummary,
        previous_revision: Option<i64>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let chip = |text: String, color: Hsla| {
            div()
                .flex_shrink_0()
                .px_1p5()
                .rounded_sm()
                .bg(status_surface(color))
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color)
                .child(text)
        };
        let mut row = div().h_flex().flex_wrap().items_center().gap_1();
        if !diff.has_baseline {
            return row.child(div().text_caption(theme.muted_foreground).child(t(
                lang,
                "初回の計画（比較対象なし）",
                "First plan (nothing to compare)",
            )));
        }
        if let Some(rev) = previous_revision {
            row = row.child(
                div()
                    .text_caption(theme.muted_foreground)
                    .child(match lang {
                        same_core::Language::Ja => format!("v{rev} との差分:"),
                        same_core::Language::En => format!("vs v{rev}:"),
                    }),
            );
        }
        let total = diff.added_tasks.len()
            + diff.modified_tasks.len()
            + diff.removed_tasks.len()
            + diff.member_change_count();
        if total == 0 {
            return row.child(div().text_caption(theme.muted_foreground).child(t(
                lang,
                "変更なし",
                "No changes",
            )));
        }
        if !diff.added_tasks.is_empty() {
            row = row.child(chip(
                match lang {
                    same_core::Language::Ja => format!("+{} タスク", diff.added_tasks.len()),
                    same_core::Language::En => format!("+{} tasks", diff.added_tasks.len()),
                },
                status_green().into(),
            ));
        }
        if !diff.modified_tasks.is_empty() {
            row = row.child(chip(
                match lang {
                    same_core::Language::Ja => format!("~{} 変更", diff.modified_tasks.len()),
                    same_core::Language::En => format!("~{} changed", diff.modified_tasks.len()),
                },
                status_amber().into(),
            ));
        }
        if !diff.removed_tasks.is_empty() {
            row = row.child(chip(
                match lang {
                    same_core::Language::Ja => format!("−{} 削除", diff.removed_tasks.len()),
                    same_core::Language::En => format!("−{} removed", diff.removed_tasks.len()),
                },
                status_red().into(),
            ));
        }
        if diff.member_change_count() > 0 {
            row = row.child(chip(
                match lang {
                    same_core::Language::Ja => format!(
                        "メンバー変更 +{} ~{} −{}",
                        diff.added_members.len(),
                        diff.modified_members.len(),
                        diff.removed_members.len()
                    ),
                    same_core::Language::En => format!(
                        "Members +{} ~{} −{}",
                        diff.added_members.len(),
                        diff.modified_members.len(),
                        diff.removed_members.len()
                    ),
                },
                theme.primary,
            ));
        }
        row
    }

    /// The permission-widening warning row (rendered only when there are escalations).
    pub(super) fn render_escalation_warning(
        &self,
        escalations: &[PermissionEscalation],
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        if escalations.is_empty() {
            return None;
        }
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let detail = escalations
            .iter()
            .map(|e| {
                format!(
                    "{}: {} → {}",
                    e.member_name,
                    approval_mode_short(Some(e.from)),
                    approval_mode_short(Some(e.to))
                )
            })
            .collect::<Vec<_>>()
            .join(" · ");
        Some(
            div()
                .h_flex()
                .items_start()
                .gap_1p5()
                .px_2()
                .py_1()
                .rounded_sm()
                .bg(status_surface(status_red()))
                .border_1()
                .border_color(status_border(status_red()))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(status_red())
                        .child(icon_label(
                            IconName::TriangleAlert,
                            t(lang, "権限の拡大を含みます", "Widens permissions"),
                        )),
                )
                .child(
                    div()
                        .min_w_0()
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(detail),
                ),
        )
    }

    /// The full plan review surface: header (title, diff summary, escalation warning),
    /// one scrolling body (members and tasks; unchanged items collapsible) and a fixed
    /// footer with the decision buttons. Used by the Quest Board plan review overlay.
    pub(super) fn render_plan_review(
        &self,
        quest: &Quest,
        plan: &QuestPlan,
        run: Option<&QuestRun>,
        any_quest_session_running: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let members = self.plan_members_for_review(plan);
        let (diff, escalations) = self.board_plan_review_data(plan);
        let previous_revision = self
            .quest_board_ui
            .previous_plan
            .as_ref()
            .map(|p| p.revision);
        let show_unchanged = self.quest_board_ui.plan_review_show_unchanged;
        let is_proposed = plan.status == QuestPlanStatus::Proposed;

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

        let is_member_prop = plan.summary.starts_with("[Member Proposal]");
        let title = if is_member_prop {
            format!(
                "{} (v{})",
                t(
                    lang,
                    "メンバー / 権限変更の提案",
                    "Member / Permission Proposal"
                ),
                plan.revision
            )
        } else {
            format!(
                "{} (v{})",
                t(lang, "実行計画の承認", "Plan Approval"),
                plan.revision
            )
        };

        // Header
        let header = div()
            .v_flex()
            .flex_shrink_0()
            .gap_1()
            .px_4()
            .py_2p5()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_title()
                            .text_color(theme.foreground)
                            .truncate()
                            .child(icon_label(LucideIcon::Zap, title)),
                    )
                    .when(is_proposed && !members.is_empty(), |el| {
                        el.child(self.render_plan_more_menu(
                            SharedString::from(format!("qb-plan-review-more-{}", plan.id)),
                            plan,
                            cx,
                        ))
                    }),
            )
            .child(self.render_plan_diff_chips(&diff, previous_revision, cx))
            .children(self.render_escalation_warning(&escalations, cx));

        // Body: members
        let unchanged_members = members
            .iter()
            .filter(|m| diff.member_change(&m.id) == ItemChange::Unchanged)
            .count();
        let unchanged_tasks = plan
            .tasks
            .iter()
            .filter(|t| diff.task_change(&t.id) == ItemChange::Unchanged)
            .count();
        let collapse_unchanged = diff.has_baseline && !show_unchanged;

        let mut body = div()
            .id("qb-plan-review-body")
            .v_flex()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_2()
            .px_4()
            .py_2p5();

        if !plan.summary.is_empty() {
            body = body.child(
                div()
                    .text_body()
                    .text_color(theme.foreground)
                    .child(plan.summary.clone()),
            );
        }

        body = body.child(section_title(
            &format!(
                "{} ({})",
                t(lang, "パーティ編成", "Party Roster"),
                members.len()
            ),
            &theme,
        ));
        for (m_idx, m) in members.iter().enumerate() {
            let change = diff.member_change(&m.id);
            if collapse_unchanged && change == ItemChange::Unchanged {
                continue;
            }
            let escalated = escalations.iter().any(|e| e.member_id == m.id);
            let prev_skills = self
                .quest_board_ui
                .previous_plan
                .as_ref()
                .and_then(|p| p.party_members.iter().find(|pm| pm.id == m.id))
                .map(|pm| pm.skills.as_slice());
            body = body.child(self.render_review_member_row(
                plan,
                m_idx,
                m,
                prev_skills,
                change,
                escalated,
                is_proposed,
                &quest.project_id,
                cx,
            ));
        }
        for removed in &diff.removed_members {
            body = body.child(removed_row(removed, lang, &theme));
        }

        body = body.child(section_title(
            &format!("{} ({})", t(lang, "タスク", "Tasks"), plan.tasks.len()),
            &theme,
        ));
        for task in &plan.tasks {
            let change = diff.task_change(&task.id);
            if collapse_unchanged && change == ItemChange::Unchanged {
                continue;
            }
            body = body.child(review_task_row(task, change, lang, &theme));
        }
        for removed in &diff.removed_tasks {
            body = body.child(removed_row(removed, lang, &theme));
        }

        if diff.has_baseline && unchanged_members + unchanged_tasks > 0 {
            body = body.child(
                div().h_flex().child(
                    Button::new("qb-plan-review-toggle-unchanged")
                        .xsmall()
                        .ghost()
                        .icon(if show_unchanged {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .label(if show_unchanged {
                            t(lang, "未変更の項目を隠す", "Hide unchanged items").to_string()
                        } else {
                            match lang {
                                same_core::Language::Ja => format!(
                                    "未変更の項目を表示（{} 件）",
                                    unchanged_members + unchanged_tasks
                                ),
                                same_core::Language::En => format!(
                                    "Show unchanged items ({})",
                                    unchanged_members + unchanged_tasks
                                ),
                            }
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.quest_board_ui.plan_review_show_unchanged =
                                !this.quest_board_ui.plan_review_show_unchanged;
                            cx.notify();
                        })),
                ),
            );
        }

        // Footer (fixed): Reject · Request Revision · Pause & Approve | Approve
        let footer =
            div()
                .h_flex()
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .gap_2()
                .px_4()
                .h(px(QUEST_STRIP_HEIGHT + 16.0))
                .border_t_1()
                .border_color(theme.border)
                .bg(theme.sidebar)
                .child(div().text_caption(theme.muted_foreground).truncate().child(
                    if is_proposed {
                        t(
                            lang,
                            "承認すると、この計画（とメンバー権限）で実行されます。",
                            "Approving runs this plan with these member permissions.",
                        )
                    } else {
                        t(
                            lang,
                            "この計画は承認待ちではありません。",
                            "This plan is not awaiting approval.",
                        )
                    },
                ))
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1p5()
                        .flex_shrink_0()
                        .child(
                            Button::new("qb-plan-review-reject")
                                .small()
                                .ghost()
                                .disabled(!is_proposed)
                                .label(t(lang, "却下", "Reject"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.reject_quest_plan_proposal(&qid_reject, &pid_reject, cx);
                                    this.quest_board_ui.overlay =
                                        super::quest_board::QuestBoardOverlay::None;
                                    this.refresh_quest_board_state();
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("qb-plan-review-revise")
                                .small()
                                .outline()
                                .disabled(!is_proposed)
                                .label(t(lang, "修正を依頼", "Request Revision"))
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
                            Button::new("qb-plan-review-pause-approve")
                                .small()
                                .primary()
                                .disabled(!is_proposed)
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
                                    this.quest_board_ui.overlay =
                                        super::quest_board::QuestBoardOverlay::None;
                                    this.refresh_quest_board_state();
                                    cx.notify();
                                }))
                        } else {
                            Button::new("qb-plan-review-approve")
                                .small()
                                .primary()
                                .disabled(
                                    !is_proposed
                                        || (any_quest_session_running
                                            && quest.status == QuestStatus::Running),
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
                                    this.quest_board_ui.overlay =
                                        super::quest_board::QuestBoardOverlay::None;
                                    this.refresh_quest_board_state();
                                    cx.notify();
                                }))
                        }),
                );

        div()
            .v_flex()
            .size_full()
            .min_h_0()
            .bg(theme.background)
            .child(header)
            .children(self.render_quest_confirm_banner(&quest.id, cx))
            .child(body)
            .child(footer)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_review_member_row(
        &self,
        plan: &QuestPlan,
        m_idx: usize,
        m: &PlannedPartyMember,
        prev_skills: Option<&[String]>,
        change: ItemChange,
        escalated: bool,
        editable: bool,
        project_id: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let skills_changed = prev_skills.is_some_and(|prev| prev != m.skills.as_slice());
        let skills_line = if !m.skills.is_empty() || skills_changed {
            let current = if m.skills.is_empty() {
                t(lang, "なし", "none").to_string()
            } else {
                m.skills.join(", ")
            };
            let text = if let Some(prev) = prev_skills.filter(|_| skills_changed) {
                let before = if prev.is_empty() {
                    t(lang, "なし", "none").to_string()
                } else {
                    prev.join(", ")
                };
                format!("{}: {} → {}", t(lang, "スキル", "Skills"), before, current)
            } else {
                format!("{}: {}", t(lang, "スキル", "Skills"), current)
            };
            Some((text, skills_changed))
        } else {
            None
        };
        let mode_label = approval_mode_short(m.approval_mode);
        let plan_id = plan.id.clone();
        let member_id = m.id.clone();
        let expected_provider = m.provider_id.clone();
        let draft_project = project_id.to_string();
        let picker = self.render_model_picker(
            ModelPicker {
                id: SharedString::from(format!("quest-plan-model-picker-{}-{}", plan.id, m.id)),
                execution: self.exec_pref_for_project(project_id),
                provider_id: m.provider_id.as_deref(),
                model: m.model.as_deref(),
                session_model: None,
                inherit_provider: true,
                provider_disabled: false,
                disabled: !editable,
            },
            move |this, change, _| {
                let default_provider = expected_provider
                    .is_none()
                    .then(|| {
                        this.default_member_provider(this.project_provider_scope(&draft_project))
                    })
                    .flatten()
                    .map(|p| p.id);
                let Some(member) = this
                    .quest_ui
                    .draft_members_by_plan
                    .get_mut(&plan_id)
                    .and_then(|members| members.iter_mut().find(|m| m.id == member_id))
                else {
                    return;
                };
                if member.provider_id == expected_provider {
                    apply_member_model_choice(member, default_provider.as_deref(), change);
                }
            },
            cx,
        );
        let pid_cycle_m = plan.id.clone();
        div()
            .h_flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_sm()
            .bg(theme.sidebar)
            .border_1()
            .border_color(change_border(change, &theme))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_1p5()
                    .min_w_0()
                    .children(change_badge(change, lang))
                    .child(
                        div()
                            .v_flex()
                            .min_w_0()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(format!("{} [{}]", m.name, m.role)),
                            )
                            .when(!m.description.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_caption(theme.muted_foreground)
                                        .child(m.description.clone()),
                                )
                            })
                            .when_some(skills_line, |el, (line, changed)| {
                                let color: Hsla = if changed {
                                    status_amber().into()
                                } else {
                                    theme.muted_foreground
                                };
                                el.child(div().text_caption(color).child(line))
                            })
                            .when(!m.constraints.is_empty(), |el| {
                                el.child(div().text_caption(theme.muted_foreground).child(format!(
                                    "{}: {}",
                                    t(lang, "制約", "Constraints"),
                                    m.constraints.join(" / ")
                                )))
                            }),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .flex_wrap()
                    .child(picker)
                    .child(
                        Button::new(("qb-review-member-mode", m_idx))
                            .xsmall()
                            .map(|b| if escalated { b.danger() } else { b.ghost() })
                            .disabled(!editable)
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
                    ),
            )
            .into_any_element()
    }
}

fn apply_member_model_choice(
    member: &mut PlannedPartyMember,
    default_provider: Option<&str>,
    change: ModelPickerChange,
) {
    match change {
        ModelPickerChange::Provider(provider_id) if member.provider_id != provider_id => {
            member.provider_id = provider_id;
            member.model = None;
        }
        ModelPickerChange::Model { provider_id, model }
            if member.provider_id.as_deref().or(default_provider) == Some(provider_id.as_str()) =>
        {
            // An explicit model belongs to the provider whose list supplied it.
            if model.is_some() && member.provider_id.is_none() {
                member.provider_id = Some(provider_id);
            }
            member.model = model;
        }
        _ => {}
    }
}

fn section_title(text: &str, theme: &gpui_component::Theme) -> gpui::Div {
    div()
        .pt_1()
        .text_xs()
        .font_weight(FontWeight::BOLD)
        .text_color(theme.muted_foreground)
        .child(text.to_string())
}

fn change_border(change: ItemChange, theme: &gpui_component::Theme) -> Hsla {
    match change {
        ItemChange::Added => status_border(status_green()),
        ItemChange::Modified => status_border(status_amber()),
        ItemChange::Unchanged => theme.border,
    }
}

fn change_badge(change: ItemChange, lang: same_core::Language) -> Option<gpui::Div> {
    let (text, color): (&str, Hsla) = match change {
        ItemChange::Added => (t(lang, "新規", "New"), status_green().into()),
        ItemChange::Modified => (t(lang, "変更", "Changed"), status_amber().into()),
        ItemChange::Unchanged => return None,
    };
    Some(
        div()
            .flex_shrink_0()
            .px_1()
            .rounded_sm()
            .bg(status_surface(color))
            .text_xs()
            .font_weight(FontWeight::BOLD)
            .text_color(color)
            .child(text),
    )
}

fn removed_row(id: &str, lang: same_core::Language, theme: &gpui_component::Theme) -> AnyElement {
    div()
        .h_flex()
        .items_center()
        .gap_1p5()
        .px_2()
        .py_1()
        .rounded_sm()
        .border_1()
        .border_color(status_border(status_red()))
        .text_xs()
        .text_color(theme.muted_foreground)
        .child(
            div()
                .px_1()
                .rounded_sm()
                .bg(status_surface(status_red()))
                .font_weight(FontWeight::BOLD)
                .text_color(status_red())
                .child(t(lang, "削除", "Removed")),
        )
        .child(id.to_string())
        .into_any_element()
}

fn review_task_row(
    task: &PlannedTask,
    change: ItemChange,
    lang: same_core::Language,
    theme: &gpui_component::Theme,
) -> AnyElement {
    let deps = if task.depends_on.is_empty() {
        String::new()
    } else {
        format!(" ← {}", task.depends_on.join(", "))
    };
    div()
        .v_flex()
        .gap_0p5()
        .px_2()
        .py_1()
        .rounded_sm()
        .bg(theme.sidebar)
        .border_1()
        .border_color(change_border(change, theme))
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
                        .children(change_badge(change, lang))
                        .child(
                            div()
                                .min_w_0()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(format!("[{}] {}{}", task.id, task.title, deps)),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_caption(theme.muted_foreground)
                        .child(format!("@{}", task.assigned_member_id)),
                ),
        )
        .when(!task.description.is_empty(), |el| {
            el.child(
                div()
                    .text_caption(theme.muted_foreground)
                    .child(task.description.clone()),
            )
        })
        .when(!task.acceptance_criteria.is_empty(), |el| {
            el.child(div().text_caption(theme.muted_foreground).child(format!(
                "{}: {}",
                t(lang, "受入条件", "Acceptance"),
                task.acceptance_criteria.join(" / ")
            )))
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn member(id: &str, mode: Option<ApprovalMode>) -> PlannedPartyMember {
        PlannedPartyMember {
            id: id.into(),
            name: format!("{id}-name"),
            role: "dev".into(),
            description: String::new(),
            provider_id: None,
            model: None,
            skills: vec![],
            approval_mode: mode,
            constraints: vec![],
        }
    }

    fn task(id: &str, title: &str) -> PlannedTask {
        PlannedTask {
            id: id.into(),
            title: title.into(),
            description: String::new(),
            assigned_member_id: "m1".into(),
            depends_on: vec![],
            can_run_parallel: false,
            acceptance_criteria: vec![],
        }
    }

    fn plan(
        rev: i64,
        status: QuestPlanStatus,
        members: Vec<PlannedPartyMember>,
        tasks: Vec<PlannedTask>,
    ) -> QuestPlan {
        QuestPlan {
            id: format!("p{rev}"),
            quest_id: "q".into(),
            revision: rev,
            status,
            summary: String::new(),
            party_members: members,
            tasks,
            created_by_session_id: None,
            approved_at: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn draft_model_choice_stays_bound_to_its_provider() {
        let mut draft = member("m1", Some(ApprovalMode::Ask));
        apply_member_model_choice(
            &mut draft,
            Some("first"),
            ModelPickerChange::Model {
                provider_id: "first".into(),
                model: Some("first-model".into()),
            },
        );
        assert_eq!(draft.provider_id.as_deref(), Some("first"));
        assert_eq!(draft.model.as_deref(), Some("first-model"));

        apply_member_model_choice(
            &mut draft,
            Some("first"),
            ModelPickerChange::Provider(Some("second".into())),
        );
        assert_eq!(draft.provider_id.as_deref(), Some("second"));
        assert_eq!(draft.model, None);
        apply_member_model_choice(
            &mut draft,
            Some("first"),
            ModelPickerChange::Model {
                provider_id: "first".into(),
                model: Some("first-model".into()),
            },
        );
        assert_eq!(draft.model, None);
        assert_eq!(draft.approval_mode, Some(ApprovalMode::Ask));
    }

    #[test]
    fn plan_diff_counts_added_modified_removed_tasks_and_members() {
        let prev = plan(
            1,
            QuestPlanStatus::Superseded,
            vec![member("m1", None), member("m2", None)],
            vec![task("t1", "A"), task("t2", "B"), task("t3", "C")],
        );
        let members = vec![member("m1", None), member("m3", Some(ApprovalMode::Ask))];
        let mut m1_changed = members.clone();
        m1_changed[0].role = "reviewer".into();
        let tasks = vec![task("t1", "A"), task("t2", "B2"), task("t4", "D")];

        let d = compute_plan_diff(Some(&prev), &m1_changed, &tasks);
        assert!(d.has_baseline);
        assert_eq!(d.added_tasks, vec!["t4"]);
        assert_eq!(d.modified_tasks, vec!["t2"]);
        assert_eq!(d.removed_tasks, vec!["t3"]);
        assert_eq!(d.added_members, vec!["m3"]);
        assert_eq!(d.modified_members, vec!["m1"]);
        assert_eq!(d.removed_members, vec!["m2"]);
        assert_eq!(d.member_change_count(), 3);
        assert_eq!(d.task_change("t1"), ItemChange::Unchanged);
        assert_eq!(d.task_change("t4"), ItemChange::Added);
        assert_eq!(d.member_change("m1"), ItemChange::Modified);

        let unchanged = compute_plan_diff(Some(&prev), &prev.party_members, &prev.tasks);
        assert_eq!(
            unchanged.added_tasks.len() + unchanged.modified_tasks.len(),
            0
        );
        assert_eq!(unchanged.member_change_count(), 0);

        let first = compute_plan_diff(None, &members, &tasks);
        assert!(!first.has_baseline);
        assert_eq!(first.task_change("t4"), ItemChange::Unchanged);
    }

    #[test]
    fn escalations_follow_draft_modes_and_resolve_default() {
        let approved = plan(
            1,
            QuestPlanStatus::Approved,
            vec![member("m1", Some(ApprovalMode::Ask)), member("m2", None)],
            vec![],
        );
        let baseline = approved_mode_baseline(Some(&approved), &[]);
        // m1 widened Ask -> FullAccess; m2 None(=Ask default) -> AcceptEdits; m3 new at default.
        let draft = vec![
            member("m1", Some(ApprovalMode::FullAccess)),
            member("m2", Some(ApprovalMode::AcceptEdits)),
            member("m3", None),
            member("m4", Some(ApprovalMode::Plan)),
        ];
        let esc = compute_permission_escalations(&baseline, &draft, ApprovalMode::Ask);
        let ids: Vec<&str> = esc.iter().map(|e| e.member_id.as_str()).collect();
        assert_eq!(ids, vec!["m1", "m2"]);
        assert_eq!(esc[0].from, ApprovalMode::Ask);
        assert_eq!(esc[0].to, ApprovalMode::FullAccess);

        // Narrowing or equal never warns.
        let narrow = vec![member("m1", Some(ApprovalMode::Plan)), member("m2", None)];
        assert!(compute_permission_escalations(&baseline, &narrow, ApprovalMode::Ask).is_empty());

        // Without any approved state, a FullAccess member widens beyond the default.
        let fresh = compute_permission_escalations(
            &[],
            &[member("x", Some(ApprovalMode::FullAccess))],
            ApprovalMode::Ask,
        );
        assert_eq!(fresh.len(), 1);
    }

    #[test]
    fn baselines_pick_previous_revision_and_latest_approved() {
        let plans = vec![
            plan(4, QuestPlanStatus::Proposed, vec![], vec![]),
            plan(
                3,
                QuestPlanStatus::Rejected,
                vec![member("m", Some(ApprovalMode::FullAccess))],
                vec![],
            ),
            plan(2, QuestPlanStatus::Superseded, vec![], vec![]),
            plan(1, QuestPlanStatus::Approved, vec![], vec![]),
        ];
        let mut with_approved_at = plans.clone();
        with_approved_at[2].approved_at = Some(Utc::now());

        let (prev, approved) = pick_plan_baselines(&plans, 4);
        assert_eq!(prev.map(|p| p.revision), Some(3));
        assert_eq!(approved.map(|p| p.revision), Some(1));

        // A superseded plan that had been approved is the latest approved state.
        let (_, approved) = pick_plan_baselines(&with_approved_at, 4);
        assert_eq!(approved.map(|p| p.revision), Some(2));

        let (prev, approved) = pick_plan_baselines(&plans, 1);
        assert!(prev.is_none() && approved.is_none());
    }

    #[test]
    fn approval_mode_rank_orders_breadth() {
        assert!(approval_mode_rank(ApprovalMode::Plan) < approval_mode_rank(ApprovalMode::Ask));
        assert!(
            approval_mode_rank(ApprovalMode::Ask) < approval_mode_rank(ApprovalMode::AcceptEdits)
        );
        assert!(
            approval_mode_rank(ApprovalMode::AcceptEdits)
                < approval_mode_rank(ApprovalMode::FullAccess)
        );
    }
}
