//! `same.quest` navigation chrome shared by the chat sidebar and the Quest Board left rail:
//!
//! * one Quest row skeleton (status dot · title · needs-action badge · progress `5/9`),
//!   grouped by status ([`RailGroup`]) with the finished group collapsed,
//! * the Quest delete confirmation dialog (deletion moved from a hover ✕ to `⋯`).

use same_ext_quest::QuestCrud;
use same_ext_quest::QuestStore;

use super::board::QuestBoardOverlay;
use super::inbox::{quest_dot_color, QuestDigest, RailGroup};
use crate::app::nav::monogram;
use crate::app::responsive::RAIL_COLLAPSED_WIDTH;
use crate::app::*;

/// Which surface a Quest row lives on (decides what a click does).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum QuestRowSurface {
    /// Click = Leader chat + session filter; `›` = Board.
    Sidebar,
    /// Click = select the Quest on the Board.
    BoardRail,
}

/// Groups `digests` (kept in their incoming order inside each group).
pub(in crate::app) fn group_digests<'a>(
    digests: &[&'a QuestDigest],
    extra_actions: impl Fn(&QuestDigest) -> usize,
) -> Vec<(RailGroup, Vec<&'a QuestDigest>)> {
    RailGroup::ALL
        .into_iter()
        .map(|g| {
            (
                g,
                digests
                    .iter()
                    .copied()
                    .filter(|d| d.group(extra_actions(d)) == g)
                    .collect::<Vec<_>>(),
            )
        })
        .filter(|(_, v)| !v.is_empty())
        .collect()
}

impl SameAppView {
    /// Needs-action count of a Quest: gate items + its sessions' permission / input requests.
    fn quest_extra_actions(&self, d: &QuestDigest) -> usize {
        self.quest_session_action_count(&d.quest_id)
    }

