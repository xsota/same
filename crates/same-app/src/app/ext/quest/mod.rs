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

    fn disable_dialog_copy(
        &self,
        lang: Language,
        active_runs: usize,
        active_tasks: usize,
    ) -> super::ExtensionDisableDialogCopy {
        let active_warning = (active_runs > 0).then(|| match lang {
            Language::Ja => format!(
                "現在 {active_runs} 件のクエスト実行（稼働中タスク {active_tasks} 件）が進行中です。無効化するとこれらは安全に一時停止され、稼働中のセッションへキャンセル信号が送信されます。"
            ),
            Language::En => format!(
                "{active_runs} Quest run(s) ({active_tasks} active member task(s)) are currently in progress. Disabling will safely pause them and cancel active sessions."
            ),
        });
        let bullets = vec![
            t(
                lang,
                "• 既存のクエストデータ・会話履歴・セッション・Git worktree は一切削除されません。",
                "• Existing Quest data, conversation history, sessions, and Git worktrees will NOT be deleted.",
            )
            .to_string(),
            t(
                lang,
                "• 無効化中はボード、サイドバーのクエスト一覧、コマンド、インボックスのクエスト項目、Quest ツールが非表示・停止されます。",
                "• While disabled, Quest Board, sidebar Quest rows, Quest commands, inbox Quest items, and Quest tools are hidden/stopped.",
            )
            .to_string(),
            t(
                lang,
                "• いつでも「設定 → 拡張機能」から再有効化し、一時停止された実行を手動で再開できます。",
                "• You can re-enable it anytime from Settings → Extensions and manually resume paused runs.",
            )
            .to_string(),
        ];
        let confirm_label = (active_runs > 0).then(|| {
            t(lang, "一時停止して無効化", "Pause & Disable").to_string()
        });
        super::ExtensionDisableDialogCopy {
            active_warning,
            bullets,
            confirm_label,
        }
    }

    fn on_startup(&self, app: &mut SameAppView) {
        let startup_recovery = same_ext_quest::QuestRuntimeStore::recover_interrupted_runs_detailed(
            app.storage.as_ref(),
        )
        .ok();
        app.apply_startup_recovery_report(startup_recovery);

        let scratch_dir = app.paths.data_dir.join("scratch");
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let abandoned = same_ext_quest::scratch::abandoned_promotion_dirs(&scratch_dir, now_secs);
        if !abandoned.is_empty() {
            std::thread::spawn(move || {
                for dir in abandoned {
                    let _ = std::fs::remove_dir_all(&dir);
                }
            });
        }
    }

    fn on_language_changed(
        &self,
        app: &mut SameAppView,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    ) {
        let lang = app.config.language;
        let set_input =
            |input: &Entity<InputState>, text: &str, window: &mut Window, cx: &mut Context<SameAppView>| {
                input.update(cx, |s, cx| s.set_placeholder(text, window, cx));
            };
        set_input(
            &app.new_quest_title,
            t(lang, "クエスト名", "Quest title"),
            window,
            cx,
        );
        set_input(
            &app.new_quest_goal,
            t(
                lang,
                "ゴール (省略可・プロンプトに付与)",
                "Goal (optional, sent with prompts)",
            ),
            window,
            cx,
        );
        set_input(
            &app.quest_ui.question_answer_input,
            t(
                lang,
                "回答を入力（Enter で送信）…",
                "Type your answer (Enter to send)…",
            ),
            window,
            cx,
        );
        let board = &app.quest_board_ui;
        for (input, text) in [
            (
                &board.question_answer_input,
                t(
                    lang,
                    "回答を入力（Enter で送信）…",
                    "Type your answer (Enter to send)…",
                ),
            ),
            (
                &board.instruction_input,
                t(lang, "追加指示を入力…", "Type additional instruction…"),
            ),
            (
                &board.member_model_input,
                t(lang, "モデル名 (空で既定)", "Model (empty = default)"),
            ),
            (
                &board.clear_summary_input,
                t(
                    lang,
                    "最終完了サマリーを入力・編集…",
                    "Edit final completion summary…",
                ),
            ),
            (
                &board.inherit_title_input,
                t(lang, "新しいクエスト名", "New Quest title"),
            ),
            (
                &board.inherit_request_input,
                t(
                    lang,
                    "今回の目的・初期依頼（任意）",
                    "New goal or initial request (optional)",
                ),
            ),
        ] {
            set_input(input, text, window, cx);
        }
        app.quest_board_ui.leader_chat_input.update(cx, |s, cx| {
            s.set_placeholder(
                t(lang, "Party Leader へメッセージ…", "Message Party Leader…"),
                window,
                cx,
            )
        });
    }

    fn on_render_viewport(&self, app: &mut SameAppView) {
        let board_overlay = app.board_right_pane_layout().1;
        if app.active_sidebar_resize.is_none() && board_overlay && !app.board_pane_was_overlay {
            app.quest_board_ui.right_pane_open = false;
        }
        app.board_pane_was_overlay = board_overlay;
    }

    fn on_project_deleted(&self, app: &mut SameAppView, project_id: &str) {
        app.quest_digests
            .retain(|_, d| d.project_id != project_id);
        if app.quest_board_ui.viewing_project_id.as_deref() == Some(project_id) {
            app.quest_board_ui.viewing_project_id = None;
            app.quest_board_ui.selected_quest_id = None;
            app.quest_board_ui.quests.clear();
        }
    }

    fn on_project_selected(&self, app: &mut SameAppView) {
        app.selected_quest_filter = None;
    }

    fn on_retention_changed(&self, app: &mut SameAppView) {
        if let Some(pid) = app.selected_project_id.clone() {
            app.quests = same_ext_quest::QuestCrud::list_quests(app.storage.as_ref(), &pid)
                .unwrap_or_default();
            if let Some(qf) = app.selected_quest_filter.clone() {
                if !app.quests.iter().any(|q| q.id == qf) {
                    app.selected_quest_filter = None;
                }
            }
        }
        app.refresh_quest_board_state();
        app.refresh_quest_digests();
    }

    fn sidebar_sections(
        &self,
        app: &SameAppView,
        collapsed: bool,
        cx: &mut Context<SameAppView>,
    ) -> Vec<AnyElement> {
        if collapsed {
            let digests = app.project_digests(app.selected_project_id.as_deref());
            app.render_grouped_quest_rows(
                nav::QuestRowSurface::Sidebar,
                &digests,
                app.selected_quest_filter.as_deref(),
                true,
                cx,
            )
        } else {
            vec![app.render_quests_section(cx).into_any_element()]
        }
    }

    fn session_visible(&self, app: &SameAppView, session: &Session) -> bool {
        app.selected_quest_filter
            .as_deref()
            .is_none_or(|qf| session.group_id.as_deref() == Some(qf))
    }

    fn new_session_group_id(&self, app: &SameAppView) -> Option<String> {
        app.selected_quest_filter.clone()
    }

    fn can_delete_session(&self, app: &SameAppView, session_id: &str) -> Result<(), String> {
        if app.quest_ui.promoting_session_ids.contains(session_id) {
            return Err(t(
                app.config.language,
                "クエストへのファイルのコピー中は削除できません。完了後にもう一度お試しください",
                "Cannot delete while its files are being copied to the Quest. Try again when it is done",
            )
            .to_string());
        }
        Ok(())
    }

    fn can_promote_session(&self, _app: &SameAppView, session: &Session) -> bool {
        session.group_id.is_none()
    }

    fn promote_session_action_label(
        &self,
        lang: Language,
    ) -> Option<(&'static str, &'static str)> {
        Some((
            t(lang, "クエスト化", "Create Quest"),
            t(
                lang,
                "このセッションの文脈を引き継いで新しいクエストと Party Leader セッションを作成します",
                "Promote this conversation into a new Quest with a dedicated Party Leader session",
            ),
        ))
    }

    fn on_promote_session(
        &self,
        app: &mut SameAppView,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    ) {
        app.promote_current_session_to_quest(window, cx);
    }

    fn chat_top_banner(
        &self,
        app: &SameAppView,
        session: &Session,
        running: bool,
        cx: &mut Context<SameAppView>,
    ) -> Option<AnyElement> {
        app.render_quest_panel(session, running, cx)
    }

    fn disabled_session_banner(
        &self,
        app: &SameAppView,
        session: &Session,
        cx: &mut Context<SameAppView>,
    ) -> Option<AnyElement> {
        app.render_disabled_quest_session_banner(session, cx)
    }

    fn render_overlays(
        &self,
        app: &SameAppView,
        cx: &mut Context<SameAppView>,
    ) -> Vec<AnyElement> {
        app.render_quest_delete_dialog(cx).into_iter().collect()
    }

    fn has_blocking_overlay(&self, app: &SameAppView) -> bool {
        app.pending_quest_delete.is_some()
    }

    fn dismiss_overlay(&self, app: &mut SameAppView) -> bool {
        app.pending_quest_delete.take().is_some()
    }

    fn dismiss_inline_editors(&self, app: &mut SameAppView) -> bool {
        app.dismiss_quest_inline_editors()
    }

    fn find_session_in_view(&self, app: &SameAppView, session_id: &str) -> Option<Session> {
        app.quest_board_ui
            .leader_session
            .as_ref()
            .filter(|s| s.id == session_id)
            .cloned()
    }

    fn open_session_from_view(
        &self,
        app: &mut SameAppView,
        view: ExtViewId,
        session: &Session,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    ) -> bool {
        if view != BOARD_VIEW {
            return false;
        }
        if let Some(qid) = session.group_id.clone() {
            app.open_quest_session_from_board(
                &session.project_id,
                &qid,
                Some(session.id.clone()),
                window,
                cx,
            );
        } else {
            app.close_quest_board(window, cx);
            app.jump_to_session(
                Some(session.project_id.clone()),
                session.id.clone(),
                window,
                cx,
            );
        }
        true
    }

    fn on_permission_answered(
        &self,
        app: &mut SameAppView,
        request_id: &str,
        request: Option<&PermissionRequest>,
        option_id: Option<&str>,
    ) {
        if let Some(cache_key) = app.quest_ui.escalated_permission_keys.remove(request_id) {
            if let (Some(req), Some(chosen_id)) = (request, option_id) {
                if let Some(opt) = req.options.iter().find(|o| o.id == chosen_id) {
                    if opt.kind == "allow_always" && !opt.name.to_ascii_lowercase().contains("turn")
                    {
                        app.quest_ui.cached_member_permissions.insert(
                            cache_key,
                            chat_strip::QuestPermissionCacheDecision::Approve,
                        );
                    }
                }
            }
        }
    }

    fn restore_archived_group(
        &self,
        storage: &Storage,
        group_id: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<bool> {
        same_ext_quest::QuestStore::restore_quest(storage, group_id, now)?;
        Ok(true)
    }

    fn delete_archived_group(&self, storage: &Storage, group_id: &str) -> anyhow::Result<bool> {
        same_ext_quest::QuestStore::delete_archived_quest(storage, group_id)?;
        Ok(true)
    }

    fn archived_group_label(&self, lang: Language) -> Option<&'static str> {
        Some(t(lang, "クエスト", "Quest"))
    }

    fn retention_archive_groups_enabled(&self, storage: &Storage) -> bool {
        storage
            .is_extension_enabled(QUEST_EXTENSION_ID)
            .unwrap_or(false)
    }
}

