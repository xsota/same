//! `same.quest` — the Official Native Extension's UI and orchestration (same-app side).
//!
//! Everything Quest-specific in the GUI lives under this module; the shell (`app.rs`,
//! `global_inbox`, `command_palette`, `nav`, `extensions`) reaches it through the
//! registration table in [`super`] ([`QuestUi`] in `NATIVE_UI_EXTENSIONS`).

pub(in crate::app) mod board;
pub(in crate::app) mod chat_strip;
pub(in crate::app) mod inbox;
pub(in crate::app) mod lifecycle;
pub(in crate::app) mod nav;
pub(in crate::app) mod palette;
pub(in crate::app) mod plan_review;
pub(in crate::app) mod runtime;

use super::{
    DisablePrepared, ExtCommandId, ExtComposer, ExtNavTarget, ExtViewId, ExtViewSegment,
    NativeUiExtension, SessionFinish,
};
use crate::app::command_palette::PaletteEntry;
use crate::app::global_inbox::{InboxItem, InboxSession};
use crate::app::*;
use same_ext_quest::{TurnFinishOutcome, QUEST_EXTENSION_ID};
use std::any::Any;

/// The Quest Board (`MainView::Extension(BOARD_VIEW)`).
pub(in crate::app) const BOARD_VIEW: ExtViewId = ExtViewId {
    extension_id: QUEST_EXTENSION_ID,
    view: "board",
};

/// Background-task results of `same.quest` (`UiAsyncMsg::Extension` payloads).
pub(in crate::app) enum QuestAsyncMsg {
    MemoryConsolidationCompleted {
        quest_id: String,
        quest_title: String,
        project_id: String,
        result: Result<same_agent::ConsolidationOutcome, String>,
    },
    LeaderPermissionTriaged {
        request_id: String,
        result: same_ext_quest::agent::LeaderPermissionTriageResult,
    },
}

impl QuestAsyncMsg {
    pub(in crate::app) fn into_ui_msg(self) -> UiAsyncMsg {
        UiAsyncMsg::Extension(super::ExtAsyncMsg {
            extension_id: QUEST_EXTENSION_ID,
            payload: Box::new(self),
        })
    }
}

impl SameAppView {
    /// Cached fast-path check for whether `same.quest` is currently enabled (UI gating).
    pub(in crate::app) fn is_quest_enabled(&self) -> bool {
        self.is_extension_enabled_cached(QUEST_EXTENSION_ID)
    }

    /// Authoritative SQLite check for whether `same.quest` is enabled for prompt / MCP
    /// dispatch. Fail-Closed: `false` on storage error.
    pub(in crate::app) fn quest_extension_enabled_from_storage(&self) -> bool {
        self.extension_enabled_from_storage(QUEST_EXTENSION_ID)
    }

    /// Whether the Quest Board is the current main view.
    pub(in crate::app) fn on_quest_board(&self) -> bool {
        self.active_view == MainView::Extension(BOARD_VIEW)
    }

    /// Esc on the Board: overlay → floating drawer → task selection → leave the Board.
    fn on_quest_board_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quest_board_ui.dismiss_active_overlay() {
            window.focus(&self.focus_handle, cx);
        } else if self.quest_board_ui.right_pane_open
            && self.quest_board_selected_quest().is_some()
            && self.board_right_pane_layout().1
        {
            // Compact/narrow Board: dismiss the floating Inspector/Leader drawer
            // before clearing selection or leaving the Board.
            self.quest_board_ui.right_pane_open = false;
            window.focus(&self.focus_handle, cx);
        } else if self.quest_board_ui.selected_task_id.take().is_some() {
            window.focus(&self.focus_handle, cx);
        } else {
            self.close_quest_board(window, cx);
        }
    }

    /// Mod+Enter in the Board's Leader chat input sends it.
    fn on_quest_board_send_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let board_focused = self
            .quest_board_ui
            .leader_chat_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        if self.config.submit_key != SubmitKey::ModEnter || !board_focused {
            return false;
        }
        if let Some(qid) = self.quest_board_ui.selected_quest_id.clone() {
            self.send_board_leader_chat(&qid, window, cx);
        }
        true
    }
}

