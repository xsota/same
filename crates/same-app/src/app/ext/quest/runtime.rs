use super::QuestAsyncMsg;
use crate::app::{parallel, LiveDraft, MainView, NoteKind, SameAppView};
use crate::i18n::t;
use chrono::Utc;
use gpui::Context;
use same_agent::PromptRequest;
use same_core::{
    create_worktree, current_branch, current_head_commit, default_worktree_path,
    has_uncommitted_changes, is_git_repo, list_worktrees, paths::simplify_path, repo_root,
    unique_worktree_branch, AgentRun, AgentRunStatus, ApprovalMode, Language, Message, MessageRole,
    SessionWorkdir, WorkdirMode,
};
use same_ext_quest::{agent::consolidate_quest, QuestCrud, QuestRuntimeStore};
use same_ext_quest::{select_dispatchable_tasks, LeaderEventPromptBuilder, TaskContextBuilder};
use same_ext_quest::{
    MemberInstruction, PartyMemberModelOverride, PartyMemberRuntime, QuestCompletionReportInput,
    QuestRun, QuestRunStatus, QuestTaskStatus, StartupRecoveryReport, TaskFailureKind,
    TurnFinishOutcome,
};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use uuid::Uuid;

/// Summary of a Party Member's isolated Git worktree changes for user review prior to merge.
#[derive(Debug, Clone)]
pub(in crate::app) struct MemberWorktreeSummary {
    pub path: PathBuf,
    pub branch: String,
    pub is_dirty: bool,
    pub ahead_commits: usize,
    pub diff_stat: String,
}

/// Returns `true` if a completed MCP tool call mutates Quest/Plan/Task/Party state and
/// should immediately refresh active Quest & Quest Board UI caches.
pub(in crate::app) fn is_quest_live_refresh_tool(title: &str) -> bool {
    title.contains("quest_update_objective")
        || title.contains("quest_propose_plan")
        || title.contains("quest_request_input")
        || title.contains("quest_submit_evaluation")
        || title.contains("task_report_progress")
        || title.contains("task_complete")
        || title.contains("task_report_blocked")
        || title.contains("task_create")
        || title.contains("task_update")
        || title.contains("task_cancel")
        || title.contains("party_send_message")
        || title.contains("party_propose_member")
}

/// Returns `true` if a completed Party Leader MCP tool call can introduce newly dispatchable
/// tasks or queued member instructions that should be re-dispatched in real time.
pub(in crate::app) fn is_dynamic_runtime_dispatch_tool(title: &str) -> bool {
    title.contains("task_create")
        || title.contains("task_update")
        || title.contains("task_cancel")
        || title.contains("party_send_message")
}

/// Formats localized recovery guidance when a provider quota/rate-limit failure pauses a Quest run.
pub(in crate::app) fn format_quota_recovery_guidance(
    lang: Language,
    planned_task_id: &str,
    member_name: &str,
    provider_err: &str,
) -> String {
    let clean_err = same_core::ContextManager::sanitize_text(provider_err.trim());
    let short_err: String = clean_err.chars().take(180).collect();
    match lang {
        Language::Ja => format!(
            "利用枠・レート制限を検知したためクエスト実行を安全に一時停止しました（タスク [{planned_task_id}] / {member_name}）。\n\
             復旧方法: (1) 対象メンバーのプロバイダ・モデルを切り替えて再試行、(2) 別プロバイダの承認済みメンバーへ再割り当て、(3) 利用枠リセット後に再開。\n\
             詳細: {short_err}"
        ),
        Language::En => format!(
            "Quest run was safely paused due to provider quota/rate limits (task [{planned_task_id}] / {member_name}).\n\
             Recovery options: (1) switch this member's provider/model and retry, (2) reassign the task to another approved member on a different provider, or (3) wait for quota reset and resume.\n\
             Details: {short_err}"
        ),
    }
}

/// Inspects a Party Member's isolated Git worktree (dirty status, commits ahead of `base_ref`,
/// and concise `git diff --stat`) for user review before explicit merge confirmation.
pub(in crate::app) fn inspect_member_worktree_summary(
    member: &PartyMemberRuntime,
    base_ref: Option<&str>,
) -> Option<MemberWorktreeSummary> {
    if !member.is_worktree {
        return None;
    }
    let wd = member.workdir_path.as_deref()?;
    let path = PathBuf::from(wd);
    if !path.is_dir() || !is_git_repo(&path) {
        return None;
    }
    let branch = current_branch(&path)
        .or_else(|| member.branch_name.clone())
        .unwrap_or_else(|| "HEAD".to_string());
    let is_dirty = has_uncommitted_changes(&path).unwrap_or(false);

    let (ahead_commits, diff_stat) = if let Some(base) = base_ref.filter(|b| !b.trim().is_empty()) {
        let mut ahead_cmd = Command::new("git");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            ahead_cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let rev_range = format!("{base}..HEAD");
        let ahead = ahead_cmd
            .args(["rev-list", "--count", &rev_range])
            .current_dir(&path)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .parse::<usize>()
                    .ok()
            })
            .unwrap_or(0);
        let mut stat_cmd = Command::new("git");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            stat_cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let diff_range = format!("{base}...HEAD");
        let stat = stat_cmd
            .args(["diff", "--stat", &diff_range])
            .current_dir(&path)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        (ahead, stat)
    } else {
        (0, String::new())
    };

    Some(MemberWorktreeSummary {
        path,
        branch,
        is_dirty,
        ahead_commits,
        diff_stat,
    })
}

impl SameAppView {
    /// Resolves the project scope currently viewed by the user (honoring Quest Board's
    /// independent project selector when in `MainView::Extension(super::BOARD_VIEW)`).
    pub(in crate::app) fn active_quest_scope_project_id(&self) -> Option<String> {
        if self.active_view == MainView::Extension(super::BOARD_VIEW) {
            self.quest_board_ui
                .viewing_project_id
                .clone()
                .or_else(|| self.selected_project_id.clone())
        } else {
            self.selected_project_id.clone()
        }
    }

    /// Applies the startup crash-recovery report returned by `recover_interrupted_runs_detailed()`,
    /// logging details and surfacing a clear localized recovery notice without auto-restarting tasks.
    pub(in crate::app) fn apply_startup_recovery_report(
        &mut self,
        report: Option<StartupRecoveryReport>,
    ) {
        let Some(report) = report else {
            return;
        };
        if report.recovered_runs.is_empty() && report.interrupted_tasks_count == 0 {
            return;
        }
        let run_count = report.recovered_runs.len();
        let task_count = report.interrupted_tasks_count;
        let attempt_count = report.interrupted_attempts_count;
        let planned_ids: Vec<String> = report
            .recovered_runs
            .iter()
            .flat_map(|r| r.interrupted_planned_task_ids.iter().cloned())
            .collect();
        self.logs.push(format!(
            "[quest-runtime] Startup recovery safely paused {run_count} interrupted run(s) ({task_count} task(s), {attempt_count} attempt(s)){}.",
            if planned_ids.is_empty() {
                String::new()
            } else {
                format!(" [{}]", planned_ids.join(", "))
            }
        ));
        if !self.is_quest_enabled() {
            // Silent DB recovery only when `same.quest` is disabled (no toast, banner, or inbox item).
            return;
        }
        let lang = self.config.language;
        let msg = match lang {
            Language::Ja => format!(
                "前回の未完了クエスト実行 {run_count} 件（中断タスク {task_count} 件）を安全に一時停止状態で復元しました。クエスト画面またはクエストボードから確認・再開できます。"
            ),
            Language::En => format!(
                "Safely paused {run_count} interrupted Quest run(s) ({task_count} task(s)) on startup. Review and resume them from the Quest Panel or Quest Board."
            ),
        };
        self.pending_notes.push((NoteKind::Warning, msg));
        self.quest_ui.startup_recovery_report = Some(report);
    }

    pub(in crate::app) fn dismiss_startup_recovery_report(&mut self, cx: &mut Context<Self>) {
        self.quest_ui.startup_recovery_report = None;
        cx.notify();
    }

    #[allow(dead_code)]
    pub(in crate::app) fn list_recoverable_runs_for_active_project(&self) -> Vec<QuestRun> {
        let pid = self.active_quest_scope_project_id();
        self.storage
            .list_recoverable_runs(pid.as_deref())
            .unwrap_or_default()
    }

    /// Explicitly starts execution of an `Approved` Quest from its approved immutable plan.
    pub(in crate::app) fn start_quest_execution(&mut self, quest_id: &str, cx: &mut Context<Self>) {
        let lang = self.config.language;
        let Some(pid) = self.active_quest_scope_project_id() else {
            return;
        };
        let Some(project) = self.projects.iter().find(|p| p.id == pid).cloned() else {
            return;
        };
        let Some(quest) = self.storage.get_quest_scoped(quest_id, &pid).ok().flatten() else {
            return;
        };
        let Some(plan_id) = quest.approved_plan_id.clone() else {
            self.note(
                NoteKind::Warning,
                t(
                    lang,
                    "承認済みの実行計画がありません",
                    "No approved execution plan is attached to this Quest",
                ),
            );
            return;
        };
        let Some(plan) = self
            .storage
            .get_latest_quest_plan(quest_id, &pid)
            .ok()
            .flatten()
            .filter(|p| p.id == plan_id)
        else {
            self.note(
                NoteKind::Warning,
                t(
                    lang,
                    "承認済み計画の検証に失敗しました",
                    "Failed to verify the approved plan revision",
                ),
            );
            return;
        };

        let project_root = Self::quest_root_dir(&project, quest_id);
        let base_commit = if !project.scratch && is_git_repo(&project_root) {
            current_head_commit(&project_root)
        } else {
            None
        };

        match self.storage.start_quest_run(
            quest_id,
            &pid,
            &plan.id,
            plan.revision,
            base_commit,
            3,
            2,
        ) {
            Ok((run, _members, _tasks)) => {
                self.note(
                    NoteKind::Success,
                    format!(
                        "{} (v{})",
                        t(
                            lang,
                            "クエストの実行を開始しました",
                            "Started Quest execution"
                        ),
                        run.plan_revision
                    ),
                );
                self.dispatch_ready_quest_tasks(&run.id, cx);
                self.refresh_active_quest_state();
                cx.notify();
            }
            Err(err) => {
                self.note(NoteKind::Warning, format!("{err:#}"));
                self.refresh_active_quest_state();
                cx.notify();
            }
        }
    }

    /// Requests pausing an active `Running` Quest run. Enters `Pausing` immediately to stop
    /// new task dispatches and cancels any in-flight member turns; `Paused` is finalized once
    /// all member turns confirm termination.
    pub(in crate::app) fn pause_quest_execution(&mut self, run_id: &str, cx: &mut Context<Self>) {
        let lang = self.config.language;
        let Some(pid) = self.active_quest_scope_project_id() else {
            return;
        };
        let standalone_sessions = self.active_standalone_member_sessions_for_run(run_id);
        match self.storage.request_pause_quest_run_with_active_sessions(
            run_id,
            &pid,
            &standalone_sessions,
        ) {
            Ok((run, active_sessions)) => {
                self.cancel_sessions_async(&active_sessions);
                if run.status == QuestRunStatus::Pausing && !active_sessions.is_empty() {
                    self.spawn_pause_cancel_poller(run.id.clone(), pid.clone(), cx);
                }
                let msg = if run.status == QuestRunStatus::Paused {
                    t(lang, "クエストを一時停止しました", "Quest run paused")
                } else {
                    t(
                        lang,
                        "実行中のメンバーセッションの停止を確認しています...",
                        "Pausing Quest run — waiting for active member turns to stop...",
                    )
                };
                self.note(NoteKind::Info, msg);
                self.refresh_active_quest_state();
                cx.notify();
            }
            Err(err) => {
                self.note(NoteKind::Warning, format!("{err:#}"));
                self.refresh_active_quest_state();
                cx.notify();
            }
        }
    }

    /// Explicitly cancels an active/paused/awaiting Quest run (`Running`, `Pausing`, `Paused`,
    /// or `AwaitingCompletion`), cancelling all in-flight member sessions and stopping future
    /// dispatches. Never auto-restarts or destroys worktrees.
    pub(in crate::app) fn cancel_quest_run_execution(
        &mut self,
        run_id: &str,
        reason: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        let Some(pid) = self.active_quest_scope_project_id() else {
            return;
        };
        let mut extra_running_member_sessions =
            self.active_standalone_member_sessions_for_run(run_id);
        for sid in self
            .storage
            .list_party_members(run_id)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|m| m.session_id)
            .filter(|sid| self.is_session_running(sid))
        {
            if !extra_running_member_sessions.contains(&sid) {
                extra_running_member_sessions.push(sid);
            }
        }