    /// Quest rows grouped by status; the "Done" group folds. `collapsed` renders the 56px
    /// icon variant (dot + monogram + badge).
    pub(in crate::app) fn render_grouped_quest_rows(
        &self,
        surface: QuestRowSurface,
        digests: &[QuestDigest],
        selected_qid: Option<&str>,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let mut out = Vec::new();
        let refs: Vec<&QuestDigest> = digests.iter().collect();
        for (group, list) in group_digests(&refs, |d| self.quest_extra_actions(d)) {
            let folded = group == RailGroup::Done && !self.quest_done_group_open;
            if !collapsed {
                let count = list.len();
                out.push(
                    div()
                        .id(SharedString::from(format!("{surface:?}-group-{group:?}")))
                        .h_flex()
                        .items_center()
                        .gap_1()
                        .px_1()
                        .pt_1()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if group == RailGroup::NeedsAction {
                            Hsla::from(status_amber())
                        } else {
                            theme.muted_foreground
                        })
                        .when(group == RailGroup::Done, |d| {
                            d.cursor_pointer()
                                .child(
                                    Icon::new(if folded {
                                        IconName::ChevronRight
                                    } else {
                                        IconName::ChevronDown
                                    })
                                    .xsmall(),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.quest_done_group_open = !this.quest_done_group_open;
                                    cx.notify();
                                }))
                        })
                        .child(format!("{} ({count})", group.label(lang)))
                        .into_any_element(),
                );
            } else if !out.is_empty() {
                out.push(
                    div()
                        .mx_2()
                        .my_1()
                        .h(px(1.0))
                        .bg(theme.border)
                        .into_any_element(),
                );
            }
            if folded && !collapsed {
                continue;
            }
            for d in list {
                let selected = selected_qid == Some(d.quest_id.as_str());
                out.push(self.render_quest_row(surface, d, selected, collapsed, &theme, cx));
            }
        }
        out
    }

    fn render_quest_row(
        &self,
        surface: QuestRowSurface,
        d: &QuestDigest,
        selected: bool,
        collapsed: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.config.language;
        let actions = d.gate_count() + self.quest_extra_actions(d);
        let dot = quest_dot_color(d.status, theme.muted_foreground);
        let qid = d.quest_id.clone();
        let pid = d.project_id.clone();
        let leader = d.leader_session_id.clone();
        let pinned = self
            .quests
            .iter()
            .chain(self.quest_board_ui.quests.iter())
            .any(|q| q.id == d.quest_id && q.pinned);
        let title = if d.has_parent {
            format!("↳ {}", d.title)
        } else {
            d.title.clone()
        };
        let status_label = ext::quest::chat_strip::quest_status_badge_label(d.status, lang);
        let tooltip_text = match d.progress_label() {
            Some(p) => format!("{title} · {status_label} · {p}"),
            None => format!("{title} · {status_label}"),
        };
        let id = SharedString::from(format!("{surface:?}-quest-{}", d.quest_id));
        let badge = |n: usize| {
            div()
                .flex_shrink_0()
                .min_w(px(16.0))
                .h(px(16.0))
                .px_1()
                .rounded_full()
                .h_flex()
                .items_center()
                .justify_center()
                .bg(status_amber())
                .text_color(gpui::black())
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .child(n.to_string())
        };

        let mut row = div()
            .id(id)
            .group("qrow")
            .h_flex()
            .items_center()
            .gap_1p5()
            .rounded(px(6.0))
            .cursor_pointer()
            .when(selected, |d| d.bg(theme.list_active))
            .when(!selected, |d| d.hover(|s| s.bg(theme.list_hover)))
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(tooltip_text.clone()).build(window, cx)
            });

        if collapsed {
            row = row
                .relative()
                .justify_center()
                .size(px(36.0))
                .mx_auto()
                .child(
                    div()
                        .size(px(28.0))
                        .rounded_full()
                        .h_flex()
                        .items_center()
                        .justify_center()
                        .border_2()
                        .border_color(dot)
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(monogram(&d.title)),
                )
                .when(actions > 0, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top(px(-2.0))
                            .right(px(-2.0))
                            .child(badge(actions)),
                    )
                });
        } else {
            row = row
                .w_full()
                .px_2()
                .py_1()
                .text_sm()
                .child(div().size(px(8.0)).rounded_full().flex_shrink_0().bg(dot))
                .child(div().flex_1().min_w_0().truncate().child(title))
                .when(pinned, |el| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("★"),
                    )
                })
                .when(actions > 0, |el| el.child(badge(actions)))
                .when_some(d.progress_label(), |el, p| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(p),
                    )
                });
            if surface == QuestRowSurface::Sidebar {
                let qid_board = qid.clone();
                let qid_del = qid.clone();
                let view = cx.entity().downgrade();
                row = row
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "quest-board-open-{}",
                                d.quest_id
                            )))
                            .flex_shrink_0()
                            .px_1()
                            .rounded(px(4.0))
                            .text_color(theme.muted_foreground)
                            .hover(|s| s.bg(theme.list_hover).text_color(theme.foreground))
                            .child(Icon::new(IconName::ChevronRight).xsmall())
                            .tooltip(move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(t(
                                    lang,
                                    "クエストボードで開く",
                                    "Open on Quest Board",
                                ))
                                .build(window, cx)
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.selected_quest_filter = Some(qid_board.clone());
                                this.open_quest_board(Some(qid_board.clone()), None);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .child(
                                Button::new(SharedString::from(format!(
                                    "quest-more-{}",
                                    d.quest_id
                                )))
                                .xsmall()
                                .ghost()
                                .icon(IconName::Ellipsis)
                                .tooltip(ext::quest::chat_strip::label_more_actions(lang))
                                .dropdown_menu(
                                    move |menu, _, _| {
                                        let v = view.clone();
                                        let v_pin = view.clone();
                                        let q = qid_del.clone();
                                        let q_pin = qid_del.clone();
                                        menu.item(
                                            PopupMenuItem::new(if pinned {
                                                t(lang, "ピン留めを外す", "Unpin")
                                            } else {
                                                t(
                                                    lang,
                                                    "ピン留め（自動アーカイブしない）",
                                                    "Pin (never archived automatically)",
                                                )
                                            })
                                            .on_click(move |_, _, cx| {
                                                let _ = v_pin.update(cx, |this, cx| {
                                                    this.toggle_quest_pinned(&q_pin);
                                                    cx.notify();
                                                });
                                            }),
                                        )
                                        .item(
                                            PopupMenuItem::new(t(lang, "削除…", "Delete…"))
                                                .on_click(move |_, _, cx| {
                                                    let _ = v.update(cx, |this, cx| {
                                                        this.pending_quest_delete = Some(q.clone());
                                                        cx.notify();
                                                    });
                                                }),
                                        )
                                    },
                                ),
                            ),
                    );
            }
        }

        row.on_click(cx.listener(move |this, _, window, cx| {
            match surface {
                QuestRowSurface::Sidebar => {
                    this.selected_quest_filter = Some(qid.clone());
                    this.active_view = MainView::Chat;
                    // Prefer the Party Leader chat, else the Quest's most recent session.
                    let target = leader
                        .clone()
                        .filter(|sid| this.sessions.iter().any(|s| &s.id == sid))
                        .or_else(|| {
                            this.sessions
                                .iter()
                                .find(|s| s.group_id.as_deref() == Some(qid.as_str()))
                                .map(|s| s.id.clone())
                        });
                    if let Some(sid) = target {
                        this.select_session(sid, window, cx);
                    }
                }
                QuestRowSurface::BoardRail => {
                    if this.quest_board_ui.viewing_project_id.as_deref() != Some(pid.as_str()) {
                        this.quest_board_ui.viewing_project_id = Some(pid.clone());
                    }
                    this.quest_board_ui.selected_quest_id = Some(qid.clone());
                    this.quest_board_ui.selected_task_id = None;
                    this.quest_board_ui.overlay = QuestBoardOverlay::None;
                    this.quest_board_ui.instruction_target = None;
                    this.quest_board_ui.editing_member_model_id = None;
                    this.quest_board_ui.answering_question_id = None;
                    this.refresh_quest_board_state();
                }
            }
            cx.notify();
        }))
        .into_any_element()
    }

    /// Deletes a Quest after the confirmation dialog.
    fn delete_quest_confirmed(&mut self, qid: &str) {
        let scratch_root = self
            .storage
            .get_quest(qid)
            .ok()
            .flatten()
            .and_then(|q| self.scratch_root_of_project(&q.project_id));
        if let Some(root) = scratch_root.as_deref() {
            self.pin_scratch_quest_chats(root, qid);
        }
        if let Err(e) = self.storage.delete_quest(qid) {
            self.note(
                NoteKind::Error,
                match self.config.language {
                    Language::Ja => format!("クエストを削除できませんでした: {e:#}"),
                    Language::En => format!("Could not delete Quest: {e:#}"),
                },
            );
            return;
        }
        // Its chats keep working in the Quest's "No project" folder; it goes
        // once none does.
        if let Some(root) = scratch_root {
            self.remove_scratch_quest_dir_if_unused(&root, qid);
        }
        self.quests.retain(|q| q.id != qid);
        self.quest_board_ui.quests.retain(|q| q.id != qid);
        self.quest_digests.remove(qid);
        for s in self.sessions.iter_mut() {
            if s.group_id.as_deref() == Some(qid) {
                s.group_id = None;
            }
        }
        if self.selected_quest_filter.as_deref() == Some(qid) {
            self.selected_quest_filter = None;
        }
        if self.quest_board_ui.selected_quest_id.as_deref() == Some(qid) {
            self.quest_board_ui.selected_quest_id = None;
        }
    }

    /// Centered confirmation dialog for deleting a Quest.
    pub(in crate::app) fn render_quest_delete_dialog(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.is_quest_enabled() {
            return None;
        }
        let qid = self.pending_quest_delete.clone()?;
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let title = self
            .quests
            .iter()
            .chain(self.quest_board_ui.quests.iter())
            .find(|q| q.id == qid)
            .map(|q| q.title.clone())
            .unwrap_or_default();
        let sessions = self
            .sessions
            .iter()
            .filter(|s| s.group_id.as_deref() == Some(qid.as_str()))
            .count();
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(gpui::black().opacity(0.35))
                .h_flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .id("quest-delete-dialog")
                        .w(self.modal_w(420.0))
                        .v_flex()
                        .gap_3()
                        .p_4()
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .shadow_lg()
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(t(lang, "クエストを削除しますか？", "Delete this Quest?")),
                        )
                        .child(div().text_sm().line_clamp(2).child(title))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(match lang {
                                    Language::Ja => format!(
                                        "計画・実行履歴・質問が削除されます。紐づく {sessions} 件のセッションは残り、クエストから外れます。この操作は取り消せません。"
                                    ),
                                    Language::En => format!(
                                        "Its plans, runs and questions are deleted. The {sessions} linked sessions are kept and unlinked. This cannot be undone."
                                    ),
                                }),
                        )
                        .child(
                            div()
                                .h_flex()
                                .flex_wrap()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("quest-delete-cancel")
                                        .small()
                                        .ghost()
                                        .label(t(lang, "キャンセル", "Cancel"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.pending_quest_delete = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("quest-delete-confirm")
                                        .small()
                                        .danger()
                                        .label(t(lang, "削除", "Delete"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.pending_quest_delete = None;
                                            this.delete_quest_confirmed(&qid);
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Width of the Board rail for the current state.
    pub(in crate::app) fn board_rail_width(&self) -> f32 {
        if self.board_rail_expanded() {
            self.left_sidebar_width
        } else {
            RAIL_COLLAPSED_WIDTH
        }
    }
    pub(in crate::app) fn toggle_quest_pinned(&mut self, quest_id: &str) {
        let Some(pinned) = self
            .quests
            .iter()
            .find(|q| q.id == quest_id)
            .map(|q| !q.pinned)
        else {
            return;
        };
        if let Err(e) = self.storage.set_quest_pinned(quest_id, pinned) {
            self.note(NoteKind::Error, format!("{e:#}"));
            return;
        }
        for q in self
            .quests
            .iter_mut()
            .chain(self.quest_board_ui.quests.iter_mut())
            .filter(|q| q.id == quest_id)
        {
            q.pinned = pinned;
        }
    }

    pub(in crate::app) fn render_quests_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        div()
            .v_flex()
            .gap_1()
            .child(
                div()
                    .h_flex()
                    .justify_between()
                    .items_center()
                    .child(section_label(t(lang, "クエスト", "QUESTS"), &theme))
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_0p5()
                            .child(
                                Button::new("btn-open-quest-board")
                                    .xsmall()
                                    .ghost()
                                    .tooltip(t(lang, "クエストボードを開く", "Open Quest Board"))
                                    .label(t(lang, "ボード", "Board"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let qid =
                                            this.selected_quest_filter.clone().or_else(|| {
                                                this.current_session()
                                                    .and_then(|s| s.group_id.clone())
                                            });
                                        this.open_quest_board(qid, None);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("btn-new-quest")
                                    .xsmall()
                                    .ghost()
                                    .tooltip(t(lang, "クエストを作成", "New quest"))
                                    .label("+")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.show_new_quest_form = !this.show_new_quest_form;
                                        if this.show_new_quest_form {
                                            this.new_quest_title
                                                .update(cx, |i, cx| i.focus(window, cx));
                                        }
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .when(self.show_new_quest_form, |el| {
                el.child(
                    div()
                        .v_flex()
                        .gap_1()
                        .p_2()
                        .rounded(px(6.0))
                        .bg(theme.background)
                        .border_1()
                        .border_color(theme.border)
                        .child(Input::new(&self.new_quest_title).xsmall())
                        .child(Input::new(&self.new_quest_goal).xsmall())
                        .child(
                            div()
                                .h_flex()
                                .gap_1()
                                .justify_end()
                                .child(
                                    Button::new("cancel-new-quest")
                                        .xsmall()
                                        .ghost()
                                        .label(t(lang, "キャンセル", "Cancel"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.show_new_quest_form = false;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("confirm-new-quest")
                                        .xsmall()
                                        .primary()
                                        .label(t(lang, "作成", "Create"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.create_quest_from_form(window, cx);
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            })
            .child(
                div()
                    .id("quests-scroll")
                    .v_flex()
                    .max_h(px(220.0))
                    .overflow_y_scroll()
                    .child(
                        list_row("quest-all", self.selected_quest_filter.is_none(), &theme)
                            .child(div().text_xs().child("☰"))
                            .child(div().flex_1().truncate().child(t(
                                lang,
                                "すべてのセッション",
                                "All sessions",
                            )))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(self.sessions.len().to_string()),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.selected_quest_filter = None;
                                this.active_view = MainView::Chat;
                                cx.notify();
                            })),
                    )
                    .children(self.render_grouped_quest_rows(
                        QuestRowSurface::Sidebar,
                        &self.project_digests(self.selected_project_id.as_deref()),
                        self.selected_quest_filter.as_deref(),
                        false,
                        cx,
                    )),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::super::chat_strip::QuestPrioritySummary;
    use super::*;
    use same_ext_quest::QuestStatus;

    fn digest(id: &str, status: QuestStatus, questions: usize) -> QuestDigest {
        QuestDigest {
            project_id: "p".into(),
            quest_id: id.into(),
            title: id.into(),
            status,
            has_parent: false,
            leader_session_id: None,
            priority: QuestPrioritySummary {
                needs_completion_confirmation: false,
                open_question_count: questions,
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
    fn grouping_orders_groups_and_keeps_row_order() {
        let a = digest("a", QuestStatus::Completed, 0);
        let b = digest("b", QuestStatus::Running, 0);
        let c = digest("c", QuestStatus::Planning, 1);
        let d = digest("d", QuestStatus::Planning, 0);
        let e = digest("e", QuestStatus::Running, 0);
        let all = vec![&a, &b, &c, &d, &e];
        let groups = group_digests(&all, |_| 0);
        let shape: Vec<(RailGroup, Vec<&str>)> = groups
            .iter()
            .map(|(g, v)| (*g, v.iter().map(|d| d.quest_id.as_str()).collect()))
            .collect();
        assert_eq!(
            shape,
            vec![
                (RailGroup::NeedsAction, vec!["c"]),
                (RailGroup::Running, vec!["b", "e"]),
                (RailGroup::Planning, vec!["d"]),
                (RailGroup::Done, vec!["a"]),
            ]
        );
        // Session-level requests (permission / input) also lift a Quest into "needs action".
        let groups = group_digests(&all, |d| usize::from(d.quest_id == "b"));
        assert_eq!(groups[0].1.len(), 2);
    }
}