/// The registration-table entry of `same.quest`.
pub(in crate::app) struct QuestUi;

impl NativeUiExtension for QuestUi {
    fn extension_id(&self) -> &'static str {
        QUEST_EXTENSION_ID
    }

    fn view_segments(&self) -> Vec<ExtViewSegment> {
        vec![ExtViewSegment {
            view: BOARD_VIEW,
            icon: IconName::LayoutDashboard,
            label_ja: "ボード",
            label_en: "Board",
            tooltip_ja: "クエストボード",
            tooltip_en: "Quest Board",
        }]
    }

    fn open_view(&self, app: &mut SameAppView, _view: ExtViewId) {
        let qid = app
            .current_session()
            .and_then(|s| s.group_id.clone())
            .or_else(|| app.selected_quest_filter.clone());
        app.open_quest_board(qid, None);
    }

    fn view_breadcrumbs(&self, app: &SameAppView, _view: ExtViewId, lang: Language) -> Vec<String> {
        let mut crumbs = Vec::new();
        if let Some(pid) = app.quest_board_viewing_project_id() {
            if let Some(p) = app.projects.iter().find(|p| p.id == pid) {
                crumbs.push(app.project_label(p));
            }
        }
        crumbs.push(t(lang, "クエストボード", "Quest Board").into());
        if let Some(q) = app.quest_board_selected_quest() {
            crumbs.push(q.title.clone());
        }
        crumbs
    }

    fn view_close_label(&self, _view: ExtViewId, lang: Language) -> &'static str {
        t(
            lang,
            "クエストボードを閉じる (Esc)",
            "Close Quest Board (Esc)",
        )
    }

    fn render_view(
        &self,
        app: &SameAppView,
        _view: ExtViewId,
        cx: &mut Context<SameAppView>,
    ) -> AnyElement {
        app.render_quest_board_view(cx).into_any_element()
    }

    fn close_view(
        &self,
        app: &mut SameAppView,
        _view: ExtViewId,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    ) {
        app.close_quest_board(window, cx);
    }

    fn view_right_pane_open(&self, app: &SameAppView, _view: ExtViewId) -> bool {
        app.quest_board_ui.right_pane_open
    }

    fn toggle_view_right_pane(&self, app: &mut SameAppView, _view: ExtViewId) {
        app.quest_board_ui.right_pane_open = !app.quest_board_ui.right_pane_open;
    }

    fn toggle_view_rail(&self, app: &mut SameAppView, _view: ExtViewId) {
        app.board_rail_user_expanded = Some(!app.board_rail_expanded());
    }

    fn on_view_escape(
        &self,
        app: &mut SameAppView,
        _view: ExtViewId,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    ) {
        app.on_quest_board_escape(window, cx);
    }

    fn on_view_send_prompt(
        &self,
        app: &mut SameAppView,
        _view: ExtViewId,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    ) -> bool {
        app.on_quest_board_send_prompt(window, cx)
    }

    fn composer_can_send(&self, app: &SameAppView, _composer: &ExtComposer) -> bool {
        !app.quest_board_ui.leader_prompt_empty
    }

    fn submit_composer(
        &self,
        app: &mut SameAppView,
        composer: &ExtComposer,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    ) {
        // The Board's Leader chat: an instruction to this Quest's Party Leader
        // (sanitised, and queued while the Leader is busy).
        app.send_board_leader_chat(&composer.target_id, window, cx);
    }

    fn palette_entries(&self, app: &SameAppView, lang: Language) -> Vec<PaletteEntry> {
        app.quest_palette_entries(lang)
    }

    fn run_palette_command(
        &self,
        app: &mut SameAppView,
        command: ExtCommandId,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    ) {
        app.run_quest_palette_command(command, window, cx);
    }

    fn inbox_items(
        &self,
        app: &SameAppView,
        sessions: &HashMap<&str, InboxSession>,
        lang: Language,
    ) -> Vec<InboxItem> {
        app.collect_quest_inbox_items(sessions, lang)
    }

    fn hash_inbox_inputs(
        &self,
        app: &SameAppView,
        state: &mut std::collections::hash_map::DefaultHasher,
    ) {
        app.hash_quest_inbox_inputs(state);
    }

    fn inbox_icon(&self, key: &'static str) -> Icon {
        inbox::QuestInboxKind::icon_for_key(key)
    }

    fn open_inbox_target(
        &self,
        app: &mut SameAppView,
        target: &ExtNavTarget,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    ) -> bool {
        app.open_quest_nav_target(target, window, cx)
    }

    fn on_tool_call_completed(
        &self,
        app: &mut SameAppView,
        session_id: &str,
        title: &str,
        cx: &mut Context<SameAppView>,
    ) -> bool {
        if runtime::is_dynamic_runtime_dispatch_tool(title) {
            app.on_leader_dynamic_runtime_tool_completed(session_id, title, cx);
            true
        } else if runtime::is_quest_live_refresh_tool(title) {
            app.refresh_quest_state_for_session(session_id);
            true
        } else {
            false
        }
    }

    fn on_approval_requested(
        &self,
        app: &mut SameAppView,
        request: &PermissionRequest,
        cx: &mut Context<SameAppView>,
    ) -> bool {
        app.try_handle_quest_member_permission(request, cx)
    }

    fn on_approval_withdrawn(&self, app: &mut SameAppView, request_id: &str) {
        app.quest_ui.triaging_permissions.remove(request_id);
        app.quest_ui.triaging_permission_keys.remove(request_id);
        app.quest_ui.escalated_permission_keys.remove(request_id);
    }

    fn on_session_finished(
        &self,
        app: &mut SameAppView,
        session_id: &str,
        finish: SessionFinish,
        cx: &mut Context<SameAppView>,
    ) {
        let outcome = match finish {
            SessionFinish::Succeeded => TurnFinishOutcome::Succeeded,
            SessionFinish::Cancelled => TurnFinishOutcome::Cancelled,
            SessionFinish::Failed { error } => TurnFinishOutcome::Failed {
                kind: same_agent::classify_provider_error(&error),
                error,
            },
        };
        app.on_quest_runtime_session_finished(session_id, outcome, cx);
        if let Some(qid) = app.session_quest_id(session_id) {
            app.refresh_quest_state_for_quest(&qid);
        }
    }

    fn on_async_msg(
        &self,
        app: &mut SameAppView,
        payload: Box<dyn Any + Send>,
        cx: &mut Context<SameAppView>,
    ) {
        let Ok(msg) = payload.downcast::<QuestAsyncMsg>() else {
            return;
        };
        match *msg {
            QuestAsyncMsg::MemoryConsolidationCompleted {
                quest_id,
                quest_title,
                project_id,
                result,
            } => {
                app.on_quest_memory_consolidation_completed(
                    quest_id,
                    quest_title,
                    project_id,
                    result,
                );
            }
            QuestAsyncMsg::LeaderPermissionTriaged { request_id, result } => {
                if !app.is_quest_enabled() {
                    // Fail-Closed: disabled while the Leader was triaging → decline.
                    let mgr = app.agent_manager.clone();
                    app.rt
                        .spawn(async move { mgr.respond_permission(&request_id, None).await });
                } else {
                    app.on_leader_permission_triaged(request_id, result, cx);
                }
            }
        }
    }

    fn disable_impact(&self, app: &SameAppView) -> (usize, usize) {
        lifecycle::count_active_quest_runs_and_tasks_in_storage(&app.storage)
    }

    fn prepare_disable(
        &self,
        app: &mut SameAppView,
        cx: &mut Context<SameAppView>,
    ) -> Option<DisablePrepared> {
        app.prepare_quest_disable(cx)
    }

    fn after_disable(
        &self,
        app: &mut SameAppView,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    ) {
        app.after_quest_disable(window, cx);
    }

    fn after_enable(&self, app: &mut SameAppView) {
        app.after_quest_enable();
    }
}
