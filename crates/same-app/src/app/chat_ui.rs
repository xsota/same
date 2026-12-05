//! Chat building blocks shared by the full chat screen and the Quest Board's
//! Party Leader side chat: the live-reply message, the trailing "tail" with
//! permission / question cards, and the composer card. Both surfaces call the
//! same functions; [`ChatDensity`] only changes spacing, widths and control
//! sizes, never behaviour or appearance of the cards themselves.

use super::{MainView, SameAppView};
use crate::i18n::t;
use chrono::Utc;
use gpui::{
    div, prelude::FluentBuilder as _, px, AnyElement, Context, Div, InteractiveElement,
    ParentElement, Pixels, SharedString, Stateful, Styled,
};
use gpui_component::{ActiveTheme as _, StyledExt as _};
use same_core::{Message, MessageRole, PermissionRequest, Session, SessionStatus};

/// How much room a chat surface has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChatDensity {
    /// The main chat screen (centered 920px reading column).
    Full,
    /// A narrow side pane (Quest Board Party Leader chat).
    Compact,
}

impl ChatDensity {
    pub(super) fn is_compact(self) -> bool {
        self == ChatDensity::Compact
    }

    /// Corner radius of the composer card.
    pub(super) fn composer_radius(self) -> Pixels {
        match self {
            ChatDensity::Full => px(20.0),
            ChatDensity::Compact => px(14.0),
        }
    }

    /// Max width of a user bubble relative to the column.
    pub(super) fn user_bubble_max(self) -> f32 {
        match self {
            ChatDensity::Full => 0.85,
            ChatDensity::Compact => 0.92,
        }
    }

    /// Vertical gap between items in the trailing feed item.
    pub(super) fn tail_gap(self) -> Pixels {
        match self {
            ChatDensity::Full => px(16.0),
            ChatDensity::Compact => px(10.0),
        }
    }
}

/// Where a composer sends its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ComposerTarget {
    /// The main chat prompt of the selected session.
    Main,
    /// The Quest Board side chat: an instruction to this Quest's Party Leader
    /// (sanitised, and queued while the Leader is busy).
    BoardLeader { quest_id: String },
}

impl ComposerTarget {
    pub(super) fn density(&self) -> ChatDensity {
        match self {
            ComposerTarget::Main => ChatDensity::Full,
            ComposerTarget::BoardLeader { .. } => ChatDensity::Compact,
        }
    }

    /// Prefix keeping element ids unique per surface.
    pub(super) fn id_prefix(&self) -> &'static str {
        match self {
            ComposerTarget::Main => "",
            ComposerTarget::BoardLeader { .. } => "qb-leader-",
        }
    }
}

impl SameAppView {
    /// The in-progress assistant reply of `session` as a [`Message`], plus a
    /// proposed plan if the agent produced one.
    pub(super) fn live_message_for(&self, session: &Session) -> Option<(Message, Option<String>)> {
        self.live_drafts.get(&session.id).map(|draft| {
            (
                Message {
                    id: draft.id.clone(),
                    session_id: session.id.clone(),
                    role: MessageRole::Assistant,
                    content: draft.content.clone(),
                    thinking: if draft.thinking.is_empty() {
                        None
                    } else {
                        Some(draft.thinking.clone())
                    },
                    tool_calls: draft.tool_calls.clone(),
                    provider_id: Some(session.provider_id.clone()),
                    model: session.model.clone(),
                    created_at: Utc::now(),
                },
                draft.plan.clone(),
            )
        })
    }