        match self.storage.cancel_quest_run(run_id, &pid, reason) {
            Ok((run, mut active_sessions)) => {
                for sid in extra_running_member_sessions {
                    if !active_sessions.contains(&sid) {
                        active_sessions.push(sid);
                    }
                }
                self.quest_ui
                    .deferred_dispatch_runs
                    .retain(|id| id != &run.id);
                self.quest_ui
                    .paused_instruction_members
                    .retain(|(rid, _)| rid != &run.id);
                self.quest_ui.quota_pause_guidance.remove(&run.id);
                if let Some(ref mut report) = self.quest_ui.startup_recovery_report {
                    report.recovered_runs.retain(|r| r.run_id != run.id);
                    if report.recovered_runs.is_empty() {
                        self.quest_ui.startup_recovery_report = None;
                    }
                }
                self.cancel_sessions_async(&active_sessions);
                if !active_sessions.is_empty() {
                    let sids_poll = active_sessions.clone();
                    cx.spawn(async move |this, cx| {
                        for _ in 0..10 {
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(150))
                                .await;
                            let mut any_still_running = false;
                            cx.update(|cx| {
                                let _ = this.update(cx, |this, _cx| {
                                    for sid in &sids_poll {
                                        if this.is_session_running(sid) {
                                            any_still_running = true;
                                            let mgr = this.agent_manager.clone();
                                            let sid_owned = sid.clone();
                                            this.rt.spawn(async move {
                                                let _ = mgr.cancel_session(&sid_owned).await;
                                            });
                                        }
                                    }
                                });
                            });
                            if !any_still_running {
                                break;
                            }
                        }
                    })
                    .detach();
                }

                self.deliver_pending_leader_events(&run.id, cx);
                self.note(
                    NoteKind::Info,
                    t(
                        lang,
                        "クエストの実行を中止しました",
                        "Quest run has been cancelled",
                    ),
                );
                self.refresh_active_quest_state();
                cx.notify();
            }
            Err(err) => {
                self.note(NoteKind::Warning, format!("{err:#}"));
                self.refresh_active_quest_state();
                cx.notify();
            }
        }
    }

    /// Resumes a `Paused` Quest run on its approved plan, carrying over existing workdirs
    /// and member sessions.
    pub(in crate::app) fn resume_quest_execution(&mut self, run_id: &str, cx: &mut Context<Self>) {
        let lang = self.config.language;
        let Some(pid) = self.active_quest_scope_project_id() else {
            return;
        };
        match self.storage.resume_quest_run(run_id, &pid) {
            Ok(run) => {
                self.quest_ui.quota_pause_guidance.remove(&run.id);
                self.quest_ui
                    .paused_instruction_members
                    .retain(|(rid, _)| rid != &run.id);
                if let Some(ref mut report) = self.quest_ui.startup_recovery_report {
                    report.recovered_runs.retain(|r| r.run_id != run.id);
                    if report.recovered_runs.is_empty() {
                        self.quest_ui.startup_recovery_report = None;
                    }
                }
                self.note(
                    NoteKind::Success,
                    t(
                        lang,
                        "クエストの実行を再開しました",
                        "Resumed Quest execution",
                    ),
                );
                self.dispatch_ready_quest_tasks(&run.id, cx);
                self.deliver_pending_member_instructions(&run.id, cx);
                // Also deliver any Leader events still queued (e.g. AllTasksCompleted / RunInterrupted after restart).
                self.deliver_pending_leader_events(&run.id, cx);
                self.refresh_active_quest_state();
                cx.notify();
            }
            Err(err) => {
                self.note(NoteKind::Warning, format!("{err:#}"));
                self.refresh_active_quest_state();
                cx.notify();
            }
        }
    }

    /// Explicitly marks an `AwaitingCompletion` Quest and its latest Run as `Completed`
    /// upon user confirmation, then asynchronously extracts `QuestExtracted` Project Memory
    /// proposals (strictly Pending / Proposed for explicit user approval).
    #[allow(dead_code)]
    pub(in crate::app) fn complete_quest_execution(
        &mut self,
        quest_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.complete_quest_execution_with_report(quest_id, None, true, cx);
    }

    /// Explicitly completes an `AwaitingCompletion` Quest with an optional user-edited
    /// structured [`QuestCompletionReportInput`] and optionally launches async `QuestExtracted`
    /// Project Memory consolidation.
    pub(in crate::app) fn complete_quest_execution_with_report(
        &mut self,
        quest_id: &str,
        final_report: Option<QuestCompletionReportInput>,
        trigger_memory_extraction: bool,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        let Some(pid) = self.active_quest_scope_project_id() else {
            return;
        };
        match self
            .storage
            .complete_quest_run_with_report(quest_id, &pid, final_report)
        {
            Ok(completed_run) => {
                self.quest_ui.quota_pause_guidance.remove(&completed_run.id);
                let mem_enabled = self.is_project_memory_enabled(&pid);
                if trigger_memory_extraction && mem_enabled {
                    let started = self.start_quest_memory_consolidation(
                        pid.clone(),
                        quest_id.to_string(),
                        true,
                        cx,
                    );
                    if started {
                        self.note(
                            NoteKind::Success,
                            t(
                                lang,
                                "クエストを完了しました。プロジェクトメモリー候補をバックグラウンドで抽出しています…",
                                "Quest marked as Completed. Extracting Project Memory proposals in the background…",
                            ),
                        );
                    } else {
                        self.note(
                            NoteKind::Success,
                            t(lang, "クエストを完了しました", "Quest marked as Completed"),
                        );
                    }
                } else {
                    self.note(
                        NoteKind::Success,
                        t(lang, "クエストを完了しました", "Quest marked as Completed"),
                    );
                }
                self.refresh_active_quest_state();
                cx.notify();
            }
            Err(err) => {
                self.note(NoteKind::Warning, format!("{err:#}"));
                self.refresh_active_quest_state();
                cx.notify();
            }
        }
    }

    /// Starts asynchronous `QuestExtracted` Project Memory consolidation for a completed Quest
    /// using `same-agent`'s isolated, read-only, tool-free consolidation runner.
    /// All generated candidates are persisted strictly as `Pending` / `Proposed` for explicit
    /// user approval. Returns `true` if the async job was spawned.
    pub(in crate::app) fn start_quest_memory_consolidation(
        &mut self,
        project_id: String,
        quest_id: String,
        auto_triggered: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let lang = self.config.language;
        if !self.is_project_memory_enabled(&project_id) {
            if !auto_triggered {
                self.note(
                    NoteKind::Warning,
                    t(
                        lang,
                        "このプロジェクトではプロジェクトメモリーが無効になっています。",
                        "Project Memory is disabled for this project.",
                    ),
                );
            }
            return false;
        }
        if self.quest_ui.consolidating_quest_ids.contains(&quest_id) {
            return false;
        }
        let scope = self.project_provider_scope(&project_id);
        let (provider, model) = match self.resolve_consolidation_provider(scope) {
            Ok(pair) => pair,
            Err(msg) => {
                self.logs.push(format!(
                    "[quest-memory] skipped consolidation for quest '{quest_id}': {msg}"
                ));
                if !auto_triggered {
                    self.note(NoteKind::Warning, msg);
                }
                return false;
            }
        };
        let quest_title = self
            .storage
            .get_quest_scoped(&quest_id, &project_id)
            .ok()
            .flatten()
            .map(|q| q.title)
            .unwrap_or_else(|| quest_id.clone());

        self.quest_ui
            .consolidating_quest_ids
            .insert(quest_id.clone());
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        let (exec, project_workdir) = self.exec_pref_for_project(&project_id);

        self.rt.spawn(async move {
            let target = same_agent::exec::resolve_target(exec, &project_workdir).await;
            let result = consolidate_quest(
                storage,
                &provider,
                model.as_deref(),
                &target,
                &project_id,
                &quest_id,
                lang,
            )
            .await
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(
                QuestAsyncMsg::MemoryConsolidationCompleted {
                    quest_id,
                    quest_title,
                    project_id,
                    result,
                }
                .into_ui_msg(),
            );
        });

        if !auto_triggered {
            self.note(
                NoteKind::Info,
                t(
                    lang,
                    "クエストからメモリー候補（承認待ち）を抽出しています…",
                    "Extracting pending Project Memory proposals from Quest…",
                ),
            );
        }
        cx.notify();
        true
    }

    /// Handles completion of asynchronous `QuestExtracted` Project Memory consolidation.
    pub(in crate::app) fn on_quest_memory_consolidation_completed(
        &mut self,
        quest_id: String,
        quest_title: String,
        _project_id: String,
        result: Result<same_agent::ConsolidationOutcome, String>,
    ) {
        let lang = self.config.language;
        self.quest_ui.consolidating_quest_ids.remove(&quest_id);
        match result {
            Ok(outcome) => {
                let (kind, msg) = if outcome.proposals_created > 0 {
                    (
                        NoteKind::Success,
                        match lang {
                            Language::Ja => format!(
                                "クエスト「{quest_title}」から {} 件のメモリー候補を「承認待ち」に追加しました。設定 → メモリーで確認・承認してください。",
                                outcome.proposals_created
                            ),
                            Language::En => format!(
                                "Added {} pending Project Memory proposal(s) from Quest '{quest_title}'. Review and approve in Settings → Memory.",
                                outcome.proposals_created
                            ),
                        },
                    )
                } else {
                    (
                        NoteKind::Info,
                        match lang {
                            Language::Ja => format!(
                                "クエスト「{quest_title}」から新しいメモリー候補は見つかりませんでした。"
                            ),
                            Language::En => format!(
                                "No new Project Memory proposals were extracted from Quest '{quest_title}'."
                            ),
                        },
                    )
                };
                self.pending_notes.push((kind, msg));
                self.refresh_memory_list_preserving_mode();
                self.refresh_active_quest_state();
            }
            Err(err) => {
                self.logs.push(format!(
                    "[quest-memory] consolidation failed for quest '{quest_id}': {err}"
                ));
                self.pending_notes.push((
                    NoteKind::Warning,
                    match lang {
                        Language::Ja => format!(
                            "クエスト「{quest_title}」のメモリー候補抽出に失敗しました: {err}"
                        ),
                        Language::En => format!(
                            "Failed to extract memory proposals from Quest '{quest_title}': {err}"
                        ),
                    },
                ));
            }
        }
    }

    /// Retries a `Failed` (or member-blocked) Quest task within its retry budget,
    /// re-evaluating downstream dependency blockers and dispatching if the run is `Running`.
    /// For tasks that failed due to `QuotaExhausted`, delegates to quota-recovery so the
    /// quota-failed attempt does not consume retry budget and a paused run can resume cleanly.
    pub(in crate::app) fn retry_quest_task_execution(
        &mut self,
        task_id: &str,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        let Some(pid) = self.active_quest_scope_project_id() else {
            return;
        };
        let is_quota_failure = self
            .quest_ui
            .run_tasks
            .iter()
            .chain(self.quest_board_ui.run_tasks.iter())
            .find(|t| t.id == task_id)
            .is_some_and(|t| t.failure_kind == Some(TaskFailureKind::QuotaExhausted));
        if is_quota_failure {
            self.recover_quota_exceeded_task_execution(task_id, None, None, true, cx);
            return;
        }
        match self.storage.retry_failed_task(task_id, &pid) {
            Ok((run, task)) => {
                self.note(
                    NoteKind::Info,
                    format!(
                        "{} [{}]",
                        t(
                            lang,
                            "タスクを再試行キューに戻しました",
                            "Re-queued task for retry"
                        ),
                        task.planned_task_id
                    ),
                );
                if run.status == QuestRunStatus::Running {
                    self.dispatch_ready_quest_tasks(&run.id, cx);
                }
                self.refresh_active_quest_state();
                cx.notify();
            }
            Err(err) => {
                self.note(NoteKind::Warning, format!("{err:#}"));
                self.refresh_active_quest_state();
                cx.notify();
            }
        }
    }

    /// Cancels a single non-terminal Quest task in the active/paused run, stopping its
    /// bound member session if currently running, re-evaluating downstream DAG dependencies,
    /// and notifying the Party Leader.
    pub(in crate::app) fn cancel_quest_task_execution(
        &mut self,
        task_id: &str,
        reason: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        let Some(pid) = self.active_quest_scope_project_id() else {
            return;
        };
        match self
            .storage
            .cancel_runtime_task(task_id, &pid, None, reason)
        {
            Ok((run, task, session_to_cancel)) => {
                let mut waiting_for_stop = false;
                if let Some(sid) = session_to_cancel {
                    if self.is_session_running(&sid) {
                        waiting_for_stop = true;
                    }
                    self.cancel_sessions_with_retry(vec![sid], cx);
                }
                self.note(
                    NoteKind::Info,
                    format!(
                        "{} [{}]",
                        t(lang, "タスクを中止しました", "Cancelled task"),
                        task.planned_task_id
                    ),
                );
                if run.status == QuestRunStatus::Running {
                    if waiting_for_stop {
                        self.enqueue_deferred_dispatch_run(&run.id, cx);
                    } else {
                        self.dispatch_ready_quest_tasks(&run.id, cx);
                    }
                }
                self.deliver_pending_leader_events(&run.id, cx);
                self.refresh_active_quest_state();
                cx.notify();
            }
            Err(err) => {
                self.note(NoteKind::Warning, format!("{err:#}"));
                self.refresh_active_quest_state();
                cx.notify();
            }
        }
    }

    /// Pauses an active `Running` Quest run so a pending `Proposed` plan / member-addition
    /// proposal can be safely approved. If no member turns are currently in flight and the
    /// run pauses immediately, approves the proposed plan in one step.
    pub(in crate::app) fn pause_and_approve_quest_plan(
        &mut self,
        quest_id: &str,
        run_id: &str,
        plan_id: &str,
        expected_revision: i64,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        let Some(pid) = self.active_quest_scope_project_id() else {
            return;
        };
        let standalone_sessions = self.active_standalone_member_sessions_for_run(run_id);
        match self.storage.request_pause_quest_run_with_active_sessions(
            run_id,
            &pid,
            &standalone_sessions,
        ) {
            Ok((run, active_sessions)) => {
                self.cancel_sessions_async(&active_sessions);
                if run.status == QuestRunStatus::Paused {
                    self.approve_active_quest_plan(quest_id, plan_id, expected_revision, cx);
                } else {
                    if run.status == QuestRunStatus::Pausing && !active_sessions.is_empty() {
                        self.spawn_pause_cancel_poller(run.id.clone(), pid, cx);
                    }
                    self.note(
                        NoteKind::Info,
                        match lang {
                            Language::Ja => format!(
                                "実行中のメンバー停止後に計画案 v{expected_revision} を承認できます（一時停止中…）"
                            ),
                            Language::En => format!(
                                "Pausing active member turns — approve proposed plan v{expected_revision} once paused."
                            ),
                        },
                    );
                    self.refresh_active_quest_state();
                    cx.notify();
                }
            }
            Err(err) => {
                self.note(NoteKind::Warning, format!("{err:#}"));
                self.refresh_active_quest_state();
                cx.notify();
            }
        }
    }

    /// Explicitly rejects a pending `Proposed` plan revision (including mid-run new member or
    /// permission change proposals), keeping any existing approved plan and party intact.
    pub(in crate::app) fn reject_quest_plan_proposal(
        &mut self,
        quest_id: &str,
        plan_id: &str,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        let Some(pid) = self.active_quest_scope_project_id() else {
            return;
        };
        match self.storage.reject_quest_plan(quest_id, &pid, plan_id) {
            Ok((_quest, plan)) => {
                self.quest_ui.draft_members_by_plan.remove(plan_id);
                self.note(
                    NoteKind::Info,
                    format!(
                        "{} (v{})",
                        t(
                            lang,
                            "提案された計画 / メンバー変更案を却下しました",
                            "Rejected proposed plan / member change",
                        ),
                        plan.revision
                    ),
                );
                self.refresh_active_quest_state();
                cx.notify();
            }
            Err(err) => {
                self.note(NoteKind::Warning, format!("{err:#}"));
                self.refresh_active_quest_state();
                cx.notify();
            }
        }
    }

    /// Recovers a task that failed with [`TaskFailureKind::QuotaExhausted`], optionally
    /// reassigning it to another already-approved member and/or overriding the target
    /// member's provider/model (strictly preserving approved permissions), and optionally
    /// resuming the run if it was paused on quota exhaustion.
    pub(in crate::app) fn recover_quota_exceeded_task_execution(
        &mut self,
        task_id: &str,
        new_member_id: Option<&str>,
        model_override: Option<PartyMemberModelOverride>,
        resume_run_if_paused: bool,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        let Some(pid) = self.active_quest_scope_project_id() else {
            return;
        };
        if let Some(Some(ref new_provider_id)) =
            model_override.as_ref().and_then(|o| o.provider_id.as_ref())
        {
            let scope = self.project_provider_scope(&pid);
            if !self
                .config
                .provider_for_scope(new_provider_id, scope)
                .is_some_and(|p| p.enabled)
            {
                self.note(
                    NoteKind::Warning,
                    match lang {
                        Language::Ja => format!(
                            "指定されたプロバイダ '{new_provider_id}' は無効または未設定です。"
                        ),
                        Language::En => format!(
                            "Selected provider '{new_provider_id}' is disabled or not configured."
                        ),
                    },
                );
                return;
            }
        }

        match self.storage.recover_quota_exceeded_task(
            task_id,
            &pid,
            None,
            new_member_id,
            model_override,
            resume_run_if_paused,
        ) {
            Ok((run, task, updated_member)) => {
                self.sync_member_session_cache(&updated_member);
                self.quest_ui.quota_pause_guidance.remove(&run.id);
                self.note(
                    NoteKind::Success,
                    match lang {
                        Language::Ja => format!(
                            "利用枠超過タスク [{}] を復旧しました（担当: {}）。",
                            task.planned_task_id, updated_member.name
                        ),
                        Language::En => format!(
                            "Recovered quota-exceeded task [{}] (assigned to {}).",
                            task.planned_task_id, updated_member.name
                        ),
                    },
                );
                if run.status == QuestRunStatus::Running {
                    self.dispatch_ready_quest_tasks(&run.id, cx);
                    self.deliver_pending_member_instructions(&run.id, cx);
                }
                self.deliver_pending_leader_events(&run.id, cx);
                self.refresh_active_quest_state();
                cx.notify();
            }
            Err(err) => {
                self.note(NoteKind::Warning, format!("{err:#}"));
                self.refresh_active_quest_state();
                cx.notify();
            }
        }
    }

    /// Overrides the provider and/or model of an existing approved [`PartyMemberRuntime`]
    /// without altering its approved role, skills, constraints, or permission mode.
    pub(in crate::app) fn override_quest_member_model(
        &mut self,
        run_id: &str,
        member_id: &str,
        provider_id: Option<Option<String>>,
        model: Option<Option<String>>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        let Some(pid) = self.active_quest_scope_project_id() else {
            return;
        };
        if let Some(Some(ref new_provider_id)) = provider_id {
            let trimmed = new_provider_id.trim();
            let scope = self.project_provider_scope(&pid);
            if !trimmed.is_empty()
                && !self
                    .config
                    .provider_for_scope(trimmed, scope)
                    .is_some_and(|p| p.enabled)
            {
                self.note(
                    NoteKind::Warning,
                    match lang {
                        Language::Ja => {
                            format!("プロバイダ '{trimmed}' は無効または未設定です。")
                        }
                        Language::En => {
                            format!("Provider '{trimmed}' is disabled or not configured.")
                        }
                    },
                );
                return;
            }
        }

        match self.storage.override_party_member_model(
            run_id,
            member_id,
            &pid,
            PartyMemberModelOverride { provider_id, model },
        ) {
            Ok(updated) => {
                self.sync_member_session_cache(&updated);
                let is_running = updated
                    .session_id
                    .as_deref()
                    .is_some_and(|sid| self.is_session_running(sid));
                let prov_str = updated.provider_id.as_deref().unwrap_or("default");
                let model_str = updated.model.as_deref().unwrap_or("default");
                let msg = if is_running {
                    match lang {
                        Language::Ja => format!(
                            "{} のモデル設定を {prov_str} / {model_str} に更新しました（次回ターン・再試行から反映されます）。",
                            updated.name
                        ),
                        Language::En => format!(
                            "Updated {} to {prov_str} / {model_str} (applies on the next turn or retry).",
                            updated.name
                        ),
                    }
                } else {
                    match lang {
                        Language::Ja => format!(
                            "{} のモデル設定を {prov_str} / {model_str} に変更しました（権限は維持）。",
                            updated.name
                        ),
                        Language::En => format!(
                            "Switched {} to {prov_str} / {model_str} (permissions preserved).",
                            updated.name
                        ),
                    }
                };
                self.note(NoteKind::Success, msg);
                self.refresh_active_quest_state();
                cx.notify();
            }
            Err(err) => {
                self.note(NoteKind::Warning, format!("{err:#}"));
                self.refresh_active_quest_state();
                cx.notify();
            }
        }
    }

    /// Queues an additional user instruction for an approved Party Member during a run
    /// (also recording a `LeaderEventKind::AdditionalInstruction` event so the Leader stays
    /// aligned) and immediately dispatches it if the run is `Running` and the member is idle.
    pub(in crate::app) fn send_additional_instruction_to_member(
        &mut self,
        run_id: &str,
        member_id: &str,
        task_id: Option<&str>,
        content: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let lang = self.config.language;
        let Some(pid) = self.active_quest_scope_project_id() else {
            return false;
        };
        let trimmed = content.trim();
        if trimmed.is_empty() {
            self.note(
                NoteKind::Warning,
                t(
                    lang,
                    "追加指示の内容を入力してください。",
                    "Please enter an instruction message.",
                ),
            );
            return false;
        }
        match self
            .storage
            .enqueue_member_instruction(run_id, member_id, &pid, None, task_id, trimmed)
        {
            Ok(inst) => {
                self.quest_ui
                    .paused_instruction_members
                    .remove(&(run_id.to_string(), inst.party_member_id.clone()));
                let run_running = self
                    .storage
                    .get_quest_run(run_id)
                    .ok()
                    .flatten()
                    .is_some_and(|r| r.status == QuestRunStatus::Running);
                if run_running {
                    self.deliver_pending_member_instructions(run_id, cx);
                    self.deliver_pending_leader_events(run_id, cx);
                    self.note(
                        NoteKind::Success,
                        t(
                            lang,
                            "メンバーへの追加指示を登録しました（待機中なら即時送信、実行中ならターン完了後に自動反映されます）。",
                            "Queued additional instruction for the member (dispatched immediately if idle, or automatically after their current turn).",
                        ),
                    );
                } else {
                    self.note(
                        NoteKind::Info,
                        t(
                            lang,
                            "メンバーへの追加指示をキューに保存しました。実行再開時に反映されます。",
                            "Saved additional instruction to queue; it will be delivered when execution resumes.",
                        ),
                    );
                }
                self.refresh_active_quest_state();
                cx.notify();
                true
            }
            Err(err) => {
                self.note(NoteKind::Warning, format!("{err:#}"));
                self.refresh_active_quest_state();
                cx.notify();
                false
            }
        }
    }

    /// Sends an additional user instruction directly to the Quest's Party Leader.
    /// If the Leader is currently busy, durably queues the instruction in memory for automatic
    /// non-overlapping delivery as soon as the Leader's current turn finishes.
    pub(in crate::app) fn send_additional_instruction_to_leader(
        &mut self,
        quest_id: &str,
        content: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let lang = self.config.language;
        let Some(pid) = self.active_quest_scope_project_id() else {
            return false;
        };
        let clean = same_core::ContextManager::sanitize_text(content.trim());
        if clean.is_empty() {
            self.note(
                NoteKind::Warning,
                t(
                    lang,
                    "Party Leader への指示内容を入力してください。",
                    "Please enter an instruction for the Party Leader.",
                ),
            );
            return false;
        }
        let Some(quest) = self.storage.get_quest_scoped(quest_id, &pid).ok().flatten() else {
            self.note(
                NoteKind::Warning,
                t(
                    lang,
                    "対象のクエストが見つかりません。",
                    "Target Quest not found.",
                ),
            );
            return false;
        };
        let Some(leader_sid) = quest.leader_session_id.clone() else {
            self.note(
                NoteKind::Warning,
                t(
                    lang,
                    "このクエストには Party Leader セッションが割り当てられていません。",
                    "No Party Leader session is assigned to this Quest.",
                ),
            );
            return false;
        };

        if self.is_session_running(&leader_sid)
            || self
                .quest_ui
                .in_flight_leader_events
                .contains_key(&leader_sid)
        {
            self.quest_ui
                .pending_leader_instructions
                .entry(leader_sid)
                .or_default()
                .push(clean);
            self.note(
                NoteKind::Info,
                t(
                    lang,
                    "Party Leader は実行中のため追加指示をキューに追加しました。現在のターン終了後に自動送信されます。",
                    "Party Leader is busy; queued your additional instruction for automatic delivery after the current turn.",
                ),
            );
            cx.notify();
            return true;
        }

        if self.dispatch_leader_user_instruction(&quest, &clean, cx) {
            self.note(
                NoteKind::Success,
                t(
                    lang,
                    "Party Leader へ追加指示を送信しました。",
                    "Sent additional instruction to Party Leader.",
                ),
            );
            self.refresh_active_quest_state();
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Requests explicit user confirmation to merge a Party Member's isolated Git worktree
    /// branch into the project's main checkout, reusing SAME's safe worktree confirmation flow.
    /// Never auto-merges without explicit user confirmation.
    pub(in crate::app) fn request_merge_member_worktree(
        &mut self,
        run_id: &str,
        member_id: &str,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        let Some(pid) = self.active_quest_scope_project_id() else {
            return;
        };
        let Some(project) = self.projects.iter().find(|p| p.id == pid).cloned() else {
            return;
        };
        let members = self.storage.list_party_members(run_id).unwrap_or_default();
        let Some(member) = members
            .into_iter()
            .find(|m| m.id == member_id || m.planned_member_id == member_id)
        else {
            self.note(
                NoteKind::Warning,
                t(
                    lang,
                    "対象メンバーが見つかりません。",
                    "Target party member not found.",
                ),
            );
            return;
        };
        if !member.is_worktree {
            self.note(
                NoteKind::Warning,
                t(
                    lang,
                    "このメンバーは独立した Worktree を使用していません。",
                    "This member is not using an isolated Git worktree.",
                ),
            );
            return;
        }
        if member
            .session_id
            .as_deref()
            .is_some_and(|sid| self.is_session_running(sid))
        {
            self.note(
                NoteKind::Warning,
                t(
                    lang,
                    "メンバーが実行中のため Worktree をマージできません。完了または一時停止を待ってください。",
                    "Cannot merge worktree while the member is still running. Wait for completion or pause first.",
                ),
            );
            return;
        }
        let Some(wd) = member.workdir_path.as_deref() else {
            return;
        };
        let src_dir = PathBuf::from(wd);
        if !src_dir.is_dir() || !is_git_repo(&src_dir) {
            self.note(
                NoteKind::Warning,
                t(
                    lang,
                    "メンバーの Worktree ディレクトリが見つかりません。",
                    "Member worktree directory does not exist.",
                ),
            );
            return;
        }

        let actual_src_branch = current_branch(&src_dir)
            .or_else(|| member.branch_name.clone())
            .unwrap_or_default();
        if actual_src_branch.is_empty() {
            self.note(
                NoteKind::Warning,
                t(
                    lang,
                    "Worktree のブランチ名を特定できないためマージできません。",
                    "Cannot determine source worktree branch name for merge.",
                ),
            );
            return;
        }

        let base_ref = self
            .storage
            .get_quest_run(run_id)
            .ok()
            .flatten()
            .and_then(|r| r.base_commit);
        if let Some(summary) = inspect_member_worktree_summary(&member, base_ref.as_deref()) {
            if !summary.diff_stat.is_empty() {
                self.logs.push(format!(
                    "[quest-runtime] Worktree merge preview '{}' ({} | {} commit(s) ahead):\n{}",
                    summary.path.display(),
                    summary.branch,
                    summary.ahead_commits,
                    summary.diff_stat
                ));
            }
            if summary.is_dirty && summary.ahead_commits == 0 {
                self.note(
                    NoteKind::Warning,
                    match lang {
                        Language::Ja => format!(
                            "Worktree ({}) に未コミットの変更のみがあり、マージ可能なコミットがありません。先にメンバーセッションまたは Worktree でコミットしてください。",
                            summary.branch
                        ),
                        Language::En => format!(
                            "Worktree ({}) has only uncommitted changes and no commits to merge yet. Commit changes in the worktree first.",
                            summary.branch
                        ),
                    },
                );
                return;
            }
            if summary.is_dirty {
                self.note(
                    NoteKind::Warning,
                    match lang {
                        Language::Ja => format!(
                            "注意: Worktree ({}) に未コミットの変更があります。コミット済みの {} 件のみがマージ対象になります。",
                            summary.branch, summary.ahead_commits
                        ),
                        Language::En => format!(
                            "Note: Worktree ({}) has uncommitted changes. Only its {} committed change(s) will be merged.",
                            summary.branch, summary.ahead_commits
                        ),
                    },
                );
            }
        }

        let project_path = PathBuf::from(&project.workdir);
        let main_wt = list_worktrees(&project_path)
            .ok()
            .and_then(|wts| wts.into_iter().find(|w| w.is_main));
        let target_dir = main_wt
            .as_ref()
            .map(|w| w.path.clone())
            .unwrap_or(project_path);
        let target_branch = main_wt
            .and_then(|w| w.branch)
            .or_else(|| current_branch(&target_dir))
            .unwrap_or_else(|| "HEAD".to_string());

        self.pending_worktree_confirm = Some(parallel::PendingWorktreeConfirm::Merge {
            source_dir: src_dir,
            branch: actual_src_branch,
            target_dir,
            target_branch,
        });
        cx.notify();
    }

    /// Reveals a Party Member's worktree directory in the OS file manager for inspection.
    pub(in crate::app) fn open_member_worktree_in_file_manager(
        &mut self,
        member: &PartyMemberRuntime,
    ) {
        let lang = self.config.language;
        let Some(wd) = member.workdir_path.as_deref() else {
            return;
        };
        let path = Path::new(wd);
        if !path.is_dir() {
            self.note(
                NoteKind::Warning,
                t(
                    lang,
                    "作業ディレクトリが見つかりません。",
                    "Working directory does not exist.",
                ),
            );
            return;
        }
        crate::workspace_fs::reveal_in_file_manager(path, true);
    }

    /// Invoked in real time when a Party Leader completes a dynamic runtime MCP tool call
    /// (`task_create`, `task_update`, `task_cancel`, `party_send_message`), immediately
    /// dispatching newly ready tasks and pending member instructions without waiting for the
    /// Leader's turn to finish.
    pub(in crate::app) fn on_leader_dynamic_runtime_tool_completed(
        &mut self,
        session_id: &str,
        tool_title: &str,
        cx: &mut Context<Self>,
    ) {
        let Ok(Some((quest_id, project_id))) = self.storage.get_quest_by_leader_session(session_id)
        else {
            return;
        };
        let Ok(Some(run)) = self.storage.get_latest_quest_run(&quest_id, &project_id) else {
            return;
        };
        self.logs.push(format!(
            "[quest-runtime] Leader dynamic tool '{tool_title}' completed for run '{}'; triggering live re-dispatch.",
            run.id
        ));
        // If the Leader cancelled an in-flight task via MCP (`task_cancel`), its bound provider
        // session may still be running even though SQLite already marked the attempt cancelled.
        // Stop any orphaned member sessions and wait for them to exit before reusing slots.
        let orphaned_sessions = self.cancel_orphaned_member_sessions_for_run(&run.id, cx);
        if run.status == QuestRunStatus::Running {
            if !orphaned_sessions.is_empty() {
                self.enqueue_deferred_dispatch_run(&run.id, cx);
            } else {
                self.dispatch_ready_quest_tasks(&run.id, cx);
                self.deliver_pending_member_instructions(&run.id, cx);
            }
        }
        self.refresh_active_quest_state();
    }

    /// Evaluates the DAG scheduler for `run_id` and dispatches all eligible `Ready` tasks
    /// up to concurrency and parallelism constraints. Also injects any pending durable
    /// [`MemberInstruction`]s into the dispatched task prompt.
    pub(in crate::app) fn dispatch_ready_quest_tasks(
        &mut self,
        run_id: &str,
        cx: &mut Context<Self>,
    ) {
        let quest_enabled = self.quest_extension_enabled_from_storage();
        if !self.is_quest_enabled() || !quest_enabled {
            return;
        }
        let Some(run) = self.storage.get_quest_run(run_id).ok().flatten() else {
            return;
        };
        if run.status != QuestRunStatus::Running {
            return;
        }
        let Some(quest) = self.storage.get_quest(&run.quest_id).ok().flatten() else {
            return;
        };
        let Some(project) = self
            .projects
            .iter()
            .find(|p| p.id == quest.project_id)
            .cloned()
        else {
            return;
        };
        let tasks = self.storage.list_quest_tasks(&run.id).unwrap_or_default();
        let members = self.storage.list_party_members(&run.id).unwrap_or_default();
        // Do not claim new task slots while a recently cancelled member session in this run
        // is still shutting down.
        let orphaned_sessions = self.cancel_orphaned_member_sessions_for_run(&run.id, cx);
        if !orphaned_sessions.is_empty() {
            self.enqueue_deferred_dispatch_run(&run.id, cx);
            return;
        }
        let to_dispatch = select_dispatchable_tasks(&run, &tasks);
        if to_dispatch.is_empty() {
            return;
        }

        // "No project" Quests share their own scratch folder between all
        // members (no worktrees: the scratch folder may sit inside some
        // unrelated repository).
        let project_dir = Self::quest_root_dir(&project, &quest.id);
        let git_available = !project.scratch && is_git_repo(&project_dir);
        let git_repo_root = if git_available {
            repo_root(&project_dir)
        } else {
            None
        };

        for task_id in to_dispatch {
            let Some(task) = tasks.iter().find(|t| t.id == task_id) else {
                continue;
            };
            let Some(member) = members
                .iter()
                .find(|m| m.id == task.assigned_party_member_id)
            else {
                continue;
            };

            let quest_scope = self.project_provider_scope(&project.id);
            let provider = match self.resolve_member_provider(member, quest_scope) {
                Ok(p) => p,
                Err(msg) => {
                    let _ = self.storage.record_task_setup_error(&task.id, &msg);
                    self.logs.push(format!("[quest-runtime] {msg}"));
                    self.note(NoteKind::Warning, msg);
                    continue;
                }
            };
            let base_mode = member
                .approval_mode
                .unwrap_or(self.config.default_approval_mode);

            // Reuse existing member session on resume, or create a dedicated member session.
            let session_id = match member.session_id.as_deref() {
                Some(sid)
                    if self
                        .storage
                        .list_sessions(&project.id)
                        .ok()
                        .is_some_and(|ls| ls.iter().any(|s| s.id == sid)) =>
                {
                    sid.to_string()
                }
                _ => {
                    let title = format!("[{}] {}", member.role, member.name);
                    match self.storage.create_session(
                        &project.id,
                        Some(&quest.id),
                        &title,
                        &provider.id,
                        member.model.as_deref(),
                    ) {
                        Ok(mut sess) => {
                            let _ = self
                                .storage
                                .set_session_approval_mode(&sess.id, Some(base_mode));
                            sess.approval_mode = Some(base_mode);
                            let sid = sess.id.clone();
                            if self.selected_project_id.as_deref() == Some(project.id.as_str()) {
                                self.sessions.insert(0, sess);
                            }
                            sid
                        }
                        Err(err) => {
                            self.logs.push(format!(
                                "[quest-runtime] failed to create session for member '{}': {err:#}",
                                member.name
                            ));
                            continue;
                        }
                    }
                }
            };

            let mode = base_mode;
            let is_plan_mode = mode == ApprovalMode::Plan;

            // If the target member session is already running (e.g. an interactive user turn,
            // follow-up instruction turn, or a just-finished turn whose AgentManager guard is
            // still dropping), defer this task BEFORE claiming or touching live_drafts/active_runs
            // and schedule a follow-up retry so it is never stranded.
            if self.is_session_running(&session_id) {
                self.enqueue_deferred_dispatch_run(&run.id, cx);
                continue;
            }

            // Resolve workdir:
            // - Reuse existing member workdir if already assigned (e.g. after pause/resume).
            // - For writable members in a Git repo, isolate into a dedicated worktree so
            //   parallel writers do not collide (and never auto-delete worktrees on finish).
            // - For Plan-mode members or non-Git projects, use the project directory.
            let can_reuse_existing = member
                .workdir_path
                .as_ref()
                .is_some_and(|p| Path::new(p.as_str()).is_dir())
                && (is_plan_mode || git_repo_root.is_none() || member.is_worktree);
            let (workdir_path, branch_name, is_wt) = if can_reuse_existing {
                (
                    member.workdir_path.clone().unwrap(),
                    member.branch_name.clone(),
                    member.is_worktree,
                )
            } else if !is_plan_mode {
                if let Some(ref repo) = git_repo_root {
                    let safe_member_slug = sanitize_git_branch_segment(
                        &member.planned_member_id,
                        &member.id[..member.id.len().min(8)],
                    );
                    let base_slug = format!(
                        "quest-{}-{}",
                        &run.id[..run.id.len().min(6)],
                        safe_member_slug
                    );
                    let slug = unique_worktree_branch(repo, &base_slug);
                    let start_point = run.base_commit.clone().or_else(|| current_branch(repo));
                    let wt_path = default_worktree_path(repo, &slug);
                    match create_worktree(repo, &wt_path, &slug, start_point.as_deref()) {
                        Ok(info) => {
                            // Preserve the project's relative subdirectory inside the new worktree.
                            // Canonicalize both paths first so symlinks or non-canonical prefixes
                            // never cause a silent fallback to the worktree root.
                            let canon_project = std::fs::canonicalize(&project_dir)
                                .unwrap_or_else(|_| project_dir.clone());
                            let canon_repo =
                                std::fs::canonicalize(repo).unwrap_or_else(|_| repo.clone());
                            let Ok(rel) = canon_project.strip_prefix(&canon_repo) else {
                                let msg = format!(
                                    "プロジェクトディレクトリ ({}) とリポジトリルート ({}) の相対パスを解決できないためタスク [{}] を開始できません",
                                    project_dir.display(),
                                    repo.display(),
                                    task.planned_task_id
                                );
                                let _ = self.storage.record_task_setup_error(&task.id, &msg);
                                self.logs.push(format!("[quest-runtime] {msg}"));
                                self.note(NoteKind::Warning, msg);
                                continue;
                            };
                            let effective_path = if rel.as_os_str().is_empty() {
                                info.path.clone()
                            } else {
                                info.path.join(rel)
                            };
                            if !effective_path.is_dir() {
                                let msg = format!(
                                    "worktree 内にプロジェクトディレクトリ ({}) が存在しないためタスク [{}] を開始できません",
                                    effective_path.display(),
                                    task.planned_task_id
                                );
                                let _ = self.storage.record_task_setup_error(&task.id, &msg);
                                self.logs.push(format!(
                                    "[quest-runtime] mapped project subdirectory '{}' does not exist in worktree '{}' (base commit {:?}), deferring task '{}'",
                                    effective_path.display(),
                                    info.path.display(),
                                    start_point,
                                    task.planned_task_id
                                ));
                                self.note(NoteKind::Warning, msg);
                                continue;
                            }
                            let norm = simplify_path(&effective_path.to_string_lossy());
                            let sw = SessionWorkdir {
                                session_id: session_id.clone(),
                                mode: WorkdirMode::Isolated,
                                path: norm.clone(),
                                base_branch: start_point,
                                branch_name: info.branch.clone(),
                                is_worktree: true,
                                created_at: Utc::now(),
                            };
                            let _ = self.storage.upsert_session_workdir(&sw);
                            self.session_workdirs.insert(session_id.clone(), sw);
                            (norm, info.branch, true)
                        }
                        Err(err) => {
                            // Never silently fall back to the shared checkout when Git isolation
                            // fails; preserve user uncommitted changes and leave the task Ready.
                            let msg = format!(
                                "worktree 作成に失敗したためタスク [{}] を保留しました: {err}",
                                task.planned_task_id
                            );
                            let _ = self.storage.record_task_setup_error(&task.id, &msg);
                            self.logs.push(format!(
                                "[quest-runtime] worktree isolation failed for '{}', deferring task '{}': {err:#}",
                                member.name, task.planned_task_id
                            ));
                            self.note(NoteKind::Warning, msg);
                            continue;
                        }
                    }
                } else if project.scratch {
                    // "No project": the Quest's own folder, recorded so the
                    // member keeps it even if the Quest is later deleted.
                    let norm = simplify_path(&project_dir.to_string_lossy());
                    let sw = SessionWorkdir {
                        session_id: session_id.clone(),
                        mode: WorkdirMode::Shared,
                        path: norm.clone(),
                        base_branch: None,
                        branch_name: None,
                        is_worktree: false,
                        created_at: Utc::now(),
                    };
                    let _ = self.storage.upsert_session_workdir(&sw);
                    self.session_workdirs.insert(session_id.clone(), sw);
                    (norm, None, false)
                } else {
                    // Non-Git project: run directly in the project directory without worktrees.
                    (simplify_path(&project.workdir), None, false)
                }
            } else {
                let norm = simplify_path(&project_dir.to_string_lossy());
                let sw = SessionWorkdir {
                    session_id: session_id.clone(),
                    mode: WorkdirMode::Shared,
                    path: norm.clone(),
                    base_branch: current_branch(&project_dir),
                    branch_name: current_branch(&project_dir),
                    is_worktree: false,
                    created_at: Utc::now(),
                };
                let _ = self.storage.upsert_session_workdir(&sw);
                self.session_workdirs.insert(session_id.clone(), sw);
                (norm, current_branch(&project_dir), false)
            };

            if !Path::new(&workdir_path).is_dir() {
                let msg = format!(
                    "作業ディレクトリ ({}) が存在しないためタスク [{}] を開始できません",
                    workdir_path, task.planned_task_id
                );
                let _ = self.storage.record_task_setup_error(&task.id, &msg);
                self.logs.push(format!(
                    "[quest-runtime] working directory '{}' does not exist for member '{}', skipping task '{}'",
                    workdir_path, member.name, task.planned_task_id
                ));
                self.note(NoteKind::Warning, msg);
                continue;
            }

            // Exclusively claim the task attempt in SQLite before spawning the agent turn.
            let (claimed_task, attempt, claimed_member) = match self.storage.claim_task_attempt(
                &run.id,
                &task.id,
                &session_id,
                Some(workdir_path.clone()),
                branch_name.clone(),
                is_wt,
            ) {
                Ok(res) => res,
                Err(err) => {
                    self.logs.push(format!(
                        "[quest-runtime] claim_task_attempt skipped for '{}': {err:#}",
                        task.planned_task_id
                    ));
                    continue;
                }
            };

            let prereq_tasks: Vec<_> = tasks
                .iter()
                .filter(|t| claimed_task.depends_on.contains(&t.planned_task_id))
                .cloned()
                .collect();
            let mut prompt = TaskContextBuilder::build_member_task_prompt(
                &quest,
                &run,
                &claimed_member,
                &claimed_task,
                &attempt,
                &prereq_tasks,
                &members,
                is_plan_mode,
            );

            // Inject any queued additional mid-run instructions for this member / task.
            let pending_instructions: Vec<MemberInstruction> = self
                .storage
                .list_pending_member_instructions(&run.id, &claimed_member.id)
                .unwrap_or_default()
                .into_iter()
                .filter(|inst| {
                    inst.task_id.is_none()
                        || inst.task_id.as_deref() == Some(claimed_task.id.as_str())
                })
                .collect();
            let pending_inst_ids: Vec<String> =
                pending_instructions.iter().map(|i| i.id.clone()).collect();
            if !pending_instructions.is_empty() {
                let extra =
                    TaskContextBuilder::format_additional_instructions(&pending_instructions);
                prompt.push_str("\n\n");
                prompt.push_str(&extra);
            }

            let user_msg = Message {
                id: Uuid::new_v4().to_string(),
                session_id: session_id.clone(),
                role: MessageRole::User,
                content: format!(
                    "[Quest Task: {}] {}",
                    claimed_task.planned_task_id, claimed_task.title
                ),
                thinking: None,
                tool_calls: Vec::new(),
                provider_id: Some(provider.id.clone()),
                model: claimed_member.model.clone(),
                created_at: Utc::now(),
            };

            let (exec, exec_key) = self.quest_exec_pref_for_project(&project.workdir);
            let explicit_skill_pairs = self.resolve_member_explicit_skills(member, &project.id);
            let run_record_id = Uuid::new_v4().to_string();
            let agent_run = AgentRun {
                id: run_record_id.clone(),
                session_id: session_id.clone(),
                provider_session_id: None,
                provider_id: provider.id.clone(),
                model: claimed_member.model.clone(),
                status: AgentRunStatus::Running,
                started_at: Utc::now(),
                finished_at: None,
                error: None,
            };
            self.active_runs.insert(
                session_id.clone(),
                parallel::ActiveRunInfo {
                    run_id: run_record_id.clone(),
                    provider_session_id: None,
                    exec_mode_key: exec_key.to_string(),
                    workdir: workdir_path.clone(),
                    slash_command: None,
                    withheld_context: false,
                },
            );
            let mut draft = LiveDraft::new();
            draft.exec_context = self.exec_label();
            self.live_drafts.insert(session_id.clone(), draft);

            let proj_mem_enabled = self.is_project_memory_enabled(&project.id);
            let global_mem_enabled = self
                .config
                .memory
                .is_global_enabled_for_project(&project.id);

            let effort = self.prompt_effort(
                &provider,
                self.project_model_target(&project.id).as_deref(),
                claimed_member.model.as_deref(),
                Some(&session_id),
                None,
            );
            let start_res = self.agent_manager.try_start_prompt(PromptRequest {
                session_id: session_id.clone(),
                external_session_id: None,
                provider,
                model: claimed_member.model.clone(),
                effort,
                cwd: PathBuf::from(&workdir_path),
                prompt,
                attachments: Vec::new(),
                exec,
                mode,
                fallback_handoff_prompt: None,
                codex_command: None,
                skill_delivery: None,
                skill_sync: Some(same_agent::PromptSkillSync {
                    synchronizer: self.skills_ui.synchronizer.clone(),
                    project_id: Some(project.id.clone()),
                    resolution: same_core::skills::resolve_skills(
                        Some(project.id.as_str()),
                        &self.skills_ui.skills,
                        &self.skills_ui.assignments,
                        &self.skills_ui.external_skills,
                    ),
                    explicit_skills: explicit_skill_pairs,
                }),
                mcp_context: Some(same_agent::PromptMcpContext {
                    extension: Some(same_ext_quest::mcp::quest_mcp_context(
                        same_ext_quest::mcp::PARTY_MEMBER,
                        Some(quest.id.clone()),
                        Some(claimed_task.id.clone()),
                        Some(attempt.id.clone()),
                        false,
                        false,
                        quest_enabled,
                    )),
                    storage: self.storage.clone(),
                    db_path: self.paths.db_file.clone(),
                    workspace_id: Some(project.workspace_id.clone()),
                    project_id: Some(project.id.clone()),
                    native_mcp_enabled: true,
                    allow_project_memory: proj_mem_enabled,
                    allow_personal_memory_read: global_mem_enabled,
                }),
            });

            match start_res {
                Ok(()) => {
                    // Only persist message, AgentRun, and in-flight instructions after admission succeeds.
                    let _ = self.storage.append_message(&user_msg);
                    let _ = self.storage.insert_agent_run(&agent_run);
                    self.quest_ui
                        .paused_instruction_members
                        .remove(&(run.id.clone(), member.id.clone()));
                    if !pending_inst_ids.is_empty() {
                        self.quest_ui.in_flight_member_instructions.insert(
                            session_id.clone(),
                            (run.id.clone(), pending_inst_ids, false),
                        );
                    }
                    if self.selected_session_id.as_deref() == Some(session_id.as_str()) {
                        self.messages.push(user_msg);
                        cx.notify();
                    }
                }
                Err(err) => {
                    self.live_drafts.remove(&session_id);
                    self.active_runs.remove(&session_id);
                    let err_str = format!("{err:#}");
                    let lower = err_str.to_lowercase();
                    if is_transient_admission_error(&lower) {
                        // Temporary admission limit: release attempt back to Ready and schedule
                        // an asynchronous retry independent of UI project selection.
                        let _ = self
                            .storage
                            .release_claimed_attempt_as_ready(&claimed_task.id, &attempt.id);
                        self.enqueue_deferred_dispatch_run(&run.id, cx);
                        break;
                    } else {
                        let kind = same_agent::classify_provider_error(&err_str);
                        if kind == TaskFailureKind::QuotaExhausted {
                            self.handle_member_quota_exceeded(
                                &claimed_task.id,
                                &claimed_task.planned_task_id,
                                &claimed_member.name,
                                &project.id,
                                &session_id,
                                &err_str,
                                cx,
                            );
                            break;
                        } else {
                            let _ = self.storage.finalize_task_turn(
                                &claimed_task.id,
                                &attempt.id,
                                TurnFinishOutcome::Failed {
                                    kind,
                                    error: err_str,
                                },
                            );
                            self.deliver_pending_leader_events(&run.id, cx);
                        }
                    }
                }
            }
        }
    }

    /// Delivers queued [`MemberInstruction`]s to idle Party Members who already have an active
    /// member session and have no `Ready` or in-flight task waiting to absorb the instruction.
    /// Never overlaps turns and strictly preserves each member's approved permission mode.
    pub(in crate::app) fn deliver_pending_member_instructions(
        &mut self,
        run_id: &str,
        cx: &mut Context<Self>,
    ) {
        let quest_enabled = self.quest_extension_enabled_from_storage();
        if !self.is_quest_enabled() || !quest_enabled {
            return;
        }
        let Some(run) = self.storage.get_quest_run(run_id).ok().flatten() else {
            return;
        };
        if run.status != QuestRunStatus::Running {
            return;
        }
        let pending_all = self
            .storage
            .list_run_member_instructions(&run.id, false)
            .unwrap_or_default();
        if pending_all.is_empty() {
            return;
        }
        let Some(quest) = self.storage.get_quest(&run.quest_id).ok().flatten() else {
            return;
        };
        let Some(project) = self
            .projects
            .iter()
            .find(|p| p.id == quest.project_id)
            .cloned()
        else {
            return;
        };
        let members = self.storage.list_party_members(&run.id).unwrap_or_default();
        let tasks = self.storage.list_quest_tasks(&run.id).unwrap_or_default();

        let mut by_member: BTreeMap<String, Vec<MemberInstruction>> = BTreeMap::new();
        for inst in pending_all {
            // Preserve task scope: if an instruction targets a task that has not started yet
            // (Pending/Ready/Interrupted), keep it queued so `dispatch_ready_quest_tasks` injects
            // it directly into that task's prompt rather than delivering & acknowledging it early.
            if let Some(ref tid) = inst.task_id {
                let target_waiting_for_dispatch = tasks.iter().any(|t| {
                    t.id == *tid
                        && matches!(
                            t.status,
                            QuestTaskStatus::Pending
                                | QuestTaskStatus::Ready
                                | QuestTaskStatus::Interrupted
                        )
                });
                if target_waiting_for_dispatch {
                    continue;
                }
            }
            by_member
                .entry(inst.party_member_id.clone())
                .or_default()
                .push(inst);
        }

        for (member_id, instructions) in by_member {
            if self
                .quest_ui
                .paused_instruction_members
                .contains(&(run.id.clone(), member_id.clone()))
            {
                continue;
            }
            let Some(member) = members.iter().find(|m| m.id == member_id) else {
                continue;
            };
            // If this member has an in-flight or Ready task, let task dispatch/completion handle it.
            let has_active_or_ready_task = tasks.iter().any(|t| {
                t.assigned_party_member_id == member.id
                    && (t.active_attempt_id.is_some()
                        || t.status.is_in_flight()
                        || (t.status == QuestTaskStatus::Ready && t.attempt_count <= t.max_retries))
            });
            if has_active_or_ready_task {
                continue;
            }
            // Only send direct follow-up turns once the member already has a bound session & workdir;
            // otherwise keep queued until their first task claims a session/worktree.
            let (Some(session_id), Some(workdir_path)) =
                (member.session_id.clone(), member.workdir_path.clone())
            else {
                continue;
            };
            if project.scratch && Path::new(&workdir_path).starts_with(&project.workdir) {
                Self::ensure_dir(Path::new(&workdir_path));
            }
            if !Path::new(&workdir_path).is_dir() {
                continue;
            }
            if self
                .quest_ui
                .in_flight_member_instructions
                .contains_key(&session_id)
            {
                continue;
            }
            if self.is_session_running(&session_id) {
                self.enqueue_deferred_dispatch_run(&run.id, cx);
                continue;
            }

            let quest_scope = self.project_provider_scope(&project.id);
            let provider = match self.resolve_member_provider(member, quest_scope) {
                Ok(p) => p,
                Err(msg) => {
                    self.logs.push(format!(
                        "[quest-runtime] cannot deliver instruction to '{}': {msg}",
                        member.name
                    ));
                    continue;
                }
            };
            let mode = member
                .approval_mode
                .unwrap_or(self.config.default_approval_mode);

            let scoped_task_labels: Vec<String> = instructions
                .iter()
                .filter_map(|i| i.task_id.as_deref())
                .filter_map(|tid| tasks.iter().find(|t| t.id == tid))
                .map(|t| {
                    format!(
                        "[{}] {}",
                        t.planned_task_id,
                        same_core::ContextManager::sanitize_text(&t.title)
                    )
                })
                .collect();
            let scope_header = if scoped_task_labels.is_empty() {
                String::new()
            } else {
                format!("\nTarget Task(s): {}", scoped_task_labels.join(", "))
            };
            let inst_block = TaskContextBuilder::format_additional_instructions(&instructions);
            let mut prompt = format!(
                "[Quest: {} | Run: {} | Member: {} ({})]\nWorkdir: {}{}\n\n{}\n\
                 Please process these additional instructions strictly within your approved scope and permissions. \
                 Do not push, merge, or perform destructive actions outside the approved plan.",
                same_core::ContextManager::sanitize_text(&quest.title),
                run.id,
                same_core::ContextManager::sanitize_text(&member.name),
                same_core::ContextManager::sanitize_text(&member.role),
                workdir_path,
                scope_header,
                inst_block
            );
            if mode == ApprovalMode::Plan {
                prompt.push_str("\nYou are operating in Plan mode.");
            }

            let (exec, exec_key) = self.quest_exec_pref_for_project(&project.workdir);
            let norm_workdir = simplify_path(&workdir_path);
            let external_session_id = self
                .storage
                .get_active_provider_session(&session_id, &provider.id, exec_key, &norm_workdir)
                .ok()
                .flatten()
                .map(|ps| ps.external_session_id);
            let fallback_handoff = external_session_id.as_ref().map(|_| prompt.clone());

            let user_msg = Message {
                id: Uuid::new_v4().to_string(),
                session_id: session_id.clone(),
                role: MessageRole::User,
                content: format!(
                    "[Additional Instruction: {} message(s)] {}",
                    instructions.len(),
                    instructions
                        .last()
                        .map(|i| i.content.as_str())
                        .unwrap_or("")
                ),
                thinking: None,
                tool_calls: Vec::new(),
                provider_id: Some(provider.id.clone()),
                model: member.model.clone(),
                created_at: Utc::now(),
            };

            let run_record_id = Uuid::new_v4().to_string();
            let agent_run = AgentRun {
                id: run_record_id.clone(),
                session_id: session_id.clone(),
                provider_session_id: None,
                provider_id: provider.id.clone(),
                model: member.model.clone(),
                status: AgentRunStatus::Running,
                started_at: Utc::now(),
                finished_at: None,
                error: None,
            };
            self.active_runs.insert(
                session_id.clone(),
                parallel::ActiveRunInfo {
                    run_id: run_record_id.clone(),
                    provider_session_id: None,
                    exec_mode_key: exec_key.to_string(),
                    workdir: norm_workdir,
                    slash_command: None,
                    withheld_context: false,
                },
            );
            let mut draft = LiveDraft::new();
            draft.exec_context = self.exec_label();
            self.live_drafts.insert(session_id.clone(), draft);

            let proj_mem_enabled = self.is_project_memory_enabled(&project.id);
            let global_mem_enabled = self
                .config
                .memory
                .is_global_enabled_for_project(&project.id);
            let explicit_skill_pairs = self.resolve_member_explicit_skills(member, &project.id);

            let effort = self.prompt_effort(
                &provider,
                self.project_model_target(&project.id).as_deref(),
                member.model.as_deref(),
                Some(&session_id),
                None,
            );
            let start_res = self.agent_manager.try_start_prompt(PromptRequest {
                session_id: session_id.clone(),
                external_session_id,
                provider,
                model: member.model.clone(),
                effort,
                cwd: PathBuf::from(&workdir_path),
                prompt,
                attachments: Vec::new(),
                exec,
                mode,
                fallback_handoff_prompt: fallback_handoff,
                codex_command: None,
                skill_delivery: None,
                skill_sync: Some(same_agent::PromptSkillSync {
                    synchronizer: self.skills_ui.synchronizer.clone(),
                    project_id: Some(project.id.clone()),
                    resolution: same_core::skills::resolve_skills(
                        Some(project.id.as_str()),
                        &self.skills_ui.skills,
                        &self.skills_ui.assignments,
                        &self.skills_ui.external_skills,
                    ),
                    explicit_skills: explicit_skill_pairs,
                }),
                mcp_context: Some(same_agent::PromptMcpContext {
                    extension: Some(same_ext_quest::mcp::quest_mcp_context(
                        same_ext_quest::mcp::PARTY_MEMBER,
                        Some(quest.id.clone()),
                        None,
                        None,
                        false,
                        false,
                        quest_enabled,
                    )),
                    storage: self.storage.clone(),
                    db_path: self.paths.db_file.clone(),
                    workspace_id: Some(project.workspace_id.clone()),
                    project_id: Some(project.id.clone()),
                    native_mcp_enabled: true,
                    allow_project_memory: proj_mem_enabled,
                    allow_personal_memory_read: global_mem_enabled,
                }),
            });

            match start_res {
                Ok(()) => {
                    let _ = self.storage.append_message(&user_msg);
                    let _ = self.storage.insert_agent_run(&agent_run);
                    let ids: Vec<String> = instructions.into_iter().map(|i| i.id).collect();
                    self.quest_ui
                        .in_flight_member_instructions
                        .insert(session_id.clone(), (run.id.clone(), ids, true));
                    if self.selected_session_id.as_deref() == Some(session_id.as_str()) {
                        self.messages.push(user_msg);
                        cx.notify();
                    }
                }
                Err(err) => {
                    self.live_drafts.remove(&session_id);
                    self.active_runs.remove(&session_id);
                    let err_str = format!("{err:#}");
                    if is_transient_admission_error(&err_str.to_lowercase()) {
                        self.enqueue_deferred_dispatch_run(&run.id, cx);
                        break;
                    } else {
                        self.logs.push(format!(
                            "[quest-runtime] failed to deliver member instructions to '{}': {err_str}",
                            member.name
                        ));
                    }
                }
            }
        }
    }

    /// Called by `handle_event` whenever any session finishes (`SessionCompleted`, `SessionFailed`,
    /// or `SessionCancelled`).
    /// - Marks in-flight member instructions delivered ONLY on `Succeeded`.
    /// - If `session_id` belongs to an active Party Member attempt:
    ///   - On `QuotaExhausted`, safely pauses the run via `record_quota_exceeded` + recovery guidance.
    ///   - Otherwise finalizes the task turn, dispatches ready tasks & pending instructions,
    ///     and delivers queued events to the Party Leader.
    /// - If `session_id` is a Party Leader session, acknowledges delivered events on `Succeeded`,
    ///   drains any queued user Leader instructions or pending runtime events, and dispatches
    ///   any newly ready tasks / member instructions.
    pub(in crate::app) fn on_quest_runtime_session_finished(
        &mut self,
        session_id: &str,
        outcome: TurnFinishOutcome,
        cx: &mut Context<Self>,
    ) {
        if !self.is_quest_enabled() {
            return;
        }
        let succeeded = matches!(outcome, TurnFinishOutcome::Succeeded);
        self.quest_ui
            .triaging_permissions
            .retain(|_, req| req.session_id != session_id);
        self.quest_ui
            .triaging_permission_keys
            .retain(|_, (_, sid, _, _)| sid != session_id);
        self.quest_ui
            .escalated_permission_keys
            .retain(|_, (_, sid, _, _)| sid != session_id);
        let in_flight_inst = self
            .quest_ui
            .in_flight_member_instructions
            .remove(session_id);
        if let Some((_, ref inst_ids, _)) = in_flight_inst {
            if succeeded {
                let _ = self.storage.mark_member_instructions_delivered(inst_ids);
            }
        }

        // 1. Party Member attempt completion path
        if let Ok(Some((task, attempt))) = self.storage.get_active_attempt_for_session(session_id) {
            if let TurnFinishOutcome::Failed {
                kind: TaskFailureKind::QuotaExhausted,
                ref error,
            } = outcome
            {
                let project_id = self
                    .storage
                    .get_quest(&task.quest_id)
                    .ok()
                    .flatten()
                    .map(|q| q.project_id);
                let member_name = self
                    .storage
                    .list_party_members(&task.run_id)
                    .unwrap_or_default()
                    .into_iter()
                    .find(|m| m.id == task.assigned_party_member_id)
                    .map(|m| m.name)
                    .unwrap_or_else(|| "Member".to_string());
                if let Some(pid) = project_id {
                    if self.handle_member_quota_exceeded(
                        &task.id,
                        &task.planned_task_id,
                        &member_name,
                        &pid,
                        session_id,
                        error,
                        cx,
                    ) {
                        self.retry_deferred_quest_dispatches(cx);
                        return;
                    }
                    // If `record_quota_exceeded` could not handle the task (e.g. member already
                    // reported `Blocked` before the provider errored), fall through to
                    // `finalize_task_turn` so the active attempt is never stranded.
                }
            }

            match self
                .storage
                .finalize_task_turn(&task.id, &attempt.id, outcome)
            {
                Ok((run, _updated_task)) => {
                    if run.status == QuestRunStatus::Running {
                        self.dispatch_ready_quest_tasks(&run.id, cx);
                        self.deliver_pending_member_instructions(&run.id, cx);
                    }
                    self.deliver_pending_leader_events(&run.id, cx);
                    self.refresh_active_quest_state();
                }
                Err(err) => {
                    self.logs.push(format!(
                        "[quest-runtime] finalize_task_turn error for session '{session_id}': {err:#}"
                    ));
                }
            }
            self.retry_deferred_quest_dispatches(cx);
            return;
        }

        // 1b. Standalone follow-up instruction turn for a Party Member
        if let Some((run_id, _, true)) = in_flight_inst {
            if let TurnFinishOutcome::Failed {
                kind: TaskFailureKind::QuotaExhausted,
                ref error,
            } = outcome
            {
                let lang = self.config.language;
                let msg = format_quota_recovery_guidance(lang, "instruction", session_id, error);
                self.quest_ui
                    .quota_pause_guidance
                    .insert(run_id.clone(), msg.clone());
                self.note(NoteKind::Warning, msg);
                self.refresh_quota_after_turn(session_id);
            } else if let Ok(Some(run)) = self.storage.get_quest_run(&run_id) {
                if !succeeded {
                    if let Some(member_id) = self
                        .storage
                        .list_party_members(&run.id)
                        .unwrap_or_default()
                        .into_iter()
                        .find(|m| m.session_id.as_deref() == Some(session_id))
                        .map(|m| m.id)
                    {
                        self.quest_ui
                            .paused_instruction_members
                            .insert((run.id.clone(), member_id));
                    }
                    let lang = self.config.language;
                    let note_msg = match outcome {
                        TurnFinishOutcome::Cancelled => t(
                            lang,
                            "メンバーへの追加指示ターンを停止しました。未配信の指示は保留されます（再送信・再開時に配信）。",
                            "Stopped member instruction turn. Undelivered instructions remain pending until retried or resumed.",
                        )
                        .to_string(),
                        TurnFinishOutcome::Failed { ref error, .. } => match lang {
                            Language::Ja => format!(
                                "メンバーへの追加指示の配信に失敗しました（自動再送せず保留します）: {}",
                                same_core::ContextManager::sanitize_text(error.trim())
                            ),
                            Language::En => format!(
                                "Member instruction delivery failed (kept pending without automatic resend): {}",
                                same_core::ContextManager::sanitize_text(error.trim())
                            ),
                        },
                        TurnFinishOutcome::Succeeded => String::new(),
                    };
                    if !note_msg.is_empty() {
                        self.logs.push(format!("[quest-runtime] {note_msg}"));
                        self.note(NoteKind::Warning, note_msg);
                    }
                }
                if run.status == QuestRunStatus::Pausing {
                    if let Ok(Some(quest)) = self.storage.get_quest(&run.quest_id) {
                        let remaining = self.active_standalone_member_sessions_for_run(&run.id);
                        let _ = self.storage.request_pause_quest_run_with_active_sessions(
                            &run.id,
                            &quest.project_id,
                            &remaining,
                        );
                    }
                } else if run.status == QuestRunStatus::Running && succeeded {
                    self.dispatch_ready_quest_tasks(&run.id, cx);
                    self.deliver_pending_member_instructions(&run.id, cx);
                }
                self.deliver_pending_leader_events(&run.id, cx);
                self.refresh_active_quest_state();
            }
            self.retry_deferred_quest_dispatches(cx);
            return;
        }

        // 2. Party Leader turn completion path: acknowledge delivered events ONLY on Succeeded,
        //    and resolve Quest from SQLite so project switches never orphan pending events.
        let was_event_delivery = self.quest_ui.in_flight_leader_events.remove(session_id);
        let should_drain_leader_queue = match was_event_delivery {
            Some(in_flight_ids) => {
                if succeeded {
                    let _ = self.storage.mark_leader_events_delivered(&in_flight_ids);
                    true
                } else {
                    false
                }
            }
            None => true,
        };
        if let Ok(Some((quest_id, project_id))) =
            self.storage.get_quest_by_leader_session(session_id)
        {
            if let TurnFinishOutcome::Failed {
                kind: TaskFailureKind::QuotaExhausted,
                ref error,
            } = outcome
            {
                let lang = self.config.language;
                let clean_err = same_core::ContextManager::sanitize_text(error.trim());
                self.logs.push(format!(
                    "[quest-runtime] Party Leader hit provider quota for quest '{quest_id}': {clean_err}"
                ));
                self.note(
                    NoteKind::Warning,
                    match lang {
                        Language::Ja => format!(
                            "Party Leader が利用枠・レート制限に達しました。モデル/プロバイダの切り替えまたは Leader 交代を検討してください: {clean_err}"
                        ),
                        Language::En => format!(
                            "Party Leader reached provider quota/rate limits. Consider switching the Leader's model/provider or performing a Leader handover: {clean_err}"
                        ),
                    },
                );
                self.refresh_quota_after_turn(session_id);
            }

            if let Ok(Some(run)) = self.storage.get_latest_quest_run(&quest_id, &project_id) {
                if run.status == QuestRunStatus::Running {
                    self.dispatch_ready_quest_tasks(&run.id, cx);
                    self.deliver_pending_member_instructions(&run.id, cx);
                }
                // Drain queued user additional instructions for the Leader before runtime events
                // (or fall through to runtime events if none queued).
                let delivered_user_inst = succeeded
                    && self.drain_next_pending_leader_instruction(&quest_id, session_id, cx);
                if !delivered_user_inst && should_drain_leader_queue {
                    self.deliver_pending_leader_events(&run.id, cx);
                }
                self.refresh_active_quest_state();
            } else if succeeded {
                let _ = self.drain_next_pending_leader_instruction(&quest_id, session_id, cx);
            }
        }

        // 3. Any session finishing frees a global concurrency slot: retry all deferred runs
        //    across all projects (independent of the currently selected UI project).
        self.retry_deferred_quest_dispatches(cx);
    }

    /// Handles a Party Member `QuotaExhausted` error by recording the quota failure,
    /// safely pausing the Quest run, cancelling any sibling in-flight member turns,
    /// persisting recovery guidance, and notifying both the user and the Party Leader.
    #[allow(clippy::too_many_arguments)]
    fn handle_member_quota_exceeded(
        &mut self,
        task_id: &str,
        planned_task_id: &str,
        member_name: &str,
        project_id: &str,
        session_id: &str,
        error: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let lang = self.config.language;
        let guidance = format_quota_recovery_guidance(lang, planned_task_id, member_name, error);
        match self
            .storage
            .record_quota_exceeded(task_id, project_id, error, true)
        {
            Ok((run, _failed_task, mut sessions_to_cancel)) => {
                for sid in self.active_standalone_member_sessions_for_run(&run.id) {
                    if !sessions_to_cancel.contains(&sid) {
                        sessions_to_cancel.push(sid);
                    }
                }
                self.cancel_sessions_async(&sessions_to_cancel);
                if run.status == QuestRunStatus::Pausing && !sessions_to_cancel.is_empty() {
                    self.spawn_pause_cancel_poller(run.id.clone(), project_id.to_string(), cx);
                } else if !sessions_to_cancel.is_empty() {
                    self.cancel_sessions_with_retry(sessions_to_cancel, cx);
                }
                self.quest_ui
                    .quota_pause_guidance
                    .insert(run.id.clone(), guidance.clone());
                self.logs.push(format!(
                    "[quest-runtime] QuotaExceeded on task [{planned_task_id}] ({member_name}) -> run '{}' transitioned to '{}': {}",
                    run.id,
                    run.status.as_str(),
                    same_core::ContextManager::sanitize_text(error.trim())
                ));
                self.note(NoteKind::Warning, guidance.clone());
                self.push_background_alert(
                    session_id,
                    NoteKind::Warning,
                    t(
                        lang,
                        "利用枠超過によりクエストを一時停止しました",
                        "Quest paused due to provider quota limit",
                    )
                    .to_string(),
                );
                self.refresh_quota_after_turn(session_id);
                self.deliver_pending_leader_events(&run.id, cx);
                self.refresh_active_quest_state();
                true
            }
            Err(err) => {
                self.logs.push(format!(
                    "[quest-runtime] record_quota_exceeded fallback error for task '{task_id}': {err:#}"
                ));
                self.note(NoteKind::Warning, guidance);
                false
            }
        }
    }

    /// Handles a Party Member `PermissionRequest` before escalating it to the human user:
    /// 1. If the member is approved for `FullAccess` (and not ReadOnly), auto-approves
    ///    immediately so the member can work freely like a normal FullAccess session.
    /// 2. Otherwise, routes the request to the Quest's Party Leader for lightweight first-line
    ///    triage (`same_ext_quest::agent::triage_member_permission`), escalating to the user only when
    ///    human judgment is genuinely needed.
    ///
    /// Returns `true` if handled/triaged here (caller should NOT immediately prompt the user).
    pub(in crate::app) fn try_handle_quest_member_permission(
        &mut self,
        request: &same_core::PermissionRequest,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_quest_enabled() {
            return false;
        }
        if request.requires_user_confirmation {
            return false;
        }
        let sid = &request.session_id;
        // Identify whether this session belongs to a Party Member in a Quest run.
        // Scope cached permission decisions to the active `attempt.id` or to the
        // specific standalone follow-up instruction batch so separate turns/retries re-triage.
        let (run_id, quest_id, active_turn_scope, active_task_title) =
            if let Ok(Some((task, attempt))) = self.storage.get_active_attempt_for_session(sid) {
                (
                    task.run_id,
                    task.quest_id,
                    Some(format!("attempt:{}", attempt.id)),
                    Some(task.title),
                )
            } else if let Some((inst_run_id, inst_ids, true)) =
                self.quest_ui.in_flight_member_instructions.get(sid)
            {
                let Ok(Some(run)) = self.storage.get_quest_run(inst_run_id) else {
                    return false;
                };
                let scope = (!inst_ids.is_empty()).then(|| format!("inst:{}", inst_ids.join(",")));
                (run.id, run.quest_id, scope, None)
            } else {
                return false;
            };

        let Ok(Some(quest)) = self.storage.get_quest(&quest_id) else {
            return false;
        };
        let members = self.storage.list_party_members(&run_id).unwrap_or_default();
        let Some(member) = members
            .iter()
            .find(|m| m.session_id.as_deref() == Some(sid.as_str()))
            .cloned()
        else {
            return false;
        };

        // Plan-mode members require direct human confirmation for any surfaced permission
        // request; never let AI triage auto-approve them.
        let session_is_plan = self
            .storage
            .get_session(sid)
            .ok()
            .flatten()
            .and_then(|s| s.approval_mode)
            == Some(ApprovalMode::Plan);
        let member_is_plan = member
            .approval_mode
            .unwrap_or(self.config.default_approval_mode)
            == ApprovalMode::Plan
            || session_is_plan;
        if member_is_plan {
            return false;
        }

        let detail = if request.description.trim().is_empty() {
            request
                .tool_call_id
                .as_ref()
                .and_then(|tid| {
                    self.live_drafts
                        .get(sid)
                        .and_then(|d| d.tool_calls.iter().find(|tc| &tc.id == tid))
                        .and_then(|tc| tc.input.clone())
                })
                .unwrap_or_default()
        } else {
            request.description.clone()
        };

        let cache_key = active_turn_scope.as_ref().and_then(|turn_scope| {
            super::chat_strip::quest_permission_signature(
                &request.title,
                &detail,
                request.diff.as_deref(),
            )
            .map(|sig| (run_id.clone(), sid.clone(), Some(turn_scope.clone()), sig))
        });

        if let Some(ref key) = cache_key {
            if let Some(&cached) = self.quest_ui.cached_member_permissions.get(key) {
                let allow = cached == super::chat_strip::QuestPermissionCacheDecision::Approve;
                let opt_id = pick_permission_option_id(&request.options, allow);
                if allow && opt_id.is_none() {
                    // Fall through to triage/user if no allow option is available.
                } else {
                    let mgr = self.agent_manager.clone();
                    let rid = request.request_id.clone();
                    self.rt.spawn(async move {
                        mgr.respond_permission(&rid, opt_id).await;
                    });
                    self.logs.push(format!(
                        "[quest-triage] Reused cached {} decision for '{}' from {}",
                        if allow { "approve" } else { "deny" },
                        request.title,
                        member.name
                    ));
                    return true;
                }
            }
        }

        // Route any surfaced Party Member permission request (including safety prompts that a
        // provider intentionally surfaced even in FullAccess mode) to the Party Leader for
        // first-line triage before escalating to the human user. Routine FullAccess tool calls
        // are already auto-allowed inside same-agent's provider adapters before reaching here.
        let quest_scope = self.project_provider_scope(&quest.project_id);
        let leader_provider_and_model = quest
            .leader_session_id
            .as_deref()
            .and_then(|lsid| self.storage.get_session(lsid).ok().flatten())
            .and_then(|ls| {
                self.config
                    .provider_for_scope(&ls.provider_id, quest_scope)
                    .filter(|p| {
                        p.enabled
                            && same_agent::AgentManager::provider_capabilities(p).supports_read_only
                    })
                    .map(|p| (p, ls.model))
            })
            .or_else(|| self.resolve_consolidation_provider(quest_scope).ok());

        let Some((leader_provider, leader_model)) = leader_provider_and_model else {
            // No available Leader provider -> record key so a user decision still deduplicates
            // identical repeats within this run, then fall back to asking the user directly.
            if let Some(key) = cache_key {
                self.quest_ui
                    .escalated_permission_keys
                    .insert(request.request_id.clone(), key);
            }
            return false;
        };

        let triage_input = same_ext_quest::agent::LeaderPermissionTriageInput {
            quest_title: quest.title.clone(),
            quest_goal: quest.goal.clone(),
            quest_constraints: quest.constraints.clone(),
            member_name: member.name.clone(),
            member_role: member.role.clone(),
            member_constraints: member.constraints.clone(),
            task_title: active_task_title,
            request_title: request.title.clone(),
            request_description: detail,
            language: self.config.language,
        };

        let rid = request.request_id.clone();
        self.quest_ui
            .triaging_permissions
            .insert(rid.clone(), request.clone());
        if let Some(key) = cache_key {
            self.quest_ui
                .triaging_permission_keys
                .insert(rid.clone(), key);
        }

        let (exec, project_workdir) = self.exec_pref_for_project(&quest.project_id);
        let tx = self.ui_tx.clone();
        self.logs.push(format!(
            "[quest-triage] Asking Party Leader ({}) to triage permission '{}' from {}",
            leader_provider.name, request.title, member.name
        ));
        self.rt.spawn(async move {
            let target = same_agent::exec::resolve_target(exec, &project_workdir).await;
            let result = same_ext_quest::agent::triage_member_permission(
                &leader_provider,
                leader_model.as_deref(),
                &target,
                &triage_input,
            )
            .await;
            let _ = tx.send(
                QuestAsyncMsg::LeaderPermissionTriaged {
                    request_id: rid,
                    result,
                }
                .into_ui_msg(),
            );
        });
        cx.notify();
        true
    }

    /// Applies the Party Leader's first-line triage decision for a Party Member `PermissionRequest`.
    pub(in crate::app) fn on_leader_permission_triaged(
        &mut self,
        request_id: String,
        result: same_ext_quest::agent::LeaderPermissionTriageResult,
        cx: &mut Context<Self>,
    ) {
        let Some(mut request) = self.quest_ui.triaging_permissions.remove(&request_id) else {
            self.quest_ui.triaging_permission_keys.remove(&request_id);
            return;
        };
        let cache_key = self.quest_ui.triaging_permission_keys.remove(&request_id);
        if !self.live_drafts.contains_key(&request.session_id) {
            let mgr = self.agent_manager.clone();
            self.rt
                .spawn(async move { mgr.respond_permission(&request_id, None).await });
            return;
        }
        let lang = self.config.language;
        match result.decision {
            same_ext_quest::agent::LeaderPermissionTriageDecision::Approve => {
                if let Some(opt_id) = pick_permission_option_id(&request.options, true) {
                    if let Some(key) = cache_key {
                        self.quest_ui.cached_member_permissions.insert(
                            key,
                            super::chat_strip::QuestPermissionCacheDecision::Approve,
                        );
                    }
                    let mgr = self.agent_manager.clone();
                    let rid = request_id.clone();
                    self.rt.spawn(async move {
                        mgr.respond_permission(&rid, Some(opt_id)).await;
                    });
                    self.logs.push(format!(
                        "[quest-triage] Party Leader approved '{}': {}",
                        request.title, result.reason
                    ));
                    cx.notify();
                    return;
                }
            }
            same_ext_quest::agent::LeaderPermissionTriageDecision::Deny => {
                if let Some(key) = cache_key {
                    self.quest_ui
                        .cached_member_permissions
                        .insert(key, super::chat_strip::QuestPermissionCacheDecision::Deny);
                }
                let opt_id = pick_permission_option_id(&request.options, false);
                let mgr = self.agent_manager.clone();
                let rid = request_id.clone();
                self.rt.spawn(async move {
                    mgr.respond_permission(&rid, opt_id).await;
                });
                self.logs.push(format!(
                    "[quest-triage] Party Leader denied '{}': {}",
                    request.title, result.reason
                ));
                cx.notify();
                return;
            }
            same_ext_quest::agent::LeaderPermissionTriageDecision::Escalate => {}
        }

        if let Some(key) = cache_key {
            self.quest_ui
                .escalated_permission_keys
                .insert(request_id.clone(), key);
        }

        // Escalate to the human user with the Leader's concise rationale.
        if !result.reason.trim().is_empty() {
            let prefix = match lang {
                Language::Ja => format!("[Party Leader からの確認依頼] {}", result.reason),
                Language::En => format!("[Party Leader Escalation] {}", result.reason),
            };
            if request.description.trim().is_empty() {
                request.description = prefix;
            } else {
                request.description = format!("{prefix}\n\n{}", request.description);
            }
        }
        if !self.is_selected_session(&request.session_id) {
            let title = self.session_title_by_id(&request.session_id);
            let detail = t(lang, "ユーザーの判断が必要です", "Decision needed").to_string();
            self.note(NoteKind::Warning, format!("{detail}: {title}"));
            self.push_background_alert(&request.session_id, NoteKind::Warning, detail);
        } else {
            self.focus_approval = true;
            self.mark_feed_tail_dirty();
        }
        self.notify_waiting(
            &request.session_id,
            t(lang, "ユーザーの判断が必要です", "Decision needed"),
        );
        self.pending_permissions.push(request);
        cx.notify();
    }

    fn cancel_sessions_async(&self, session_ids: &[String]) {
        for sid in session_ids {
            // A leader chat prompt may still be being prepared.
            self.cancel_pending_prompt_start(sid);
            let mgr = self.agent_manager.clone();
            let sid_owned = sid.clone();
            self.rt.spawn(async move {
                let _ = mgr.cancel_session(&sid_owned).await;
            });
        }
    }

    /// Returns runtime-only active member sessions for `run_id` that do not have an active
    /// `task_attempts` row (standalone follow-up instruction turns and any orphaned member turns
    /// still stopping after task cancellation).
    fn active_standalone_member_sessions_for_run(&self, run_id: &str) -> Vec<String> {
        let mut sessions = Vec::new();
        for (sid, (inst_run_id, _, is_standalone)) in &self.quest_ui.in_flight_member_instructions {
            if *is_standalone
                && inst_run_id == run_id
                && self.is_session_running(sid)
                && !sessions.contains(sid)
            {
                sessions.push(sid.clone());
            }
        }
        for member in self.storage.list_party_members(run_id).unwrap_or_default() {
            if member.current_attempt_id.is_none() {
                if let Some(sid) = member.session_id {
                    if self.is_session_running(&sid) && !sessions.contains(&sid) {
                        sessions.push(sid);
                    }
                }
            }
        }
        sessions
    }

    /// Cancels any bound member sessions in `run_id` that are still running in the provider
    /// despite having neither an active DB task attempt nor a tracked standalone instruction turn
    /// (for example, right after Party Leader cancels an in-flight task via MCP `task_cancel`,
    /// including task turns that carried piggybacked member instructions).
    fn cancel_orphaned_member_sessions_for_run(
        &mut self,
        run_id: &str,
        cx: &mut Context<Self>,
    ) -> Vec<String> {
        let orphaned: Vec<String> = self
            .storage
            .list_party_members(run_id)
            .unwrap_or_default()
            .into_iter()
            .filter(|m| m.current_attempt_id.is_none())
            .filter_map(|m| m.session_id)
            .filter(|sid| {
                self.is_session_running(sid)
                    && !self
                        .quest_ui
                        .in_flight_member_instructions
                        .get(sid)
                        .is_some_and(|(_, _, is_standalone)| *is_standalone)
            })
            .collect();
        for sid in &orphaned {
            self.quest_ui.in_flight_member_instructions.remove(sid);
        }
        if !orphaned.is_empty() {
            self.cancel_sessions_with_retry(orphaned.clone(), cx);
        }
        orphaned
    }

    pub(in crate::app) fn cancel_sessions_with_retry(
        &mut self,
        session_ids: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        if session_ids.is_empty() {
            return;
        }
        self.cancel_sessions_async(&session_ids);
        cx.spawn(async move |this, cx| {
            for _ in 0..10 {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(150))
                    .await;
                let mut any_still_running = false;
                cx.update(|cx| {
                    let _ = this.update(cx, |this, _cx| {
                        for sid in &session_ids {
                            if this.is_session_running(sid) {
                                any_still_running = true;
                                let mgr = this.agent_manager.clone();
                                let sid_owned = sid.clone();
                                this.rt.spawn(async move {
                                    let _ = mgr.cancel_session(&sid_owned).await;
                                });
                            }
                        }
                    });
                });
                if !any_still_running {
                    break;
                }
            }
        })
        .detach();
    }

    fn spawn_pause_cancel_poller(
        &mut self,
        rid_owned: String,
        pid_owned: String,
        cx: &mut Context<Self>,
    ) {
        // Keep re-sending cancel periodically while still Pausing so turns that were
        // just admitted and register their cancel sender >150ms later still receive it.
        cx.spawn(async move |this, cx| {
            for _ in 0..30 {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(150))
                    .await;
                let mut keep_polling = false;
                cx.update(|cx| {
                    let _ = this.update(cx, |this, _cx| {
                        let still_pausing = this
                            .storage
                            .get_quest_run(&rid_owned)
                            .ok()
                            .flatten()
                            .is_some_and(|r| r.status == QuestRunStatus::Pausing);
                        if !still_pausing {
                            return;
                        }
                        let standalone = this.active_standalone_member_sessions_for_run(&rid_owned);
                        if let Ok((still_run, still_active)) =
                            this.storage.request_pause_quest_run_with_active_sessions(
                                &rid_owned,
                                &pid_owned,
                                &standalone,
                            )
                        {
                            if still_run.status == QuestRunStatus::Pausing
                                && !still_active.is_empty()
                            {
                                keep_polling = true;
                                for sid in still_active {
                                    let mgr = this.agent_manager.clone();
                                    this.rt.spawn(async move {
                                        let _ = mgr.cancel_session(&sid).await;
                                    });
                                }
                            } else if still_run.status == QuestRunStatus::Paused {
                                this.refresh_active_quest_state();
                                _cx.notify();
                            }
                        }
                    });
                });
                if !keep_polling {
                    break;
                }
            }
        })
        .detach();
    }

    fn sync_member_session_cache(&mut self, updated: &PartyMemberRuntime) {
        let Some(ref sid) = updated.session_id else {
            return;
        };
        let mut provider_changed = false;
        if let Some(sess) = self.sessions.iter_mut().find(|s| &s.id == sid) {
            provider_changed = updated
                .provider_id
                .as_deref()
                .is_some_and(|p| p != sess.provider_id);
            if let Some(ref new_pid) = updated.provider_id {
                sess.provider_id = new_pid.clone();
            }
            sess.model = updated.model.clone();
            if provider_changed {
                sess.external_session_id = None;
            }
        } else if updated.provider_id.is_some() {
            provider_changed = true;
        }
        if provider_changed {
            let _ = self
                .storage
                .update_session_meta(sid, None, None, None, Some(None), None);
        }
    }

    fn enqueue_deferred_dispatch_run(&mut self, run_id: &str, cx: &mut Context<Self>) {
        if !self
            .quest_ui
            .deferred_dispatch_runs
            .iter()
            .any(|id| id == run_id)
        {
            self.quest_ui
                .deferred_dispatch_runs
                .push(run_id.to_string());
        }
        self.schedule_deferred_dispatch_retry(cx);
    }

    fn schedule_deferred_dispatch_retry(&mut self, cx: &mut Context<Self>) {
        if self.quest_ui.deferred_retry_scheduled {
            return;
        }
        self.quest_ui.deferred_retry_scheduled = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(150))
                .await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    this.quest_ui.deferred_retry_scheduled = false;
                    this.retry_deferred_quest_dispatches(cx);
                });
            });
        })
        .detach();
    }

    fn retry_deferred_quest_dispatches(&mut self, cx: &mut Context<Self>) {
        let had_runs = !self.quest_ui.deferred_dispatch_runs.is_empty();
        let leader_sids: Vec<String> = self
            .quest_ui
            .pending_leader_instructions
            .keys()
            .cloned()
            .collect();
        if !had_runs && leader_sids.is_empty() {
            return;
        }
        let pending_runs = std::mem::take(&mut self.quest_ui.deferred_dispatch_runs);
        for rid in pending_runs {
            self.dispatch_ready_quest_tasks(&rid, cx);
            self.deliver_pending_member_instructions(&rid, cx);
            self.deliver_pending_leader_events(&rid, cx);
        }
        for lsid in leader_sids {
            if !self.is_session_running(&lsid) {
                if let Ok(Some((qid, _))) = self.storage.get_quest_by_leader_session(&lsid) {
                    let _ = self.drain_next_pending_leader_instruction(&qid, &lsid, cx);
                }
            }
        }
        self.refresh_active_quest_state();
        cx.notify();
    }

    fn drain_next_pending_leader_instruction(
        &mut self,
        quest_id: &str,
        leader_sid: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let next_inst = match self
            .quest_ui
            .pending_leader_instructions
            .get_mut(leader_sid)
        {
            Some(queue) if !queue.is_empty() => queue.remove(0),
            _ => return false,
        };
        if self
            .quest_ui
            .pending_leader_instructions
            .get(leader_sid)
            .is_some_and(Vec::is_empty)
        {
            self.quest_ui.pending_leader_instructions.remove(leader_sid);
        }
        let Some(quest) = self.storage.get_quest(quest_id).ok().flatten() else {
            return false;
        };
        if !self.dispatch_leader_user_instruction(&quest, &next_inst, cx) {
            // Re-insert at front so a transient busy/admission failure never drops the instruction.
            self.quest_ui
                .pending_leader_instructions
                .entry(leader_sid.to_string())
                .or_default()
                .insert(0, next_inst);
            return false;
        }
        true
    }

    fn dispatch_leader_user_instruction(
        &mut self,
        quest: &same_ext_quest::Quest,
        instruction: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let quest_enabled = self.quest_extension_enabled_from_storage();
        if !self.is_quest_enabled() || !quest_enabled {
            return false;
        }
        let Some(leader_sid) = quest.leader_session_id.clone() else {
            return false;
        };
        if self.is_session_running(&leader_sid)
            || self
                .quest_ui
                .in_flight_leader_events
                .contains_key(&leader_sid)
        {
            return false;
        }
        let Some(project) = self
            .projects
            .iter()
            .find(|p| p.id == quest.project_id)
            .cloned()
        else {
            return false;
        };
        let leader_session = self
            .sessions
            .iter()
            .find(|s| s.id == leader_sid)
            .cloned()
            .or_else(|| {
                self.storage
                    .list_sessions(&project.id)
                    .ok()
                    .and_then(|ls| ls.into_iter().find(|s| s.id == leader_sid))
            });
        let Some(leader_session) = leader_session else {
            return false;
        };
        let quest_scope = self.project_provider_scope(&project.id);
        let Some(provider) = self
            .config
            .provider_for_scope(&leader_session.provider_id, quest_scope)
            .filter(|p| p.enabled)
        else {
            return false;
        };

        let latest_plan = self
            .storage
            .get_latest_quest_plan(&quest.id, &project.id)
            .ok()
            .flatten();
        let questions = self
            .storage
            .list_quest_questions(&quest.id, &project.id)
            .unwrap_or_default();
        let persisted_leader_wd = self.storage.get_session_workdir(&leader_sid).ok().flatten();
        if self.session_has_unresolved_isolation(&leader_sid) {
            self.note(
                NoteKind::Warning,
                t(
                    self.config.language,
                    "Party Leader の Worktree 作成が未完了のため送信を保留しています。Leader セッションのヘッダーから再作成するか「共有 (Shared)」を選択してください。",
                    "Party Leader worktree isolation is unresolved; retry worktree creation or explicitly choose Shared in the Leader session header.",
                ),
            );
            return false;
        }
        let leader_mode = leader_session
            .approval_mode
            .unwrap_or(self.config.default_approval_mode);
        let quest_ctx = same_ext_quest::QuestContextBuilder::build_leader_context(
            quest,
            latest_plan.as_ref(),
            &questions,
        );
        let instruction_body = format!(
            "{quest_ctx}\n\n[User Additional Instruction]\n{instruction}\n\n\
             Coordinate tasks with Party Members (`party_get_status`, `task_create`, `task_update`, `task_cancel`, `party_send_message`) and delegate execution where possible (handle directly only if needed). Only ask the user or propose approvals (`quest_request_input`, `party_propose_member`) when genuinely necessary."
        );

        let cwd = persisted_leader_wd
            .as_ref()
            .filter(|w| !w.path.is_empty())
            .map(|w| PathBuf::from(&w.path))
            .unwrap_or_else(|| Self::quest_root_dir(&project, &quest.id));
        if project.scratch && cwd.starts_with(&project.workdir) {
            Self::ensure_dir(&cwd);
        }
        let norm_workdir = simplify_path(&cwd.to_string_lossy());
        let (exec, exec_key) = self.quest_exec_pref_for_project(&project.workdir);
        let external_session_id = self
            .storage
            .get_active_provider_session(&leader_sid, &provider.id, exec_key, &norm_workdir)
            .ok()
            .flatten()
            .map(|ps| ps.external_session_id);
        let full_prompt_with_skill = format!(
            "{}\n\n{instruction_body}",
            same_ext_quest::same_party_leader_system_skill_md()
        );
        let (full_prompt, fallback_handoff) = if external_session_id.is_some() {
            (instruction_body, Some(full_prompt_with_skill))
        } else {
            (full_prompt_with_skill, None)
        };

        let user_msg = Message {
            id: Uuid::new_v4().to_string(),
            session_id: leader_sid.clone(),
            role: MessageRole::User,
            content: instruction.to_string(),
            thinking: None,
            tool_calls: Vec::new(),
            provider_id: Some(provider.id.clone()),
            model: leader_session.model.clone(),
            created_at: Utc::now(),
        };

        let run_record_id = Uuid::new_v4().to_string();
        let agent_run = AgentRun {
            id: run_record_id.clone(),
            session_id: leader_sid.clone(),
            provider_session_id: None,
            provider_id: provider.id.clone(),
            model: leader_session.model.clone(),
            status: AgentRunStatus::Running,
            started_at: Utc::now(),
            finished_at: None,
            error: None,
        };
        self.active_runs.insert(
            leader_sid.clone(),
            parallel::ActiveRunInfo {
                run_id: run_record_id.clone(),
                provider_session_id: None,
                exec_mode_key: exec_key.to_string(),
                workdir: norm_workdir,
                slash_command: None,
                withheld_context: false,
            },
        );
        let mut draft = LiveDraft::new();
        draft.exec_context = self.exec_label();
        self.live_drafts.insert(leader_sid.clone(), draft);

        let proj_mem_enabled = self.is_project_memory_enabled(&project.id);
        let global_mem_enabled = self
            .config
            .memory
            .is_global_enabled_for_project(&project.id);

        let effort = self.prompt_effort(
            &provider,
            self.project_model_target(&project.id).as_deref(),
            leader_session.model.as_deref(),
            Some(&leader_sid),
            leader_session.effort.clone(),
        );
        let start_res = self.agent_manager.try_start_prompt(PromptRequest {
            session_id: leader_sid.clone(),
            external_session_id,
            provider,
            model: leader_session.model.clone(),
            effort,
            cwd,
            prompt: full_prompt,
            attachments: Vec::new(),
            exec,
            mode: leader_mode,
            fallback_handoff_prompt: fallback_handoff,
            codex_command: None,
            skill_delivery: None,
            skill_sync: Some(same_agent::PromptSkillSync {
                synchronizer: self.skills_ui.synchronizer.clone(),
                project_id: Some(project.id.clone()),
                resolution: same_core::skills::resolve_skills(
                    Some(project.id.as_str()),
                    &self.skills_ui.skills,
                    &self.skills_ui.assignments,
                    &self.skills_ui.external_skills,
                ),
                explicit_skills: Vec::new(),
            }),
            mcp_context: Some(same_agent::PromptMcpContext {
                extension: Some(same_ext_quest::mcp::quest_mcp_context(
                    same_ext_quest::mcp::PARTY_LEADER,
                    Some(quest.id.clone()),
                    None,
                    None,
                    false,
                    false,
                    quest_enabled,
                )),
                storage: self.storage.clone(),
                db_path: self.paths.db_file.clone(),
                workspace_id: Some(project.workspace_id.clone()),
                project_id: Some(project.id.clone()),
                native_mcp_enabled: true,
                allow_project_memory: proj_mem_enabled,
                allow_personal_memory_read: global_mem_enabled,
            }),
        });

        match start_res {
            Ok(()) => {
                let _ = self.storage.append_message(&user_msg);
                let _ = self.storage.insert_agent_run(&agent_run);
                if self.selected_session_id.as_deref() == Some(leader_sid.as_str()) {
                    self.messages.push(user_msg);
                    cx.notify();
                }
                true
            }
            Err(err) => {
                self.live_drafts.remove(&leader_sid);
                self.active_runs.remove(&leader_sid);
                let err_str = format!("{err:#}");
                self.logs.push(format!(
                    "[quest-runtime] failed to send user instruction to leader for quest '{}': {err_str}",
                    quest.id
                ));
                if is_transient_admission_error(&err_str.to_lowercase()) {
                    if let Ok(Some(run)) = self.storage.get_latest_quest_run(&quest.id, &project.id)
                    {
                        self.enqueue_deferred_dispatch_run(&run.id, cx);
                    }
                } else {
                    self.note(NoteKind::Warning, err_str);
                }
                false
            }
        }
    }

    /// Delivers queued [`same_ext_quest::LeaderEvent`]s to the Quest's Party Leader session if it is
    /// currently idle. If the Leader is busy, events remain durably queued until its turn ends.
    pub(in crate::app) fn deliver_pending_leader_events(
        &mut self,
        run_id: &str,
        cx: &mut Context<Self>,
    ) {
        let quest_enabled = self.quest_extension_enabled_from_storage();
        if !self.is_quest_enabled() || !quest_enabled {
            return;
        }
        let pending = self
            .storage
            .list_pending_leader_events(run_id)
            .unwrap_or_default();
        if pending.is_empty() {
            return;
        }
        let Some(run) = self.storage.get_quest_run(run_id).ok().flatten() else {
            return;
        };
        let Some(quest) = self.storage.get_quest(&run.quest_id).ok().flatten() else {
            return;
        };
        let Some(leader_sid) = quest.leader_session_id.clone() else {
            return;
        };
        // Never start overlapping turns on the Party Leader; keep events queued until idle.
        // If `is_session_running` is true while `in_flight_leader_events` is empty (e.g. a
        // Leader turn just emitted its terminal event before AgentManager dropped its guard),
        // schedule a deferred retry so queued events are never stranded.
        let in_flight_tracked = self
            .quest_ui
            .in_flight_leader_events
            .contains_key(&leader_sid);
        if self.is_session_running(&leader_sid) || in_flight_tracked {
            if !in_flight_tracked {
                self.enqueue_deferred_dispatch_run(&run.id, cx);
            }
            return;
        }
        let Some(project) = self
            .projects
            .iter()
            .find(|p| p.id == quest.project_id)
            .cloned()
        else {
            return;
        };
        let leader_session = self
            .sessions
            .iter()
            .find(|s| s.id == leader_sid)
            .cloned()
            .or_else(|| {
                self.storage
                    .list_sessions(&project.id)
                    .ok()
                    .and_then(|ls| ls.into_iter().find(|s| s.id == leader_sid))
            });
        let Some(leader_session) = leader_session else {
            return;
        };
        let quest_scope = self.project_provider_scope(&project.id);
        let Some(provider) = self
            .config
            .provider_for_scope(&leader_session.provider_id, quest_scope)
            .filter(|p| p.enabled)
        else {
            return;
        };

        let tasks = self.storage.list_quest_tasks(&run.id).unwrap_or_default();
        let members = self.storage.list_party_members(&run.id).unwrap_or_default();
        let event_prompt = LeaderEventPromptBuilder::build_leader_event_prompt(
            &quest, &run, &pending, &tasks, &members,
        );
        let latest_plan = self
            .storage
            .get_latest_quest_plan(&quest.id, &project.id)
            .ok()
            .flatten();
        let questions = self
            .storage
            .list_quest_questions(&quest.id, &project.id)
            .unwrap_or_default();
        // Load Leader's persisted workdir directly from SQLite (never from UI cache) so
        // project switches cannot point to the wrong checkout, respecting the Leader's
        // configured approval mode.
        let persisted_leader_wd = self.storage.get_session_workdir(&leader_sid).ok().flatten();
        if self.session_has_unresolved_isolation(&leader_sid) {
            self.logs.push(format!(
                "[quest-runtime] skipping leader event delivery for quest '{}': Leader worktree isolation is unresolved",
                quest.id
            ));
            return;
        }
        let leader_mode = leader_session
            .approval_mode
            .unwrap_or(self.config.default_approval_mode);
        let quest_ctx = same_ext_quest::QuestContextBuilder::build_leader_context(
            &quest,
            latest_plan.as_ref(),
            &questions,
        );
        let full_prompt = format!(
            "{}\n\n{quest_ctx}\n\n{event_prompt}",
            same_ext_quest::same_party_leader_system_skill_md()
        );

        let cwd = persisted_leader_wd
            .as_ref()
            .filter(|w| !w.path.is_empty())
            .map(|w| PathBuf::from(&w.path))
            .unwrap_or_else(|| Self::quest_root_dir(&project, &quest.id));
        if project.scratch && cwd.starts_with(&project.workdir) {
            Self::ensure_dir(&cwd);
        }
        let norm_workdir = simplify_path(&cwd.to_string_lossy());
        let (exec, exec_key) = self.quest_exec_pref_for_project(&project.workdir);

        let user_msg = Message {
            id: Uuid::new_v4().to_string(),
            session_id: leader_sid.clone(),
            role: MessageRole::User,
            content: format!("[Quest Runtime Update: {} event(s)]", pending.len()),
            thinking: None,
            tool_calls: Vec::new(),
            provider_id: Some(provider.id.clone()),
            model: leader_session.model.clone(),
            created_at: Utc::now(),
        };

        let run_record_id = Uuid::new_v4().to_string();
        let agent_run = AgentRun {
            id: run_record_id.clone(),
            session_id: leader_sid.clone(),
            provider_session_id: None,
            provider_id: provider.id.clone(),
            model: leader_session.model.clone(),
            status: AgentRunStatus::Running,
            started_at: Utc::now(),
            finished_at: None,
            error: None,
        };
        self.active_runs.insert(
            leader_sid.clone(),
            parallel::ActiveRunInfo {
                run_id: run_record_id.clone(),
                provider_session_id: None,
                exec_mode_key: exec_key.to_string(),
                workdir: norm_workdir,
                slash_command: None,
                withheld_context: false,
            },
        );
        let mut draft = LiveDraft::new();
        draft.exec_context = self.exec_label();
        self.live_drafts.insert(leader_sid.clone(), draft);

        let proj_mem_enabled = self.is_project_memory_enabled(&project.id);
        let global_mem_enabled = self
            .config
            .memory
            .is_global_enabled_for_project(&project.id);

        let effort = self.prompt_effort(
            &provider,
            self.project_model_target(&project.id).as_deref(),
            leader_session.model.as_deref(),
            Some(&leader_sid),
            leader_session.effort.clone(),
        );
        let start_res = self.agent_manager.try_start_prompt(PromptRequest {
            session_id: leader_sid.clone(),
            external_session_id: None,
            provider,
            model: leader_session.model.clone(),
            effort,
            cwd,
            prompt: full_prompt,
            attachments: Vec::new(),
            exec,
            mode: leader_mode,
            fallback_handoff_prompt: None,
            codex_command: None,
            skill_delivery: None,
            skill_sync: Some(same_agent::PromptSkillSync {
                synchronizer: self.skills_ui.synchronizer.clone(),
                project_id: Some(project.id.clone()),
                resolution: same_core::skills::resolve_skills(
                    Some(project.id.as_str()),
                    &self.skills_ui.skills,
                    &self.skills_ui.assignments,
                    &self.skills_ui.external_skills,
                ),
                explicit_skills: Vec::new(),
            }),
            mcp_context: Some(same_agent::PromptMcpContext {
                extension: Some(same_ext_quest::mcp::quest_mcp_context(
                    same_ext_quest::mcp::PARTY_LEADER,
                    Some(quest.id.clone()),
                    None,
                    None,
                    false,
                    false,
                    quest_enabled,
                )),
                storage: self.storage.clone(),
                db_path: self.paths.db_file.clone(),
                workspace_id: Some(project.workspace_id.clone()),
                project_id: Some(project.id.clone()),
                native_mcp_enabled: true,
                allow_project_memory: proj_mem_enabled,
                allow_personal_memory_read: global_mem_enabled,
            }),
        });

        match start_res {
            Ok(()) => {
                // Only persist message and AgentRun after admission succeeds.
                let _ = self.storage.append_message(&user_msg);
                let _ = self.storage.insert_agent_run(&agent_run);
                if self.selected_session_id.as_deref() == Some(leader_sid.as_str()) {
                    self.messages.push(user_msg);
                    cx.notify();
                }
                // Track in flight; only mark delivered in SQLite once this Leader turn succeeds.
                let ids: Vec<String> = pending.into_iter().map(|e| e.id).collect();
                self.quest_ui
                    .in_flight_leader_events
                    .insert(leader_sid, ids);
            }
            Err(err) => {
                self.live_drafts.remove(&leader_sid);
                self.active_runs.remove(&leader_sid);
                let err_str = format!("{err:#}");
                let lower = err_str.to_lowercase();
                if is_transient_admission_error(&lower) {
                    self.enqueue_deferred_dispatch_run(&run.id, cx);
                } else {
                    self.logs.push(format!(
                        "[quest-runtime] failed to deliver leader events for quest '{}': {err_str}",
                        quest.id
                    ));
                }
            }
        }
    }

    fn resolve_member_explicit_skills(
        &self,
        member: &PartyMemberRuntime,
        project_id: &str,
    ) -> Vec<(String, PathBuf)> {
        if member.skills.is_empty() {
            return Vec::new();
        }
        let catalog = self.storage.list_skills().unwrap_or_default();
        let mut seen = HashSet::new();
        member
            .skills
            .iter()
            .filter_map(|req_name| {
                catalog
                    .iter()
                    .find(|s| {
                        s.enabled
                            && (s.project_id.is_none()
                                || s.project_id.as_deref() == Some(project_id))
                            && s.name.eq_ignore_ascii_case(req_name.trim())
                    })
                    .filter(|s| seen.insert(s.name.to_lowercase()))
                    .map(|s| (s.name.clone(), PathBuf::from(&s.path).join("SKILL.md")))
            })
            .collect()
    }

    fn quest_exec_pref_for_project(
        &self,
        project_workdir: &str,
    ) -> (same_agent::ExecPreference, &'static str) {
        match self.config.exec_mode_for(project_workdir) {
            same_core::ExecMode::Auto => (same_agent::ExecPreference::Auto, "auto"),
            same_core::ExecMode::Host => (same_agent::ExecPreference::Host, "host"),
            same_core::ExecMode::Wsl => (same_agent::ExecPreference::Wsl, "wsl"),
        }
    }

    fn resolve_member_provider(
        &self,
        member: &PartyMemberRuntime,
        scope: same_core::ProviderEnvScope,
    ) -> Result<same_core::ProviderConfig, String> {
        if let Some(pid) = member
            .provider_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return self
                .config
                .provider_for_scope(pid, scope)
                .filter(|p| p.enabled)
                .ok_or_else(|| {
                    format!(
                        "Approved provider '{}' for member '{}' is disabled or unavailable; re-enable it or override the member's provider.",
                        pid, member.name
                    )
                });
        }
        self.default_member_provider(scope)
            .ok_or_else(|| format!("No enabled provider available for member '{}'", member.name))
    }

    pub(in crate::app) fn default_member_provider(
        &self,
        scope: same_core::ProviderEnvScope,
    ) -> Option<same_core::ProviderConfig> {
        let scoped_providers = self.config.providers_for_scope(scope);
        scoped_providers
            .iter()
            .find(|p| p.id == self.config.default_provider_id && p.enabled)
            .cloned()
            .or_else(|| scoped_providers.into_iter().find(|p| p.enabled))
    }
}

