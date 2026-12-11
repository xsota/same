//! `same.quest` enable / disable lifecycle (Phase 1 §3.3), called from the generic
//! Settings → Extensions sequence through the registration table hooks.

use crate::app::*;
use same_ext_quest::QuestRuntimeStore;

/// Counts active (`Running` or `Pausing`) Quest runs and in-flight Party Member tasks across all
/// workspaces and projects so the disable confirmation dialog matches the scope of
/// `pause_all_active_quest_runs_for_disable`.
pub(in crate::app) fn count_active_quest_runs_and_tasks_in_storage(
    storage: &Storage,
) -> (usize, usize) {
    storage
        .count_active_quest_runs_and_tasks()
        .unwrap_or((0, 0))
}

impl SameAppView {
    /// Disable steps 1–2: atomically pause all active Quest runs, cancel member / Leader
    /// sessions and clear in-memory Quest queues **before** `enabled = false` is persisted.
    /// `None` aborts the disable.
    pub(in crate::app) fn prepare_quest_disable(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<ext::DisablePrepared> {
        let lang = self.config.language;
        let pause_report = match self.storage.pause_all_active_quest_runs_for_disable() {
            Ok(report) => report,
            Err(err) => {
                self.note(
                    NoteKind::Error,
                    match lang {
                        Language::Ja => format!(
                            "実行中のクエストを一時停止できなかったため無効化を中止しました: {err:#}"
                        ),
                        Language::En => format!(
                            "Aborted disabling Quest because active runs could not be paused: {err:#}"
                        ),
                    },
                );
                return None;
            }
        };

        if !pause_report.session_ids_to_cancel.is_empty() {
            self.cancel_sessions_with_retry(pause_report.session_ids_to_cancel.clone(), cx);
        }

        // Clear in-memory Quest queues BEFORE persisting `enabled = false`.
        self.quest_ui.triaging_permissions.clear();
        self.quest_ui.triaging_permission_keys.clear();
        self.quest_ui.escalated_permission_keys.clear();
        self.quest_ui.cached_member_permissions.clear();
        self.quest_ui.deferred_dispatch_runs.clear();
        self.quest_ui.deferred_retry_scheduled = false;
        self.quest_ui.in_flight_leader_events.clear();
        self.quest_ui.in_flight_member_instructions.clear();
        self.quest_ui.paused_instruction_members.clear();
        self.quest_ui.pending_leader_instructions.clear();
        self.quest_ui.quota_pause_guidance.clear();
        self.quest_ui.startup_recovery_report = None;
        self.quest_ui.pending_confirm = None;
        self.quest_ui.answering_question_id = None;
        self.quest_ui.inbox_open = false;
        self.pending_quest_delete = None;
        self.show_new_quest_form = false;

        let msg = if pause_report.paused_runs_count > 0 {
            match lang {
                Language::Ja => format!(
                    "クエスト拡張を無効化しました（実行中 {} 件を安全に一時停止しました。データや worktree は保持されています）",
                    pause_report.paused_runs_count
                ),
                Language::En => format!(
                    "Quest extension disabled ({} active run(s) safely paused; all data and worktrees are preserved)",
                    pause_report.paused_runs_count
                ),
            }
        } else {
            t(
                lang,
                "クエスト拡張を無効化しました（既存データ・履歴・worktree は保持されています）",
                "Quest extension disabled (existing data, history, and worktrees are preserved)",
            )
            .to_string()
        };

        Some(ext::DisablePrepared { note: msg })
    }

    /// Disable step 4: UI shell fallback after `enabled = false` was persisted.
    pub(in crate::app) fn after_quest_disable(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // UI Shell fallback: leave QuestBoard, dismiss overlays, clear filters and digests.
        self.quest_board_ui.dismiss_active_overlay();
        if self.on_quest_board() {
            self.close_quest_board(window, cx);
        }
        self.selected_quest_filter = None;
        self.quest_digests.clear();
        self.reload_archived_items();
    }

    /// Re-enable: restores digests and notifies about paused runs without auto-resuming.
    pub(in crate::app) fn after_quest_enable(&mut self) {
        let lang = self.config.language;
        self.refresh_quest_digests();
        self.refresh_active_quest_state();
        self.reload_archived_items();

        let paused_count = self
            .storage
            .list_recoverable_runs(None)
            .map(|runs| runs.len())
            .unwrap_or(0);
        if paused_count > 0 {
            self.note(
                    NoteKind::Info,
                    match lang {
                        Language::Ja => format!(
                            "クエスト拡張を有効化しました。一時停止中のクエスト実行が {paused_count} 件あります（自動再開はされません）。"
                        ),
                        Language::En => format!(
                            "Quest extension enabled. {paused_count} paused Quest run(s) are available for manual resume."
                        ),
                    },
                );
        } else {
            self.note(
                NoteKind::Success,
                t(
                    lang,
                    "クエスト拡張を有効化しました",
                    "Quest extension enabled",
                ),
            );
        }
    }

    /// Non-blocking notice banner shown in Chat when `same.quest` is disabled and the
    /// user views a session linked to a Quest (`sessions.quest_id IS NOT NULL`).
    pub(in crate::app) fn render_disabled_quest_session_banner(
        &self,
        session: &same_core::Session,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.is_quest_enabled() || session.group_id.is_none() {
            return None;
        }
        let theme = cx.theme().clone();
        let lang = self.config.language;
        Some(
            div()
                .h_flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_4()
                .py_1p5()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.muted.opacity(0.6))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(t(
                            lang,
                            "このセッションは無効化中の same.quest に紐付いています（Quest ツール・連携は無効ですが通常チャットとして継続できます）",
                            "This session is linked to disabled extension same.quest (Quest tools and orchestration are disabled; normal chat continues)",
                        )),
                )
                .child(
                    Button::new("open-ext-settings-from-banner")
                        .xsmall()
                        .ghost()
                        .label(t(lang, "拡張機能設定", "Extensions"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_settings(SettingsSection::Extensions);
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use same_core::ApprovalMode;
    use same_ext_quest::{PlannedPartyMember, PlannedTask, QuestCrud};

    #[test]
    fn count_active_quest_runs_and_tasks_counts_running_and_pausing_only() {
        let storage = Storage::open_in_memory_with(same_ext_quest::storage_extensions()).unwrap();
        let ws = storage.create_workspace("WS").unwrap();
        let proj = storage
            .create_project(&ws.id, "Proj", "/tmp/p1", "")
            .unwrap();
        let leader = storage
            .create_session(&proj.id, None, "Leader", "claude", None)
            .unwrap();
        let quest = storage
            .create_quest_clarifying(&proj.id, "Q1", "G1", "")
            .unwrap();
        storage
            .set_quest_leader_session(&quest.id, &proj.id, &leader.id)
            .unwrap();

        let members = vec![PlannedPartyMember {
            id: "dev".into(),
            name: "Dev".into(),
            role: "developer".into(),
            description: "Dev".into(),
            provider_id: Some("claude".into()),
            model: None,
            skills: vec![],
            approval_mode: Some(ApprovalMode::Ask),
            constraints: vec![],
        }];
        let tasks = vec![
            PlannedTask {
                id: "pt1".into(),
                title: "Task 1".into(),
                description: "desc".into(),
                assigned_member_id: "dev".into(),
                depends_on: vec![],
                can_run_parallel: false,
                acceptance_criteria: vec![],
            },
            PlannedTask {
                id: "pt2".into(),
                title: "Task 2".into(),
                description: "desc".into(),
                assigned_member_id: "dev".into(),
                depends_on: vec!["pt1".into()],
                can_run_parallel: false,
                acceptance_criteria: vec![],
            },
        ];
        let plan = storage
            .propose_quest_plan(
                &quest.id,
                &proj.id,
                Some(&leader.id),
                "Plan".into(),
                members,
                tasks,
            )
            .unwrap();
        storage
            .approve_quest_plan(&quest.id, &proj.id, &plan.id, plan.revision, None)
            .unwrap();

        let (run, _members, run_tasks) = storage
            .start_quest_run(&quest.id, &proj.id, &plan.id, plan.revision, None, 2, 2)
            .unwrap();
        let member_session = storage
            .create_session(&proj.id, Some(&quest.id), "Dev Session", "claude", None)
            .unwrap();
        storage
            .claim_task_attempt(
                &run.id,
                &run_tasks[0].id,
                &member_session.id,
                None,
                None,
                false,
            )
            .unwrap();

        assert_eq!(
            count_active_quest_runs_and_tasks_in_storage(&storage),
            (1, 1)
        );

        let report = storage.pause_all_active_quest_runs_for_disable().unwrap();
        assert_eq!(report.paused_runs_count, 1);
        assert_eq!(
            count_active_quest_runs_and_tasks_in_storage(&storage),
            (0, 0)
        );
    }

    #[test]
    fn count_active_quest_runs_and_tasks_spans_all_workspaces() {
        let storage = Storage::open_in_memory_with(same_ext_quest::storage_extensions()).unwrap();
        let ws1 = storage.create_workspace("WS-1").unwrap();
        let ws2 = storage.create_workspace("WS-2").unwrap();
        let proj1 = storage
            .create_project(&ws1.id, "Proj-1", "/tmp/ws1-p1", "")
            .unwrap();
        let proj2 = storage
            .create_project(&ws2.id, "Proj-2", "/tmp/ws2-p2", "")
            .unwrap();

        let make_active_run = |proj_id: &str, quest_title: &str| {
            let leader = storage
                .create_session(proj_id, None, "Leader", "claude", None)
                .unwrap();
            let quest = storage
                .create_quest_clarifying(proj_id, quest_title, "Goal", "")
                .unwrap();
            storage
                .set_quest_leader_session(&quest.id, proj_id, &leader.id)
                .unwrap();
            let members = vec![PlannedPartyMember {
                id: "dev".into(),
                name: "Dev".into(),
                role: "developer".into(),
                description: "Dev".into(),
                provider_id: Some("claude".into()),
                model: None,
                skills: vec![],
                approval_mode: Some(ApprovalMode::Ask),
                constraints: vec![],
            }];
            let tasks = vec![PlannedTask {
                id: "pt1".into(),
                title: "Task 1".into(),
                description: "desc".into(),
                assigned_member_id: "dev".into(),
                depends_on: vec![],
                can_run_parallel: false,
                acceptance_criteria: vec![],
            }];
            let plan = storage
                .propose_quest_plan(
                    &quest.id,
                    proj_id,
                    Some(&leader.id),
                    "Plan".into(),
                    members,
                    tasks,
                )
                .unwrap();
            storage
                .approve_quest_plan(&quest.id, proj_id, &plan.id, plan.revision, None)
                .unwrap();
            let (run, _members, run_tasks) = storage
                .start_quest_run(&quest.id, proj_id, &plan.id, plan.revision, None, 2, 2)
                .unwrap();
            let member_session = storage
                .create_session(proj_id, Some(&quest.id), "Dev Session", "claude", None)
                .unwrap();
            storage
                .claim_task_attempt(
                    &run.id,
                    &run_tasks[0].id,
                    &member_session.id,
                    None,
                    None,
                    false,
                )
                .unwrap();
            run
        };

        let _run1 = make_active_run(&proj1.id, "Q-WS1");
        let run2 = make_active_run(&proj2.id, "Q-WS2");
        let (pausing_run2, _) = storage
            .request_pause_quest_run(&run2.id, &proj2.id)
            .unwrap();
        assert_eq!(pausing_run2.status, same_ext_quest::QuestRunStatus::Pausing);

        assert_eq!(
            count_active_quest_runs_and_tasks_in_storage(&storage),
            (2, 2)
        );

        let report = storage.pause_all_active_quest_runs_for_disable().unwrap();
        assert_eq!(report.paused_runs_count, 2);
        assert_eq!(report.interrupted_tasks_count, 2);
        assert_eq!(
            count_active_quest_runs_and_tasks_in_storage(&storage),
            (0, 0)
        );
    }
}