    /// The trailing part of a chat feed: the live reply, permission cards,
    /// question cards and the "interrupted" notice. `last_message` is the
    /// session's latest stored message (for the interrupted check).
    ///
    /// Keyboard answers are only wired on the full chat (the side chat's cards
    /// are click-only so they never steal focus from the Board).
    pub(super) fn render_chat_tail(
        &self,
        ix: usize,
        session: &Session,
        last_message: Option<&Message>,
        density: ChatDensity,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let running = self.is_session_running(&session.id);
        let live_msg = self.live_message_for(session);
        let pending_perms: Vec<PermissionRequest> = self
            .pending_permissions
            .iter()
            .filter(|r| r.session_id == session.id)
            .cloned()
            .collect();
        let input_ixs: Vec<usize> = self
            .pending_inputs
            .iter()
            .enumerate()
            .filter(|(_, p)| p.request.session_id == session.id)
            .map(|(i, _)| i)
            .collect();
        let waiting = !pending_perms.is_empty() || !input_ixs.is_empty();
        let keyboard = !density.is_compact();
        let no_perms = pending_perms.is_empty();

        div()
            .v_flex()
            .w_full()
            .gap(density.tail_gap())
            .when_some(live_msg, |el, (m, plan)| {
                el.child(self.render_message(ix, &m, Some(waiting), None, density, cx))
                    .when_some(plan, |el, plan: String| {
                        el.child(self.render_plan_card(&m.id, &plan, false, cx))
                    })
            })
            // Only the first card takes keyboard answers.
            .children(
                pending_perms
                    .into_iter()
                    .enumerate()
                    .map(|(i, req)| self.render_permission(req, keyboard && i == 0, cx)),
            )
            .children(input_ixs.iter().enumerate().map(|(n, &i)| {
                let first = keyboard && n == 0 && no_perms;
                self.render_user_input(&self.pending_inputs[i], first, cx)
            }))
            .when(
                !running
                    && session.status == SessionStatus::Interrupted
                    && last_message.is_some_and(|m| m.role == MessageRole::User),
                |el| {
                    el.child(div().text_xs().text_color(theme.muted_foreground).child(t(
                        lang,
                        "前回の応答はアプリ終了で中断されました。もう一度送信してください",
                        "The last reply was interrupted when the app closed. Send again to retry",
                    )))
                },
            )
    }

    /// The rounded composer card shared by both chat surfaces: optional
    /// attachment chips, the text area, then the toolbar.
    pub(super) fn render_composer_card(
        &self,
        id: impl Into<SharedString>,
        density: ChatDensity,
        attachments: Option<AnyElement>,
        input: AnyElement,
        bar: AnyElement,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = cx.theme().clone();
        div()
            .id(gpui::ElementId::Name(id.into()))
            .v_flex()
            .w_full()
            .gap_1()
            .map(|el| match density {
                ChatDensity::Full => el.px_3().pt_2().pb_2().shadow_md(),
                ChatDensity::Compact => el.px_2p5().pt_1p5().pb_1p5().shadow_sm(),
            })
            .rounded(density.composer_radius())
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .when_some(attachments, |el, chips| el.child(chips))
            .child(div().w_full().min_w_0().child(input))
            .child(bar)
    }

    /// Opens the full chat on `session_id` (from the Board) and shows the
    /// tool details of turn `msg_id` in the right pane.
    pub(super) fn open_session_tools_from_board(
        &mut self,
        session_id: &str,
        msg_id: String,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .cloned()
            .or_else(|| {
                self.quest_board_ui
                    .leader_session
                    .as_ref()
                    .filter(|s| s.id == session_id)
                    .cloned()
            })
            .or_else(|| self.storage.get_session(session_id).ok().flatten())
        else {
            return;
        };
        let project_id = session.project_id.clone();
        if self.active_view == MainView::QuestBoard {
            if let Some(qid) = session.quest_id.clone() {
                self.open_quest_session_from_board(
                    &project_id,
                    &qid,
                    Some(session.id.clone()),
                    window,
                    cx,
                );
            } else {
                self.close_quest_board(window, cx);
                self.jump_to_session(Some(project_id), session.id.clone(), window, cx);
            }
        }
        self.open_tools_for_turn(msg_id);
        cx.notify();
    }
}