fn is_transient_admission_error(lower_err: &str) -> bool {
    lower_err.contains("concurrent")
        || lower_err.contains("capacity")
        || lower_err.contains("simultaneous")
        || lower_err.contains("already running")
        || (lower_err.contains("max") && lower_err.contains("session"))
        || lower_err.contains("updating")
        || lower_err.contains("being updated")
        || lower_err.contains("update in progress")
}

/// Normalizes a planned member ID into a Git-ref-safe branch name segment.
fn sanitize_git_branch_segment(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.chars().take(32).collect()
    }
}

pub(in crate::app) fn pick_permission_option_id(
    options: &[same_core::PermissionOption],
    allow: bool,
) -> Option<String> {
    if allow {
        options
            .iter()
            .find(|o| o.kind == "allow_once")
            .or_else(|| options.iter().find(|o| o.kind.starts_with("allow")))
            .map(|o| o.id.clone())
    } else {
        options
            .iter()
            .find(|o| o.kind == "reject_once")
            .or_else(|| options.iter().find(|o| o.kind.starts_with("reject")))
            .map(|o| o.id.clone())
    }
}

#[allow(dead_code)]
fn _path_exists(p: &str) -> bool {
    Path::new(p).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_permission_option_id_prefers_once_variants() {
        let opts = vec![
            same_core::PermissionOption {
                id: "always".into(),
                name: "Always".into(),
                kind: "allow_always".into(),
            },
            same_core::PermissionOption {
                id: "once".into(),
                name: "Once".into(),
                kind: "allow_once".into(),
            },
            same_core::PermissionOption {
                id: "deny".into(),
                name: "Deny".into(),
                kind: "reject_once".into(),
            },
        ];
        assert_eq!(
            pick_permission_option_id(&opts, true).as_deref(),
            Some("once")
        );
        assert_eq!(
            pick_permission_option_id(&opts, false).as_deref(),
            Some("deny")
        );
    }

    #[test]
    fn live_refresh_and_dynamic_dispatch_tool_matchers_cover_leader_mcp_tools() {
        for tool in [
            "same__task_create",
            "mcp__same__task_update",
            "task_cancel",
            "party_send_message",
        ] {
            assert!(
                is_quest_live_refresh_tool(tool),
                "refresh expected for {tool}"
            );
            assert!(
                is_dynamic_runtime_dispatch_tool(tool),
                "dispatch expected for {tool}"
            );
        }
        assert!(is_quest_live_refresh_tool("same__party_propose_member"));
        assert!(!is_dynamic_runtime_dispatch_tool(
            "same__party_propose_member"
        ));
        assert!(is_quest_live_refresh_tool("quest_submit_evaluation"));
        assert!(!is_dynamic_runtime_dispatch_tool("quest_submit_evaluation"));
        assert!(!is_quest_live_refresh_tool("Read"));
        assert!(!is_dynamic_runtime_dispatch_tool("Bash"));
    }

    #[test]
    fn quota_recovery_guidance_supports_ja_and_en() {
        let ja = format_quota_recovery_guidance(
            Language::Ja,
            "t2",
            "Backend Dev",
            "429 Too Many Requests",
        );
        assert!(ja.contains("t2"));
        assert!(ja.contains("Backend Dev"));
        assert!(ja.contains("一時停止"));
        assert!(ja.contains("429 Too Many Requests"));

        let en =
            format_quota_recovery_guidance(Language::En, "t2", "Backend Dev", "RESOURCE_EXHAUSTED");
        assert!(en.contains("t2"));
        assert!(en.contains("Backend Dev"));
        assert!(en.contains("safely paused"));
        assert!(en.contains("RESOURCE_EXHAUSTED"));
    }

    #[test]
    fn sanitize_git_branch_segment_produces_safe_slugs() {
        assert_eq!(
            sanitize_git_branch_segment("Backend Dev #1", "fb"),
            "backend-dev-1"
        );
        assert_eq!(sanitize_git_branch_segment("!!!", "fallback"), "fallback");
    }

    #[test]
    fn inspect_member_worktree_summary_reports_commits_diff_and_dirty_state() {
        let dir = std::env::temp_dir().join(format!("same-rt-wt-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let run_git = |cwd: &Path, args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&dir, &["init"]);
        run_git(&dir, &["config", "user.email", "same@example.com"]);
        run_git(&dir, &["config", "user.name", "SAME Test"]);
        std::fs::write(dir.join("README.md"), "base\n").unwrap();
        run_git(&dir, &["add", "."]);
        run_git(&dir, &["commit", "-m", "initial"]);
        let base_sha = current_head_commit(&dir).unwrap();

        let wt_dir = dir
            .parent()
            .unwrap()
            .join(format!("same-rt-wt-branch-{}", Uuid::new_v4()));
        let wt_info = create_worktree(&dir, &wt_dir, "quest-member-test", Some(&base_sha)).unwrap();

        std::fs::write(wt_info.path.join("feature.txt"), "hello world\n").unwrap();
        run_git(&wt_info.path, &["add", "feature.txt"]);
        run_git(&wt_info.path, &["commit", "-m", "add feature"]);

        let member = PartyMemberRuntime {
            id: "m1".to_string(),
            run_id: "r1".to_string(),
            quest_id: "q1".to_string(),
            planned_member_id: "dev".to_string(),
            name: "Dev".to_string(),
            role: "Developer".to_string(),
            description: String::new(),
            provider_id: Some("claude".to_string()),
            model: None,
            skills: Vec::new(),
            approval_mode: Some(ApprovalMode::AcceptEdits),
            constraints: Vec::new(),
            session_id: Some("s1".to_string()),
            workdir_path: Some(wt_info.path.to_string_lossy().to_string()),
            branch_name: wt_info.branch.clone(),
            is_worktree: true,
            current_task_id: None,
            current_attempt_id: None,
            status: same_ext_quest::PartyMemberStatus::Idle,
            updated_at: Utc::now(),
        };

        let clean_summary = inspect_member_worktree_summary(&member, Some(&base_sha)).unwrap();
        assert_eq!(clean_summary.branch, "quest-member-test");
        assert!(!clean_summary.is_dirty);
        assert_eq!(clean_summary.ahead_commits, 1);
        assert!(clean_summary.diff_stat.contains("feature.txt"));

        std::fs::write(wt_info.path.join("scratch.txt"), "uncommitted\n").unwrap();
        let dirty_summary = inspect_member_worktree_summary(&member, Some(&base_sha)).unwrap();
        assert!(dirty_summary.is_dirty);
        assert_eq!(dirty_summary.ahead_commits, 1);

        let _ = same_core::remove_worktree(&dir, &wt_info.path, true);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