pub(in crate::app) fn compose_quest_prompt_extension(
    storage: &Storage,
    session: &Session,
    project: &Project,
    had_prior_messages: bool,
    has_external_session: bool,
    consume_fresh: bool,
) -> super::PromptExtensionResult {
    let quest_enabled = storage.is_extension_enabled(QUEST_EXTENSION_ID).unwrap_or(false);
    let session_quest = if quest_enabled {
        session
            .group_id
            .as_deref()
            .and_then(|gid| {
                same_ext_quest::QuestCrud::get_quest_scoped(storage, gid, &project.id)
                    .ok()
                    .flatten()
            })
    } else {
        None
    };
    let active_leader_quest = session_quest
        .as_ref()
        .filter(|q| q.leader_session_id.as_deref() == Some(session.id.as_str()));
    let is_party_leader = quest_enabled && active_leader_quest.is_some();

    let user_prompt_prefix = if !has_external_session && !had_prior_messages {
        session_quest
            .as_ref()
            .filter(|q| !q.goal.trim().is_empty())
            .map(|quest| format!("[Quest: {}]\nGoal: {}\n\n", quest.title, quest.goal))
    } else {
        None
    };

    let quest_state_snapshot: Option<String> = active_leader_quest.map(|q| {
        let latest_plan =
            same_ext_quest::QuestCrud::get_latest_quest_plan(storage, &q.id, &q.project_id)
                .ok()
                .flatten();
        let questions =
            same_ext_quest::QuestCrud::list_quest_questions(storage, &q.id, &q.project_id)
                .unwrap_or_default();
        same_ext_quest::QuestContextBuilder::build_leader_context(
            q,
            latest_plan.as_ref(),
            &questions,
        )
    });

    let session_prefix = quest_state_snapshot.as_ref().map(|state| {
        if consume_fresh {
            format!("{}\n\n", same_ext_quest::same_party_leader_system_skill_md())
        } else {
            format!(
                "{}\n\n{}\n\n",
                same_ext_quest::same_party_leader_system_skill_md(),
                state
            )
        }
    });

    let resume_snapshot_prefix = if has_external_session && !consume_fresh {
        quest_state_snapshot.map(|state| format!("{state}\n\n"))
    } else {
        None
    };

    let mcp_extension = Some(same_ext_quest::mcp::quest_mcp_context(
        if is_party_leader {
            same_ext_quest::mcp::PARTY_LEADER
        } else {
            same_mcp::NativeMcpRole::StandardSession
        },
        session_quest.as_ref().map(|q| q.id.clone()),
        None,
        None,
        false,
        false,
        quest_enabled,
    ));

    super::PromptExtensionResult {
        user_prompt_prefix,
        session_prefix,
        resume_snapshot_prefix,
        mcp_extension,
        force_native_mcp: quest_enabled && is_party_leader,
    }
}
