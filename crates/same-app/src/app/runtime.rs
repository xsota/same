use super::{parallel, LiveDraft, NoteKind, SameAppView};
use crate::i18n::t;
use chrono::Utc;
use gpui::Context;
use same_agent::PromptRequest;
use same_core::{
    create_worktree, current_branch, current_head_commit, default_worktree_path, is_git_repo,
    paths::simplify_path, repo_root, select_dispatchable_tasks, unique_worktree_branch, AgentRun,
    AgentRunStatus, ApprovalMode, LeaderEventPromptBuilder, Message, MessageRole,
    PartyMemberRuntime, QuestRunStatus, SessionWorkdir, TaskContextBuilder, TaskFailureKind,
    TurnFinishOutcome, WorkdirMode,
};
use std::path::{Path, PathBuf};
use uuid::Uuid;

impl SameAppView {
    /// Explicitly starts execution of an `Approved` Quest from its approved immutable plan.
    pub(super) fn start_quest_execution(&mut self, quest_id: &str, cx: &mut Context<Self>) {
        let lang = self.config.language;
        let Some(pid) = self.selected_project_id.clone() else {
            return;
        };
        let Some(project) = self.current_project().cloned() else {
            return;
        };
        let Some(quest) = self
            .storage
            .get_quest_scoped(quest_id, &pid)
            .ok()
            .flatten()
        else {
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

        let project_root = PathBuf::from(&project.workdir);
        let base_commit = if is_git_repo(&project_root) {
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
                        t(lang, "クエストの実行を開始しました", "Started Quest execution"),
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
    pub(super) fn pause_quest_execution(&mut self, run_id: &str, cx: &mut Context<Self>) {
        let lang = self.config.language;
        let Some(pid) = self.selected_project_id.clone() else {
            return;
        };
        match self.storage.request_pause_quest_run(run_id, &pid) {
            Ok((run, active_sessions)) => {
                for sid in &active_sessions {
                    let mgr = self.agent_manager.clone();
                    let sid_owned = sid.clone();
                    self.rt.spawn(async move {
                        let _ = mgr.cancel_session(&sid_owned).await;
                    });
                }
                // Keep re-sending cancel periodically while still Pausing so turns that were
                // just admitted and register their cancel sender >150ms later still receive it.
                if run.status == QuestRunStatus::Pausing && !active_sessions.is_empty() {
                    let rid_owned = run.id.clone();
                    let pid_owned = pid.clone();
                    cx.spawn(async move |this, cx| {
                        for _ in 0..30 {
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(150))
                                .await;
                            let mut keep_polling = false;
                            let _ = cx.update(|cx| {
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
                                    if let Ok((still_run, still_active)) =
                                        this.storage.request_pause_quest_run(&rid_owned, &pid_owned)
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

    /// Resumes a `Paused` Quest run on its approved plan, carrying over existing workdirs
    /// and member sessions.
    pub(super) fn resume_quest_execution(&mut self, run_id: &str, cx: &mut Context<Self>) {
        let lang = self.config.language;
        let Some(pid) = self.selected_project_id.clone() else {
            return;
        };
        match self.storage.resume_quest_run(run_id, &pid) {
            Ok(run) => {
                self.note(
                    NoteKind::Success,
                    t(lang, "クエストの実行を再開しました", "Resumed Quest execution"),
                );
                self.dispatch_ready_quest_tasks(&run.id, cx);
                // Also deliver any Leader events still queued (e.g. AllTasksCompleted after restart).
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
    /// upon user confirmation.
    pub(super) fn complete_quest_execution(&mut self, quest_id: &str, cx: &mut Context<Self>) {
        let lang = self.config.language;
        let Some(pid) = self.selected_project_id.clone() else {
            return;
        };
        match self.storage.complete_quest_run(quest_id, &pid) {
            Ok(_) => {
                self.note(
                    NoteKind::Success,
                    t(lang, "クエストを完了しました", "Quest marked as Completed"),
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

    /// Retries a `Failed` (or member-blocked) Quest task within its retry budget,
    /// re-evaluating downstream dependency blockers and dispatching if the run is `Running`.
    pub(super) fn retry_quest_task_execution(&mut self, task_id: &str, cx: &mut Context<Self>) {
        let lang = self.config.language;
        let Some(pid) = self.selected_project_id.clone() else {
            return;
        };
        match self.storage.retry_failed_task(task_id, &pid) {
            Ok((run, task)) => {
                self.note(
                    NoteKind::Info,
                    format!(
                        "{} [{}]",
                        t(lang, "タスクを再試行キューに戻しました", "Re-queued task for retry"),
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

    /// Evaluates the DAG scheduler for `run_id` and dispatches all eligible `Ready` tasks
    /// tasks up to concurrency and parallelism constraints.
    pub(super) fn dispatch_ready_quest_tasks(&mut self, run_id: &str, cx: &mut Context<Self>) {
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
        let to_dispatch = select_dispatchable_tasks(&run, &tasks);
        if to_dispatch.is_empty() {
            return;
        }

        let project_dir = PathBuf::from(&project.workdir);
        let git_available = is_git_repo(&project_dir);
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

            let provider = match self.resolve_member_provider(member) {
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
                Some(sid) if self.storage.list_sessions(&project.id).ok().is_some_and(|ls| ls.iter().any(|s| s.id == sid)) => {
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

            // Honor both Plan approval mode and explicit/default Read Only workdir setting.
            let persisted_member_wd = self
                .storage
                .get_session_workdir(&session_id)
                .ok()
                .flatten();
            let wd_read_only = persisted_member_wd
                .as_ref()
                .map(|w| w.mode == WorkdirMode::ReadOnly)
                .unwrap_or(self.config.default_workdir_mode == WorkdirMode::ReadOnly);
            let is_read_only = base_mode == ApprovalMode::Plan || wd_read_only;
            let mode = if is_read_only {
                ApprovalMode::Plan
            } else {
                base_mode
            };

            // If the target member session is already running (e.g. an interactive user turn
            // or a just-finished turn whose AgentManager active-session guard is still dropping),
            // defer this task BEFORE claiming or touching live_drafts/active_runs and schedule
            // a follow-up retry so it is never stranded.
            if self.is_session_running(&session_id) {
                if !self
                    .quest_ui
                    .deferred_dispatch_runs
                    .iter()
                    .any(|id| id == &run.id)
                {
                    self.quest_ui.deferred_dispatch_runs.push(run.id.clone());
                }
                self.schedule_deferred_dispatch_retry(cx);
                continue;
            }

            // Resolve workdir:
            // - Reuse existing member workdir if already assigned (e.g. after pause/resume).
            // - For writable members in a Git repo, isolate into a dedicated worktree so
            //   parallel writers do not collide (and never auto-delete worktrees on finish).
            // - For Read Only members or non-Git projects, use the project directory.
            let can_reuse_existing = member
                .workdir_path
                .as_ref()
                .is_some_and(|p| Path::new(p.as_str()).is_dir())
                && (is_read_only || git_repo_root.is_none() || member.is_worktree);
            let (workdir_path, branch_name, is_wt) = if can_reuse_existing {
                (
                    member.workdir_path.clone().unwrap(),
                    member.branch_name.clone(),
                    member.is_worktree,
                )
            } else if !is_read_only {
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
                    let start_point = run
                        .base_commit
                        .clone()
                        .or_else(|| current_branch(repo));
                    let wt_path = default_worktree_path(repo, &slug);
                    match create_worktree(repo, &wt_path, &slug, start_point.as_deref()) {
                        Ok(info) => {
                            // Preserve the project's relative subdirectory inside the new worktree.
                            // Canonicalize both paths first so symlinks or non-canonical prefixes
                            // never cause a silent fallback to the worktree root.
                            let canon_project = std::fs::canonicalize(&project_dir)
                                .unwrap_or_else(|_| project_dir.clone());
                            let canon_repo = std::fs::canonicalize(repo)
                                .unwrap_or_else(|_| repo.clone());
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
                } else {
                    // Non-Git project: run directly in the project directory without worktrees.
                    (simplify_path(&project.workdir), None, false)
                }
            } else {
                let norm = simplify_path(&project.workdir);
                let sw = SessionWorkdir {
                    session_id: session_id.clone(),
                    mode: WorkdirMode::ReadOnly,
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
            let prompt = TaskContextBuilder::build_member_task_prompt(
                &quest,
                &run,
                &claimed_member,
                &claimed_task,
                &attempt,
                &prereq_tasks,
                &members,
                is_read_only,
            );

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
            let explicit_skill_pairs: Vec<(String, PathBuf)> = if member.skills.is_empty() {
                Vec::new()
            } else {
                let catalog = self.storage.list_skills().unwrap_or_default();
                member
                    .skills
                    .iter()
                    .filter_map(|req_name| {
                        catalog
                            .iter()
                            .find(|s| {
                                s.enabled
                                    && (s.project_id.is_none()
                                        || s.project_id.as_deref() == Some(project.id.as_str()))
                                    && s.name.eq_ignore_ascii_case(req_name.trim())
                            })
                            .map(|s| (s.name.clone(), PathBuf::from(&s.path).join("SKILL.md")))
                    })
                    .collect()
            };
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
                },
            );
            let mut draft = LiveDraft::new();
            draft.exec_context = self.exec_label();
            self.live_drafts.insert(session_id.clone(), draft);

            let proj_mem_enabled = self.config.memory.is_project_enabled(&project.id);
            let global_mem_enabled = self
                .config
                .memory
                .is_global_enabled_for_project(&project.id);

            let start_res = self.agent_manager.try_start_prompt(PromptRequest {
                session_id: session_id.clone(),
                external_session_id: None,
                provider,
                model: claimed_member.model.clone(),
                effort: None,
                cwd: PathBuf::from(&workdir_path),
                prompt,
                attachments: Vec::new(),
                exec,
                mode,
                read_only: is_read_only,
                fallback_handoff_prompt: None,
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
                    storage: self.storage.clone(),
                    db_path: self.paths.db_file.clone(),
                    workspace_id: Some(project.workspace_id.clone()),
                    project_id: Some(project.id.clone()),
                    quest_id: Some(quest.id.clone()),
                    native_mcp_enabled: true,
                    native_role: same_mcp::NativeMcpRole::PartyMember,
                    allow_project_memory: proj_mem_enabled,
                    allow_personal_memory_read: global_mem_enabled,
                    allow_quest_planning_mutations: false,
                    task_id: Some(claimed_task.id.clone()),
                    attempt_id: Some(attempt.id.clone()),
                    allow_task_reporting_in_read_only: true,
                }),
            });

            match start_res {
                Ok(()) => {
                    // Only persist message and AgentRun after admission succeeds so capacity
                    // retries never accumulate duplicate messages or failed run records.
                    let _ = self.storage.append_message(&user_msg);
                    let _ = self.storage.insert_agent_run(&agent_run);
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
                    let is_temporary_rejection = is_transient_admission_error(&lower);
                    if is_temporary_rejection {
                        // Temporary admission limit: release attempt back to Ready and schedule
                        // an asynchronous retry independent of UI project selection.
                        let _ = self
                            .storage
                            .release_claimed_attempt_as_ready(&claimed_task.id, &attempt.id);
                        if !self
                            .quest_ui
                            .deferred_dispatch_runs
                            .iter()
                            .any(|id| id == &run.id)
                        {
                            self.quest_ui.deferred_dispatch_runs.push(run.id.clone());
                        }
                        self.schedule_deferred_dispatch_retry(cx);
                        break;
                    } else {
                        let kind = TaskFailureKind::classify_error(&err_str);
                        let _ = self.storage.finalize_task_turn(
                            &claimed_task.id,
                            &attempt.id,
                            TurnFinishOutcome::Failed {
                                kind,
                                error: err_str,
                            },
                        );
                        // Deliver queued failure event to the Party Leader since no session
                        // terminal event will fire for a synchronous start failure.
                        self.deliver_pending_leader_events(&run.id, cx);
                    }
                }
            }
        }
    }

    /// Called by `handle_event` whenever any session finishes (`SessionCompleted`, `SessionFailed`,
    /// or `SessionCancelled`).
    /// - If `session_id` belongs to an active Party Member attempt, finalizes the task turn,
    ///   dispatches newly ready tasks, and delivers queued events to the Party Leader.
    /// - If `session_id` is a Party Leader session, drains any queued events as the next
    ///   non-overlapping Leader turn.
    pub(super) fn on_quest_runtime_session_finished(
        &mut self,
        session_id: &str,
        outcome: TurnFinishOutcome,
        cx: &mut Context<Self>,
    ) {
        let succeeded = matches!(outcome, TurnFinishOutcome::Succeeded);

        // 1. Party Member attempt completion path
        if let Ok(Some((task, attempt))) = self.storage.get_active_attempt_for_session(session_id) {
            match self
                .storage
                .finalize_task_turn(&task.id, &attempt.id, outcome)
            {
                Ok((run, _updated_task)) => {
                    if run.status == QuestRunStatus::Running {
                        self.dispatch_ready_quest_tasks(&run.id, cx);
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

        // 2. Party Leader turn completion path: acknowledge delivered events ONLY on Succeeded,
        //    and resolve Quest from SQLite so project switches never orphan pending events.
        //    If an unrelated manual Leader turn failed/cancelled, still drain queued events.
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
        if let Ok(Some((quest_id, project_id))) = self.storage.get_quest_by_leader_session(session_id)
        {
            if let Ok(Some(run)) = self.storage.get_latest_quest_run(&quest_id, &project_id) {
                if run.status == QuestRunStatus::Running {
                    self.dispatch_ready_quest_tasks(&run.id, cx);
                }
                if should_drain_leader_queue {
                    self.deliver_pending_leader_events(&run.id, cx);
                }
                self.refresh_active_quest_state();
            }
        }

        // 3. Any session finishing frees a global concurrency slot: retry all deferred runs
        //    across all projects (independent of the currently selected UI project).
        self.retry_deferred_quest_dispatches(cx);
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
            let _ = cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    this.quest_ui.deferred_retry_scheduled = false;
                    this.retry_deferred_quest_dispatches(cx);
                });
            });
        })
        .detach();
    }

    fn retry_deferred_quest_dispatches(&mut self, cx: &mut Context<Self>) {
        if self.quest_ui.deferred_dispatch_runs.is_empty() {
            return;
        }
        let pending_runs = std::mem::take(&mut self.quest_ui.deferred_dispatch_runs);
        for rid in pending_runs {
            self.dispatch_ready_quest_tasks(&rid, cx);
            self.deliver_pending_leader_events(&rid, cx);
        }
        self.refresh_active_quest_state();
        cx.notify();
    }

    /// Delivers queued [`same_core::LeaderEvent`]s to the Quest's Party Leader session if it is
    /// currently idle. If the Leader is busy, events remain durably queued until its turn ends.
    pub(super) fn deliver_pending_leader_events(
        &mut self,
        run_id: &str,
        cx: &mut Context<Self>,
    ) {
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
                if !self
                    .quest_ui
                    .deferred_dispatch_runs
                    .iter()
                    .any(|id| id == &run.id)
                {
                    self.quest_ui.deferred_dispatch_runs.push(run.id.clone());
                }
                self.schedule_deferred_dispatch_retry(cx);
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
        let Some(provider) = self
            .config
            .find_provider(&leader_session.provider_id)
            .filter(|p| p.enabled)
            .cloned()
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
        // project switches cannot drop ReadOnly restrictions or point to the wrong checkout.
        let persisted_leader_wd = self
            .storage
            .get_session_workdir(&leader_sid)
            .ok()
            .flatten();
        let leader_wd_read_only = persisted_leader_wd
            .as_ref()
            .is_some_and(|w| w.mode == WorkdirMode::ReadOnly);
        let quest_ctx = same_core::QuestContextBuilder::build_leader_context(
            &quest,
            latest_plan.as_ref(),
            &questions,
            leader_wd_read_only,
        );
        let full_prompt = format!("{quest_ctx}\n\n{event_prompt}");

        let cwd = persisted_leader_wd
            .as_ref()
            .filter(|w| !w.path.is_empty())
            .map(|w| PathBuf::from(&w.path))
            .unwrap_or_else(|| PathBuf::from(&project.workdir));
        let norm_workdir = simplify_path(&cwd.to_string_lossy());
        let (exec, exec_key) = self.quest_exec_pref_for_project(&project.workdir);

        let user_msg = Message {
            id: Uuid::new_v4().to_string(),
            session_id: leader_sid.clone(),
            role: MessageRole::User,
            content: format!(
                "[Quest Runtime Update: {} event(s)]",
                pending.len()
            ),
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
            },
        );
        let mut draft = LiveDraft::new();
        draft.exec_context = self.exec_label();
        self.live_drafts.insert(leader_sid.clone(), draft);

        let proj_mem_enabled = self.config.memory.is_project_enabled(&project.id);
        let global_mem_enabled = self
            .config
            .memory
            .is_global_enabled_for_project(&project.id);

        let start_res = self.agent_manager.try_start_prompt(PromptRequest {
            session_id: leader_sid.clone(),
            external_session_id: None,
            provider,
            model: leader_session.model.clone(),
            effort: leader_session.effort.clone(),
            cwd,
            prompt: full_prompt,
            attachments: Vec::new(),
            exec,
            mode: ApprovalMode::Plan,
            read_only: true,
            fallback_handoff_prompt: None,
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
                storage: self.storage.clone(),
                db_path: self.paths.db_file.clone(),
                workspace_id: Some(project.workspace_id.clone()),
                project_id: Some(project.id.clone()),
                quest_id: Some(quest.id.clone()),
                native_mcp_enabled: true,
                native_role: same_mcp::NativeMcpRole::PartyLeader,
                allow_project_memory: proj_mem_enabled,
                allow_personal_memory_read: global_mem_enabled,
                allow_quest_planning_mutations: !leader_wd_read_only,
                task_id: None,
                attempt_id: None,
                allow_task_reporting_in_read_only: false,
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
                    if !self
                        .quest_ui
                        .deferred_dispatch_runs
                        .iter()
                        .any(|id| id == &run.id)
                    {
                        self.quest_ui.deferred_dispatch_runs.push(run.id.clone());
                    }
                    self.schedule_deferred_dispatch_retry(cx);
                } else {
                    self.logs.push(format!(
                        "[quest-runtime] failed to deliver leader events for quest '{}': {err_str}",
                        quest.id
                    ));
                }
            }
        }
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
    ) -> Result<same_core::ProviderConfig, String> {
        if let Some(pid) = member
            .provider_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return self
                .config
                .find_provider(pid)
                .filter(|p| p.enabled)
                .cloned()
                .ok_or_else(|| {
                    format!(
                        "Approved provider '{}' for member '{}' is disabled or unavailable; re-enable it or approve a revised plan.",
                        pid, member.name
                    )
                });
        }
        self.config
            .find_provider(&self.config.default_provider_id)
            .filter(|p| p.enabled)
            .cloned()
            .or_else(|| self.config.providers.iter().find(|p| p.enabled).cloned())
            .ok_or_else(|| {
                format!(
                    "No enabled provider available for member '{}'",
                    member.name
                )
            })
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

#[allow(dead_code)]
fn _path_exists(p: &str) -> bool {
    Path::new(p).exists()
}
