use crate::context::ContextManager;
use crate::models::{ApprovalMode, QuestStatus};
use crate::quest::{QuestPlan, QuestPlanStatus};
use crate::runtime::{
    evaluate_dag_schedule, instantiate_run_entities, LeaderEvent, LeaderEventKind,
    PartyMemberRuntime, PartyMemberStatus, QuestRun, QuestRunStatus, QuestTaskRuntime,
    QuestTaskStatus, TaskArtifact, TaskAttempt, TaskAttemptStatus, TaskFailureKind,
    TurnFinishOutcome,
};
use crate::storage::Storage;
use anyhow::{bail, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use uuid::Uuid;

impl Storage {
    /// Starts a new [`QuestRun`] from an immutable approved [`QuestPlan`] revision.
    /// - Re-verifies Quest approval state, plan ID/revision, and absence of pending proposals.
    /// - Prevents concurrent active runs (`running` / `pausing` / `paused`) on the same Quest.
    /// - Instantiates `party_members` and `quest_tasks` and transitions the Quest to `Running`.
    #[allow(clippy::too_many_arguments)]
    pub fn start_quest_run(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        expected_plan_id: &str,
        expected_revision: i64,
        base_commit: Option<String>,
        max_concurrency: usize,
        max_retries: u32,
    ) -> Result<(QuestRun, Vec<PartyMemberRuntime>, Vec<QuestTaskRuntime>)> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let (proj_id, quest_status_str, approved_plan_id): (String, String, Option<String>) = tx
            .query_row(
                "SELECT project_id, status, approved_plan_id FROM quests WHERE id = ?1",
                params![quest_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("Quest '{quest_id}' not found"))?;

        if proj_id != expected_project_id {
            bail!("Quest '{quest_id}' does not belong to the active project");
        }
        let quest_status = QuestStatus::from_str(&quest_status_str);
        if quest_status != QuestStatus::Approved {
            bail!(
                "Quest '{quest_id}' cannot start execution from status '{}' (must be 'approved')",
                quest_status.as_str()
            );
        }
        if approved_plan_id.as_deref() != Some(expected_plan_id) {
            bail!(
                "Approved plan mismatch for quest '{quest_id}': expected '{expected_plan_id}', found {:?}",
                approved_plan_id
            );
        }

        let active_runs: i64 = tx.query_row(
            "SELECT COUNT(*) FROM quest_runs
             WHERE quest_id = ?1 AND status IN ('running', 'pausing', 'paused')",
            params![quest_id],
            |r| r.get(0),
        )?;
        if active_runs > 0 {
            bail!("Quest '{quest_id}' already has an active run");
        }

        let pending_proposals: i64 = tx.query_row(
            "SELECT COUNT(*) FROM quest_plans
             WHERE quest_id = ?1 AND status IN ('draft', 'proposed')",
            params![quest_id],
            |r| r.get(0),
        )?;
        if pending_proposals > 0 {
            bail!("Quest '{quest_id}' has a pending replacement plan awaiting approval");
        }

        let plan: QuestPlan = tx
            .query_row(
                "SELECT id, quest_id, revision, status, summary,
                        party_members_json, tasks_json, created_by_session_id,
                        approved_at, created_at, updated_at
                 FROM quest_plans WHERE id = ?1 AND quest_id = ?2",
                params![expected_plan_id, quest_id],
                row_to_plan_local,
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("Approved plan '{expected_plan_id}' not found"))?;

        if plan.status != QuestPlanStatus::Approved {
            bail!(
                "Plan '{}' is not approved (status='{}')",
                plan.id,
                plan.status.as_str()
            );
        }
        if plan.revision != expected_revision {
            bail!(
                "Plan revision mismatch: plan '{}' is at v{}, expected v{}",
                plan.id,
                plan.revision,
                expected_revision
            );
        }

        let now = Utc::now();
        let run = QuestRun {
            id: Uuid::new_v4().to_string(),
            quest_id: quest_id.to_string(),
            plan_id: plan.id.clone(),
            plan_revision: plan.revision,
            status: QuestRunStatus::Running,
            base_commit: base_commit
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            max_concurrency: max_concurrency.clamp(1, 16),
            max_retries: max_retries.min(10),
            leader_summary: None,
            started_at: now,
            finished_at: None,
            updated_at: now,
        };

        tx.execute(
            "INSERT INTO quest_runs (
                id, quest_id, plan_id, plan_revision, status, base_commit,
                max_concurrency, max_retries, leader_summary, started_at, finished_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                run.id,
                run.quest_id,
                run.plan_id,
                run.plan_revision,
                run.status.as_str(),
                run.base_commit,
                run.max_concurrency as i64,
                run.max_retries as i64,
                run.leader_summary,
                run.started_at.to_rfc3339(),
                run.finished_at.map(|t| t.to_rfc3339()),
                run.updated_at.to_rfc3339(),
            ],
        )?;

        let (members, tasks) = instantiate_run_entities(&run.id, &plan, run.max_retries, now);
        for m in &members {
            tx.execute(
                "INSERT INTO party_members (
                    id, run_id, quest_id, planned_member_id, name, role, description,
                    provider_id, model, skills_json, approval_mode, constraints_json,
                    session_id, workdir_path, branch_name, is_worktree,
                    current_task_id, current_attempt_id, status, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
                params![
                    m.id,
                    m.run_id,
                    m.quest_id,
                    m.planned_member_id,
                    m.name,
                    m.role,
                    m.description,
                    m.provider_id,
                    m.model,
                    serde_json::to_string(&m.skills)?,
                    m.approval_mode.map(|am| am.as_str()),
                    serde_json::to_string(&m.constraints)?,
                    m.session_id,
                    m.workdir_path,
                    m.branch_name,
                    m.is_worktree as i64,
                    m.current_task_id,
                    m.current_attempt_id,
                    m.status.as_str(),
                    m.updated_at.to_rfc3339(),
                ],
            )?;
        }

        for t in &tasks {
            tx.execute(
                "INSERT INTO quest_tasks (
                    id, run_id, quest_id, planned_task_id, title, description,
                    assigned_party_member_id, depends_on_json, can_run_parallel,
                    acceptance_criteria_json, status, active_attempt_id, attempt_count,
                    max_retries, result_summary, artifacts_json, progress_notes_json,
                    blocker_reason, failure_kind, error, started_at, finished_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23)",
                params![
                    t.id,
                    t.run_id,
                    t.quest_id,
                    t.planned_task_id,
                    t.title,
                    t.description,
                    t.assigned_party_member_id,
                    serde_json::to_string(&t.depends_on)?,
                    t.can_run_parallel as i64,
                    serde_json::to_string(&t.acceptance_criteria)?,
                    t.status.as_str(),
                    t.active_attempt_id,
                    t.attempt_count as i64,
                    t.max_retries as i64,
                    t.result_summary,
                    serde_json::to_string(&t.artifacts)?,
                    serde_json::to_string(&t.progress_notes)?,
                    t.blocker_reason,
                    t.failure_kind.map(|f| f.as_str()),
                    t.error,
                    t.started_at.map(|d| d.to_rfc3339()),
                    t.finished_at.map(|d| d.to_rfc3339()),
                    t.updated_at.to_rfc3339(),
                ],
            )?;
        }

        tx.execute(
            "UPDATE quests SET status = 'running', updated_at = ?2 WHERE id = ?1",
            params![quest_id, now.to_rfc3339()],
        )?;
        tx.commit()?;
        Ok((run, members, tasks))
    }

    pub fn get_quest_run(&self, run_id: &str) -> Result<Option<QuestRun>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, quest_id, plan_id, plan_revision, status, base_commit,
                    max_concurrency, max_retries, leader_summary, started_at, finished_at, updated_at
             FROM quest_runs WHERE id = ?1",
            params![run_id],
            row_to_quest_run,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn get_latest_quest_run(
        &self,
        quest_id: &str,
        expected_project_id: &str,
    ) -> Result<Option<QuestRun>> {
        if self.get_quest_scoped(quest_id, expected_project_id)?.is_none() {
            return Ok(None);
        }
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, quest_id, plan_id, plan_revision, status, base_commit,
                    max_concurrency, max_retries, leader_summary, started_at, finished_at, updated_at
             FROM quest_runs WHERE quest_id = ?1
             ORDER BY started_at DESC LIMIT 1",
            params![quest_id],
            row_to_quest_run,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_party_members(&self, run_id: &str) -> Result<Vec<PartyMemberRuntime>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, run_id, quest_id, planned_member_id, name, role, description,
                    provider_id, model, skills_json, approval_mode, constraints_json,
                    session_id, workdir_path, branch_name, is_worktree,
                    current_task_id, current_attempt_id, status, updated_at
             FROM party_members WHERE run_id = ?1
             ORDER BY rowid ASC",
        )?;
        let rows = stmt.query_map(params![run_id], row_to_party_member)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn list_quest_tasks(&self, run_id: &str) -> Result<Vec<QuestTaskRuntime>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, run_id, quest_id, planned_task_id, title, description,
                    assigned_party_member_id, depends_on_json, can_run_parallel,
                    acceptance_criteria_json, status, active_attempt_id, attempt_count,
                    max_retries, result_summary, artifacts_json, progress_notes_json,
                    blocker_reason, failure_kind, error, started_at, finished_at, updated_at
             FROM quest_tasks WHERE run_id = ?1
             ORDER BY rowid ASC",
        )?;
        let rows = stmt.query_map(params![run_id], row_to_quest_task)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn list_task_attempts(&self, run_id: &str) -> Result<Vec<TaskAttempt>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, task_id, run_id, party_member_id, session_id, attempt_number,
                    status, workdir_path, branch_name, commit_sha, result_summary,
                    error, failure_kind, started_at, finished_at
             FROM task_attempts WHERE run_id = ?1
             ORDER BY started_at ASC",
        )?;
        let rows = stmt.query_map(params![run_id], row_to_task_attempt)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Exclusively claims a `Ready` or `Interrupted` task for execution under a new [`TaskAttempt`].
    /// Enforces `run.status == Running`, concurrency cap, `can_run_parallel`, per-member exclusivity,
    /// and retry cap inside an `IMMEDIATE` transaction so duplicate events can never double-launch a task.
    #[allow(clippy::too_many_arguments)]
    pub fn claim_task_attempt(
        &self,
        run_id: &str,
        task_id: &str,
        session_id: &str,
        workdir_path: Option<String>,
        branch_name: Option<String>,
        is_worktree: bool,
    ) -> Result<(QuestTaskRuntime, TaskAttempt, PartyMemberRuntime)> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let run: QuestRun = tx
            .query_row(
                "SELECT id, quest_id, plan_id, plan_revision, status, base_commit,
                        max_concurrency, max_retries, leader_summary, started_at, finished_at, updated_at
                 FROM quest_runs WHERE id = ?1",
                params![run_id],
                row_to_quest_run,
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("Quest run '{run_id}' not found"))?;

        if run.status != QuestRunStatus::Running {
            bail!(
                "Cannot claim task '{task_id}': run '{run_id}' is in status '{}'",
                run.status.as_str()
            );
        }

        let all_tasks = list_tasks_tx(&tx, run_id)?;
        let mut task = all_tasks
            .iter()
            .find(|t| t.id == task_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' not found in run '{run_id}'"))?;

        if task.status != QuestTaskStatus::Ready {
            bail!(
                "Task '{}' is not claimable (status='{}')",
                task.planned_task_id,
                task.status.as_str()
            );
        }
        if task.attempt_count > task.max_retries {
            bail!(
                "Task '{}' exceeded retry limit ({}/{})",
                task.planned_task_id,
                task.attempt_count,
                task.max_retries
            );
        }

        let in_flight: Vec<&QuestTaskRuntime> = all_tasks
            .iter()
            .filter(|t| t.active_attempt_id.is_some() || t.status.is_in_flight())
            .collect();
        if in_flight.iter().any(|t| !t.can_run_parallel) {
            bail!("Another non-parallel task is currently running in run '{run_id}'");
        }
        if !task.can_run_parallel && !in_flight.is_empty() {
            bail!(
                "Task '{}' is non-parallel and cannot start while {} other task(s) are running",
                task.planned_task_id,
                in_flight.len()
            );
        }
        if in_flight.len() >= run.max_concurrency.max(1) {
            bail!(
                "Run '{run_id}' reached max concurrency ({})",
                run.max_concurrency
            );
        }
        if in_flight
            .iter()
            .any(|t| t.assigned_party_member_id == task.assigned_party_member_id)
        {
            bail!(
                "Party member '{}' is already executing another task",
                task.assigned_party_member_id
            );
        }

        let mut member: PartyMemberRuntime = tx
            .query_row(
                "SELECT id, run_id, quest_id, planned_member_id, name, role, description,
                        provider_id, model, skills_json, approval_mode, constraints_json,
                        session_id, workdir_path, branch_name, is_worktree,
                        current_task_id, current_attempt_id, status, updated_at
                 FROM party_members WHERE id = ?1",
                params![task.assigned_party_member_id],
                row_to_party_member,
            )
            .optional()?
            .ok_or_else(|| {
                anyhow::anyhow!("Party member '{}' not found", task.assigned_party_member_id)
            })?;

        let now = Utc::now();
        let max_attempt_num: i64 = tx.query_row(
            "SELECT COALESCE(MAX(attempt_number), 0) FROM task_attempts WHERE task_id = ?1",
            params![task.id],
            |r| r.get(0),
        )?;
        let next_attempt_num = (max_attempt_num.max(0) as u32) + 1;
        let next_budget_used = task.attempt_count + 1;
        let attempt = TaskAttempt {
            id: Uuid::new_v4().to_string(),
            task_id: task.id.clone(),
            run_id: run_id.to_string(),
            party_member_id: member.id.clone(),
            session_id: session_id.to_string(),
            attempt_number: next_attempt_num,
            status: TaskAttemptStatus::Running,
            workdir_path: workdir_path.clone(),
            branch_name: branch_name.clone(),
            commit_sha: None,
            result_summary: None,
            error: None,
            failure_kind: None,
            started_at: now,
            finished_at: None,
        };

        tx.execute(
            "INSERT INTO task_attempts (
                id, task_id, run_id, party_member_id, session_id, attempt_number,
                status, workdir_path, branch_name, commit_sha, result_summary,
                error, failure_kind, started_at, finished_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                attempt.id,
                attempt.task_id,
                attempt.run_id,
                attempt.party_member_id,
                attempt.session_id,
                attempt.attempt_number as i64,
                attempt.status.as_str(),
                attempt.workdir_path,
                attempt.branch_name,
                attempt.commit_sha,
                attempt.result_summary,
                attempt.error,
                attempt.failure_kind.map(|f| f.as_str()),
                attempt.started_at.to_rfc3339(),
                attempt.finished_at.map(|d| d.to_rfc3339()),
            ],
        )?;

        task.status = QuestTaskStatus::Running;
        task.active_attempt_id = Some(attempt.id.clone());
        task.attempt_count = next_budget_used;
        task.result_summary = None;
        task.artifacts.clear();
        task.blocker_reason = None;
        task.error = None;
        task.failure_kind = None;
        if task.started_at.is_none() {
            task.started_at = Some(now);
        }
        task.updated_at = now;

        tx.execute(
            "UPDATE quest_tasks
             SET status = 'running', active_attempt_id = ?2, attempt_count = ?3,
                 result_summary = NULL, artifacts_json = '[]',
                 blocker_reason = NULL, error = NULL, failure_kind = NULL,
                 started_at = COALESCE(started_at, ?4), updated_at = ?4
             WHERE id = ?1",
            params![task.id, task.active_attempt_id, task.attempt_count as i64, now.to_rfc3339()],
        )?;

        member.session_id = Some(session_id.to_string());
        if workdir_path.is_some() {
            member.workdir_path = workdir_path;
        }
        if branch_name.is_some() {
            member.branch_name = branch_name;
        }
        member.is_worktree = is_worktree || member.is_worktree;
        member.current_task_id = Some(task.id.clone());
        member.current_attempt_id = Some(attempt.id.clone());
        member.status = PartyMemberStatus::Working;
        member.updated_at = now;

        tx.execute(
            "UPDATE party_members
             SET session_id = ?2, workdir_path = ?3, branch_name = ?4, is_worktree = ?5,
                 current_task_id = ?6, current_attempt_id = ?7, status = 'working', updated_at = ?8
             WHERE id = ?1",
            params![
                member.id,
                member.session_id,
                member.workdir_path,
                member.branch_name,
                member.is_worktree as i64,
                member.current_task_id,
                member.current_attempt_id,
                now.to_rfc3339(),
            ],
        )?;

        tx.commit()?;
        Ok((task, attempt, member))
    }

    /// Releases a freshly claimed attempt back to `Ready` when the agent manager rejects
    /// admission due to temporary capacity limits (so the task is deferred, not failed).
    pub fn release_claimed_attempt_as_ready(&self, task_id: &str, attempt_id: &str) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (active_aid, member_id, attempt_cnt): (Option<String>, String, i64) = tx
            .query_row(
                "SELECT active_attempt_id, assigned_party_member_id, attempt_count
                 FROM quest_tasks WHERE id = ?1",
                params![task_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' not found"))?;
        if active_aid.as_deref() != Some(attempt_id) {
            return Ok(());
        }
        let now = Utc::now().to_rfc3339();
        tx.execute("DELETE FROM task_attempts WHERE id = ?1", params![attempt_id])?;
        tx.execute(
            "UPDATE quest_tasks
             SET status = 'ready', active_attempt_id = NULL,
                 attempt_count = ?2, updated_at = ?3
             WHERE id = ?1",
            params![task_id, (attempt_cnt - 1).max(0), now],
        )?;
        tx.execute(
            "UPDATE party_members
             SET current_task_id = NULL, current_attempt_id = NULL, status = 'idle', updated_at = ?2
             WHERE id = ?1",
            params![member_id, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Looks up the currently active `(task, attempt)` bound to `session_id`, if any.
    /// Uses `quest_tasks.active_attempt_id` as the source of truth so attempts that reported
    /// `blocked` remain finalizable until their provider turn actually exits.
    pub fn get_active_attempt_for_session(
        &self,
        session_id: &str,
    ) -> Result<Option<(QuestTaskRuntime, TaskAttempt)>> {
        let conn = self.conn.lock().unwrap();
        let attempt: Option<TaskAttempt> = conn
            .query_row(
                "SELECT a.id, a.task_id, a.run_id, a.party_member_id, a.session_id, a.attempt_number,
                        a.status, a.workdir_path, a.branch_name, a.commit_sha, a.result_summary,
                        a.error, a.failure_kind, a.started_at, a.finished_at
                 FROM task_attempts a
                 JOIN quest_tasks t ON t.active_attempt_id = a.id
                 WHERE a.session_id = ?1
                 ORDER BY a.started_at DESC LIMIT 1",
                params![session_id],
                row_to_task_attempt,
            )
            .optional()?;
        let Some(attempt) = attempt else {
            return Ok(None);
        };
        let task: Option<QuestTaskRuntime> = conn
            .query_row(
                "SELECT id, run_id, quest_id, planned_task_id, title, description,
                        assigned_party_member_id, depends_on_json, can_run_parallel,
                        acceptance_criteria_json, status, active_attempt_id, attempt_count,
                        max_retries, result_summary, artifacts_json, progress_notes_json,
                        blocker_reason, failure_kind, error, started_at, finished_at, updated_at
                 FROM quest_tasks WHERE id = ?1",
                params![attempt.task_id],
                row_to_quest_task,
            )
            .optional()?;
        Ok(task.map(|t| (t, attempt)))
    }

    /// Reads a task and its completed prerequisite tasks (for `task_get` MCP tool).
    /// Strictly verifies project boundary, active attempt ownership, and session ownership.
    pub fn get_task_scoped_for_member(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_session_id: &str,
        acting_attempt_id: &str,
    ) -> Result<(
        QuestTaskRuntime,
        TaskAttempt,
        Vec<QuestTaskRuntime>,
        Vec<PartyMemberRuntime>,
    )> {
        let conn = self.conn.lock().unwrap();
        let (task, attempt) = verify_active_member_attempt(
            &conn,
            task_id,
            expected_project_id,
            acting_session_id,
            acting_attempt_id,
            false,
        )?;
        let all_tasks = list_tasks_conn(&conn, &task.run_id)?;
        let prereqs: Vec<QuestTaskRuntime> = all_tasks
            .into_iter()
            .filter(|t| task.depends_on.contains(&t.planned_task_id))
            .collect();
        let members = list_members_conn(&conn, &task.run_id)?;
        Ok((task, attempt, prereqs, members))
    }

    /// Records progress note and/or artifacts for the active task attempt.
    /// Permitted even for Read Only Party Members on their own active task attempt.
    pub fn record_task_progress(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_session_id: &str,
        acting_attempt_id: &str,
        note: &str,
        artifacts: Vec<TaskArtifact>,
    ) -> Result<QuestTaskRuntime> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (mut task, _attempt) = verify_active_member_attempt(
            &tx,
            task_id,
            expected_project_id,
            acting_session_id,
            acting_attempt_id,
            true,
        )?;

        let clean_note = ContextManager::sanitize_text(note.trim());
        if !clean_note.is_empty() {
            task.progress_notes.push(clean_note);
        }
        for art in artifacts {
            let clean = art.sanitized();
            if !clean.label.is_empty() || !clean.value.is_empty() {
                task.artifacts.push(clean);
            }
        }
        let now = Utc::now();
        task.updated_at = now;
        tx.execute(
            "UPDATE quest_tasks
             SET progress_notes_json = ?2, artifacts_json = ?3, updated_at = ?4
             WHERE id = ?1",
            params![
                task.id,
                serde_json::to_string(&task.progress_notes)?,
                serde_json::to_string(&task.artifacts)?,
                now.to_rfc3339(),
            ],
        )?;
        tx.commit()?;
        Ok(task)
    }

    /// Records an explicit completion report (`task_complete`) from a Party Member.
    /// Transitions the task/attempt to `CompletionReported` — NOT yet `Completed`!
    /// Downstream dependencies remain locked until Runtime confirms clean turn exit via
    /// [`Self::finalize_task_turn`].
    #[allow(clippy::too_many_arguments)]
    pub fn report_task_completion(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_session_id: &str,
        acting_attempt_id: &str,
        result_summary: &str,
        artifacts: Vec<TaskArtifact>,
        commit_sha: Option<String>,
    ) -> Result<QuestTaskRuntime> {
        let clean_summary = ContextManager::sanitize_text(result_summary.trim());
        if clean_summary.is_empty() {
            bail!("Argument 'result_summary' must be non-empty");
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (mut task, attempt) = verify_active_member_attempt(
            &tx,
            task_id,
            expected_project_id,
            acting_session_id,
            acting_attempt_id,
            true,
        )?;

        for art in artifacts {
            let clean = art.sanitized();
            if !clean.label.is_empty() || !clean.value.is_empty() {
                task.artifacts.push(clean);
            }
        }
        let now = Utc::now();
        task.status = QuestTaskStatus::CompletionReported;
        task.result_summary = Some(clean_summary.clone());
        task.updated_at = now;

        tx.execute(
            "UPDATE quest_tasks
             SET status = 'completion_reported', result_summary = ?2,
                 artifacts_json = ?3, updated_at = ?4
             WHERE id = ?1",
            params![
                task.id,
                task.result_summary,
                serde_json::to_string(&task.artifacts)?,
                now.to_rfc3339(),
            ],
        )?;
        tx.execute(
            "UPDATE task_attempts
             SET status = 'completion_reported', result_summary = ?2,
                 commit_sha = COALESCE(?3, commit_sha)
             WHERE id = ?1",
            params![
                attempt.id,
                clean_summary,
                commit_sha
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            ],
        )?;
        tx.commit()?;
        Ok(task)
    }

    /// Records a blocker report (`task_report_blocked`) from a Party Member and enqueues a
    /// [`LeaderEventKind::TaskBlocked`] event for the Party Leader.
    pub fn report_task_blocked(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_session_id: &str,
        acting_attempt_id: &str,
        reason: &str,
        artifacts: Vec<TaskArtifact>,
    ) -> Result<QuestTaskRuntime> {
        let clean_reason = ContextManager::sanitize_text(reason.trim());
        if clean_reason.is_empty() {
            bail!("Argument 'reason' must be non-empty");
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (mut task, attempt) = verify_active_member_attempt(
            &tx,
            task_id,
            expected_project_id,
            acting_session_id,
            acting_attempt_id,
            true,
        )?;

        for art in artifacts {
            let clean = art.sanitized();
            if !clean.label.is_empty() || !clean.value.is_empty() {
                task.artifacts.push(clean);
            }
        }
        let now = Utc::now();
        task.status = QuestTaskStatus::Blocked;
        task.blocker_reason = Some(clean_reason.clone());
        task.updated_at = now;

        tx.execute(
            "UPDATE quest_tasks
             SET status = 'blocked', blocker_reason = ?2,
                 artifacts_json = ?3, updated_at = ?4
             WHERE id = ?1",
            params![
                task.id,
                task.blocker_reason,
                serde_json::to_string(&task.artifacts)?,
                now.to_rfc3339(),
            ],
        )?;
        tx.execute(
            "UPDATE task_attempts SET status = 'blocked', error = ?2 WHERE id = ?1",
            params![attempt.id, clean_reason],
        )?;
        tx.execute(
            "UPDATE party_members SET status = 'blocked', updated_at = ?2 WHERE id = ?1",
            params![task.assigned_party_member_id, now.to_rfc3339()],
        )?;
        insert_leader_event_tx(
            &tx,
            &task.run_id,
            &task.quest_id,
            LeaderEventKind::TaskBlocked,
            Some(&task.id),
            &format!(
                "Task [{}] '{}' reported blocked: {}",
                task.planned_task_id, task.title, clean_reason
            ),
            now,
        )?;
        tx.commit()?;
        Ok(task)
    }

    /// Finalizes a task's active turn when the provider session finishes (`Succeeded`, `Failed`,
    /// or `Cancelled`).
    /// - Only confirms `Completed` when `outcome == Succeeded` AND the member explicitly called
    ///   `task_complete` (`CompletionReported`).
    /// - Marks tasks that ended without `task_complete` as `Blocked`.
    /// - Never promotes `CompletionReported` to `Completed` if the turn ended in `Failed`.
    /// - Evaluates DAG dependencies, propagates failure blocks, checks `AllTasksCompleted`,
    ///   and completes `Pausing -> Paused` once all in-flight turns have stopped.
    pub fn finalize_task_turn(
        &self,
        task_id: &str,
        attempt_id: &str,
        outcome: TurnFinishOutcome,
    ) -> Result<(QuestRun, QuestTaskRuntime)> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let mut task: QuestTaskRuntime = tx
            .query_row(
                "SELECT id, run_id, quest_id, planned_task_id, title, description,
                        assigned_party_member_id, depends_on_json, can_run_parallel,
                        acceptance_criteria_json, status, active_attempt_id, attempt_count,
                        max_retries, result_summary, artifacts_json, progress_notes_json,
                        blocker_reason, failure_kind, error, started_at, finished_at, updated_at
                 FROM quest_tasks WHERE id = ?1",
                params![task_id],
                row_to_quest_task,
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' not found"))?;

        if task.active_attempt_id.as_deref() != Some(attempt_id) {
            bail!(
                "Attempt '{attempt_id}' is not the active attempt for task '{}' (current={:?})",
                task.planned_task_id,
                task.active_attempt_id
            );
        }

        let mut run: QuestRun = tx
            .query_row(
                "SELECT id, quest_id, plan_id, plan_revision, status, base_commit,
                        max_concurrency, max_retries, leader_summary, started_at, finished_at, updated_at
                 FROM quest_runs WHERE id = ?1",
                params![task.run_id],
                row_to_quest_run,
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("Quest run '{}' not found", task.run_id))?;

        let now = Utc::now();
        let (next_task_status, next_attempt_status, next_member_status) = match outcome {
            TurnFinishOutcome::Succeeded => match task.status {
                QuestTaskStatus::CompletionReported => {
                    insert_leader_event_tx(
                        &tx,
                        &run.id,
                        &task.quest_id,
                        LeaderEventKind::TaskCompleted,
                        Some(&task.id),
                        &format!(
                            "Task [{}] '{}' completed: {}",
                            task.planned_task_id,
                            task.title,
                            task.result_summary.as_deref().unwrap_or("")
                        ),
                        now,
                    )?;
                    (
                        QuestTaskStatus::Completed,
                        TaskAttemptStatus::Completed,
                        PartyMemberStatus::Idle,
                    )
                }
                QuestTaskStatus::Blocked => (
                    QuestTaskStatus::Blocked,
                    TaskAttemptStatus::Blocked,
                    PartyMemberStatus::Blocked,
                ),
                _ => {
                    // Session ended without an explicit `task_complete` report -> Blocked!
                    let reason =
                        "Session turn ended without an explicit task_complete report".to_string();
                    task.blocker_reason = Some(reason.clone());
                    insert_leader_event_tx(
                        &tx,
                        &run.id,
                        &task.quest_id,
                        LeaderEventKind::TaskBlocked,
                        Some(&task.id),
                        &format!(
                            "Task [{}] '{}' ended turn without calling task_complete",
                            task.planned_task_id, task.title
                        ),
                        now,
                    )?;
                    (
                        QuestTaskStatus::Blocked,
                        TaskAttemptStatus::Blocked,
                        PartyMemberStatus::Blocked,
                    )
                }
            },
            TurnFinishOutcome::Failed { kind, error } => {
                let clean_err = ContextManager::sanitize_text(error.trim());
                task.failure_kind = Some(kind);
                task.error = Some(clean_err.clone());
                insert_leader_event_tx(
                    &tx,
                    &run.id,
                    &task.quest_id,
                    LeaderEventKind::TaskFailed,
                    Some(&task.id),
                    &format!(
                        "Task [{}] '{}' failed ({}): {}",
                        task.planned_task_id,
                        task.title,
                        kind.as_str(),
                        clean_err
                    ),
                    now,
                )?;
                (
                    QuestTaskStatus::Failed,
                    TaskAttemptStatus::Failed,
                    PartyMemberStatus::Failed,
                )
            }
            TurnFinishOutcome::Cancelled => {
                // Distinguish interruption from Pending or Completed.
                // Do not charge pause/stop interruptions against the task's retry cap.
                task.attempt_count = task.attempt_count.saturating_sub(1);
                task.failure_kind = Some(TaskFailureKind::Cancelled);
                insert_leader_event_tx(
                    &tx,
                    &run.id,
                    &task.quest_id,
                    LeaderEventKind::RunInterrupted,
                    Some(&task.id),
                    &format!(
                        "Task [{}] '{}' was interrupted before completion",
                        task.planned_task_id, task.title
                    ),
                    now,
                )?;
                (
                    QuestTaskStatus::Interrupted,
                    TaskAttemptStatus::Interrupted,
                    PartyMemberStatus::Paused,
                )
            }
        };

        task.status = next_task_status;
        task.active_attempt_id = None;
        if matches!(
            next_task_status,
            QuestTaskStatus::Completed | QuestTaskStatus::Failed | QuestTaskStatus::Cancelled
        ) {
            task.finished_at = Some(now);
        }
        task.updated_at = now;

        tx.execute(
            "UPDATE quest_tasks
             SET status = ?2, active_attempt_id = NULL, attempt_count = ?3, blocker_reason = ?4,
                 failure_kind = ?5, error = ?6, finished_at = ?7, updated_at = ?8
             WHERE id = ?1",
            params![
                task.id,
                task.status.as_str(),
                task.attempt_count as i64,
                task.blocker_reason,
                task.failure_kind.map(|f| f.as_str()),
                task.error,
                task.finished_at.map(|d| d.to_rfc3339()),
                now.to_rfc3339(),
            ],
        )?;

        tx.execute(
            "UPDATE task_attempts
             SET status = ?2, error = COALESCE(?3, error),
                 failure_kind = COALESCE(?4, failure_kind), finished_at = ?5
             WHERE id = ?1",
            params![
                attempt_id,
                next_attempt_status.as_str(),
                task.error,
                task.failure_kind.map(|f| f.as_str()),
                now.to_rfc3339(),
            ],
        )?;

        tx.execute(
            "UPDATE party_members
             SET current_task_id = NULL, current_attempt_id = NULL, status = ?2, updated_at = ?3
             WHERE id = ?1",
            params![
                task.assigned_party_member_id,
                next_member_status.as_str(),
                now.to_rfc3339(),
            ],
        )?;

        // Re-evaluate DAG schedule across the entire run.
        let all_tasks = list_tasks_tx(&tx, &run.id)?;
        let eval = evaluate_dag_schedule(&all_tasks);
        for ready_id in &eval.promote_to_ready {
            tx.execute(
                "UPDATE quest_tasks SET status = 'ready', updated_at = ?2 WHERE id = ?1",
                params![ready_id, now.to_rfc3339()],
            )?;
        }
        for (blocked_id, reason) in &eval.block_due_to_deps {
            tx.execute(
                "UPDATE quest_tasks
                 SET status = 'blocked', blocker_reason = ?2, updated_at = ?3
                 WHERE id = ?1",
                params![blocked_id, reason, now.to_rfc3339()],
            )?;
            insert_leader_event_tx(
                &tx,
                &run.id,
                &run.quest_id,
                LeaderEventKind::TaskBlocked,
                Some(blocked_id),
                reason,
                now,
            )?;
        }

        if eval.all_tasks_completed {
            let already_queued: i64 = tx.query_row(
                "SELECT COUNT(*) FROM quest_leader_events
                 WHERE run_id = ?1 AND kind = 'all_tasks_completed'",
                params![run.id],
                |r| r.get(0),
            )?;
            if already_queued == 0 {
                insert_leader_event_tx(
                    &tx,
                    &run.id,
                    &run.quest_id,
                    LeaderEventKind::AllTasksCompleted,
                    None,
                    "All planned tasks have completed. Party Leader should verify results against Quest success criteria.",
                    now,
                )?;
            }
        }

        // Complete `Pausing -> Paused` transition only after all active turns have stopped.
        if run.status == QuestRunStatus::Pausing {
            let remaining_in_flight = all_tasks
                .iter()
                .filter(|t| t.active_attempt_id.is_some() || t.status.is_in_flight())
                .count();
            if remaining_in_flight == 0 {
                run.status = QuestRunStatus::Paused;
                run.updated_at = now;
                tx.execute(
                    "UPDATE quest_runs SET status = 'paused', updated_at = ?2 WHERE id = ?1",
                    params![run.id, now.to_rfc3339()],
                )?;
                tx.execute(
                    "UPDATE quests SET status = 'paused', updated_at = ?2 WHERE id = ?1",
                    params![run.quest_id, now.to_rfc3339()],
                )?;
                insert_leader_event_tx(
                    &tx,
                    &run.id,
                    &run.quest_id,
                    LeaderEventKind::RunPaused,
                    None,
                    "All running member turns stopped; Quest run is now Paused.",
                    now,
                )?;
            }
        }

        tx.commit()?;
        Ok((run, task))
    }

    /// Retries a `Failed` (or member-reported `Blocked`) task if it still has retry budget
    /// remaining (`attempt_count <= max_retries`), resetting downstream dependency blockers
    /// and re-evaluating the DAG schedule so the task becomes `Ready` for dispatch.
    pub fn retry_failed_task(
        &self,
        task_id: &str,
        expected_project_id: &str,
    ) -> Result<(QuestRun, QuestTaskRuntime)> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let task: QuestTaskRuntime = tx
            .query_row(
                "SELECT id, run_id, quest_id, planned_task_id, title, description,
                        assigned_party_member_id, depends_on_json, can_run_parallel,
                        acceptance_criteria_json, status, active_attempt_id, attempt_count,
                        max_retries, result_summary, artifacts_json, progress_notes_json,
                        blocker_reason, failure_kind, error, started_at, finished_at, updated_at
                 FROM quest_tasks WHERE id = ?1",
                params![task_id],
                row_to_quest_task,
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("quest task not found"))?;
        let run: QuestRun = tx
            .query_row(
                "SELECT id, quest_id, plan_id, plan_revision, status, base_commit,
                        max_concurrency, max_retries, leader_summary, started_at, finished_at, updated_at
                 FROM quest_runs WHERE id = ?1",
                params![task.run_id],
                row_to_quest_run,
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("quest run not found"))?;

        let quest_project_id: String = tx.query_row(
            "SELECT project_id FROM quests WHERE id = ?1",
            params![run.quest_id],
            |r| r.get(0),
        )?;
        if quest_project_id != expected_project_id {
            bail!("quest run does not belong to the active project");
        }
        if !matches!(run.status, QuestRunStatus::Running | QuestRunStatus::Paused) {
            bail!(
                "cannot retry task while quest run is in '{}' state",
                run.status.as_str()
            );
        }
        if !matches!(task.status, QuestTaskStatus::Failed | QuestTaskStatus::Blocked)
            || task.active_attempt_id.is_some()
        {
            bail!(
                "task '{}' is in '{}' state and cannot be retried",
                task.planned_task_id,
                task.status.as_str()
            );
        }
        let all_tasks_before = list_tasks_tx(&tx, &run.id)?;
        if crate::runtime::is_dependency_blocked(&task, &all_tasks_before) {
            bail!(
                "task '{}' is blocked by a failed prerequisite; retry the failed prerequisite task instead",
                task.planned_task_id
            );
        }
        if task.attempt_count > task.max_retries {
            bail!(
                "task '{}' has exhausted its retry budget ({} attempts, max_retries={})",
                task.planned_task_id,
                task.attempt_count,
                task.max_retries
            );
        }

        let now = Utc::now();
        let now_str = now.to_rfc3339();
        tx.execute(
            "UPDATE quest_tasks
             SET status = 'pending',
                 active_attempt_id = NULL,
                 result_summary = NULL,
                 artifacts_json = '[]',
                 blocker_reason = NULL,
                 failure_kind = NULL,
                 error = NULL,
                 finished_at = NULL,
                 updated_at = ?2
             WHERE id = ?1",
            params![task.id, now_str],
        )?;

        tx.execute(
            "UPDATE party_members
             SET status = 'idle', current_task_id = NULL, updated_at = ?2
             WHERE id = ?1 AND status IN ('failed', 'blocked')",
            params![task.assigned_party_member_id, now_str],
        )?;

        // Reset ONLY downstream tasks that were scheduler-blocked due to failed prerequisites
        // (never touching tasks whose latest attempt was explicitly blocked by a Party Member).
        for other in &all_tasks_before {
            if other.id == task.id || !crate::runtime::is_dependency_blocked(other, &all_tasks_before) {
                continue;
            }
            let latest_attempt_status: Option<String> = tx
                .query_row(
                    "SELECT status FROM task_attempts
                     WHERE task_id = ?1
                     ORDER BY attempt_number DESC
                     LIMIT 1",
                    params![other.id],
                    |r| r.get(0),
                )
                .optional()?;
            if latest_attempt_status.as_deref() == Some("blocked") {
                continue;
            }
            tx.execute(
                "UPDATE quest_tasks
                 SET status = 'pending', blocker_reason = NULL, updated_at = ?2
                 WHERE id = ?1",
                params![other.id, now_str],
            )?;
        }

        let all_tasks = list_tasks_tx(&tx, &run.id)?;
        let eval = evaluate_dag_schedule(&all_tasks);
        for ready_id in &eval.promote_to_ready {
            tx.execute(
                "UPDATE quest_tasks SET status = 'ready', updated_at = ?2 WHERE id = ?1",
                params![ready_id, now_str],
            )?;
        }
        for (blocked_id, reason) in &eval.block_due_to_deps {
            tx.execute(
                "UPDATE quest_tasks
                 SET status = 'blocked', blocker_reason = ?2, updated_at = ?3
                 WHERE id = ?1",
                params![blocked_id, reason, now_str],
            )?;
        }

        let updated_task: QuestTaskRuntime = tx
            .query_row(
                "SELECT id, run_id, quest_id, planned_task_id, title, description,
                        assigned_party_member_id, depends_on_json, can_run_parallel,
                        acceptance_criteria_json, status, active_attempt_id, attempt_count,
                        max_retries, result_summary, artifacts_json, progress_notes_json,
                        blocker_reason, failure_kind, error, started_at, finished_at, updated_at
                 FROM quest_tasks WHERE id = ?1",
                params![task.id],
                row_to_quest_task,
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("quest task missing after retry"))?;
        tx.commit()?;
        Ok((run, updated_task))
    }

    /// Records a non-terminal setup/dispatch error on a `Ready` task (e.g. disabled approved
    /// provider or missing worktree subdirectory) so it remains visible in the execution UI
    /// without consuming retry budget. Cleared automatically on the next successful claim.
    pub fn record_task_setup_error(&self, task_id: &str, message: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let clean = ContextManager::sanitize_text(message.trim());
        conn.execute(
            "UPDATE quest_tasks
             SET error = ?2, updated_at = ?3
             WHERE id = ?1 AND status = 'ready' AND active_attempt_id IS NULL",
            params![task_id, clean, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    /// Requests pausing an active `Running` Quest run.
    /// - Stops new task dispatches immediately by entering `Pausing`.
    /// - Transitions directly to `Paused` only if zero tasks are currently in flight;
    ///   otherwise waits for active member sessions to confirm stop via [`Self::finalize_task_turn`].
    /// Returns `(updated_run, in_flight_session_ids_to_cancel)`.
    pub fn request_pause_quest_run(
        &self,
        run_id: &str,
        expected_project_id: &str,
    ) -> Result<(QuestRun, Vec<String>)> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let mut run: QuestRun = tx
            .query_row(
                "SELECT id, quest_id, plan_id, plan_revision, status, base_commit,
                        max_concurrency, max_retries, leader_summary, started_at, finished_at, updated_at
                 FROM quest_runs WHERE id = ?1",
                params![run_id],
                row_to_quest_run,
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("Quest run '{run_id}' not found"))?;

        let proj_id: String = tx.query_row(
            "SELECT project_id FROM quests WHERE id = ?1",
            params![run.quest_id],
            |r| r.get(0),
        )?;
        if proj_id != expected_project_id {
            bail!("Quest run '{run_id}' does not belong to the active project");
        }
        if !matches!(run.status, QuestRunStatus::Running | QuestRunStatus::Pausing) {
            bail!(
                "Quest run '{run_id}' cannot be paused from status '{}'",
                run.status.as_str()
            );
        }

        let mut stmt = tx.prepare(
            "SELECT DISTINCT a.session_id
             FROM task_attempts a
             JOIN quest_tasks t ON t.active_attempt_id = a.id
             WHERE t.run_id = ?1 AND t.active_attempt_id IS NOT NULL",
        )?;
        let active_sessions: Vec<String> = stmt
            .query_map(params![run_id], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);

        let now = Utc::now();
        if active_sessions.is_empty() {
            run.status = QuestRunStatus::Paused;
            run.updated_at = now;
            tx.execute(
                "UPDATE quest_runs SET status = 'paused', updated_at = ?2 WHERE id = ?1",
                params![run.id, now.to_rfc3339()],
            )?;
            tx.execute(
                "UPDATE quests SET status = 'paused', updated_at = ?2 WHERE id = ?1",
                params![run.quest_id, now.to_rfc3339()],
            )?;
        } else {
            run.status = QuestRunStatus::Pausing;
            run.updated_at = now;
            tx.execute(
                "UPDATE quest_runs SET status = 'pausing', updated_at = ?2 WHERE id = ?1",
                params![run.id, now.to_rfc3339()],
            )?;
        }
        tx.commit()?;
        Ok((run, active_sessions))
    }

    /// Resumes a `Paused` Quest run after re-verifying the approved plan is still valid and
    /// no pending replacement proposal awaits approval.
    pub fn resume_quest_run(&self, run_id: &str, expected_project_id: &str) -> Result<QuestRun> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let mut run: QuestRun = tx
            .query_row(
                "SELECT id, quest_id, plan_id, plan_revision, status, base_commit,
                        max_concurrency, max_retries, leader_summary, started_at, finished_at, updated_at
                 FROM quest_runs WHERE id = ?1",
                params![run_id],
                row_to_quest_run,
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("Quest run '{run_id}' not found"))?;

        let (proj_id, approved_plan_id): (String, Option<String>) = tx.query_row(
            "SELECT project_id, approved_plan_id FROM quests WHERE id = ?1",
            params![run.quest_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if proj_id != expected_project_id {
            bail!("Quest run '{run_id}' does not belong to the active project");
        }
        if run.status != QuestRunStatus::Paused {
            bail!(
                "Quest run '{run_id}' cannot be resumed from status '{}'",
                run.status.as_str()
            );
        }
        if approved_plan_id.as_deref() != Some(run.plan_id.as_str()) {
            bail!(
                "Cannot resume quest run '{run_id}': approved plan '{}' is no longer active",
                run.plan_id
            );
        }
        let pending_proposals: i64 = tx.query_row(
            "SELECT COUNT(*) FROM quest_plans
             WHERE quest_id = ?1 AND status IN ('draft', 'proposed')",
            params![run.quest_id],
            |r| r.get(0),
        )?;
        if pending_proposals > 0 {
            bail!("Cannot resume quest run '{run_id}': a pending replacement plan awaits approval");
        }

        let now = Utc::now();
        run.status = QuestRunStatus::Running;
        run.updated_at = now;
        tx.execute(
            "UPDATE quest_runs SET status = 'running', updated_at = ?2 WHERE id = ?1",
            params![run.id, now.to_rfc3339()],
        )?;
        tx.execute(
            "UPDATE quests SET status = 'running', updated_at = ?2 WHERE id = ?1",
            params![run.quest_id, now.to_rfc3339()],
        )?;
        tx.execute(
            "UPDATE party_members SET status = 'idle', updated_at = ?2
             WHERE run_id = ?1 AND status = 'paused'",
            params![run.id, now.to_rfc3339()],
        )?;
        // Promote Interrupted tasks back to Ready on explicit user resume so they can be
        // dispatched again (without auto-relaunching user-stopped tasks while Running).
        tx.execute(
            "UPDATE quest_tasks SET status = 'ready', updated_at = ?2
             WHERE run_id = ?1 AND status = 'interrupted'",
            params![run.id, now.to_rfc3339()],
        )?;
        tx.commit()?;
        Ok(run)
    }

    /// Explicitly completes an `AwaitingCompletion` Quest and its latest Run on user approval.
    pub fn complete_quest_run(
        &self,
        quest_id: &str,
        expected_project_id: &str,
    ) -> Result<QuestRun> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (proj_id, status_str): (String, String) = tx
            .query_row(
                "SELECT project_id, status FROM quests WHERE id = ?1",
                params![quest_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("Quest '{quest_id}' not found"))?;
        if proj_id != expected_project_id {
            bail!("Quest '{quest_id}' does not belong to the active project");
        }
        if QuestStatus::from_str(&status_str) != QuestStatus::AwaitingCompletion {
            bail!(
                "Quest '{quest_id}' cannot be completed from status '{}' (must be 'awaiting_completion')",
                status_str
            );
        }
        let mut run: QuestRun = tx
            .query_row(
                "SELECT id, quest_id, plan_id, plan_revision, status, base_commit,
                        max_concurrency, max_retries, leader_summary, started_at, finished_at, updated_at
                 FROM quest_runs WHERE quest_id = ?1
                 ORDER BY started_at DESC LIMIT 1",
                params![quest_id],
                row_to_quest_run,
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("No run found for quest '{quest_id}'"))?;
        if run.status != QuestRunStatus::AwaitingCompletion {
            bail!(
                "Quest run '{}' is not awaiting completion (status='{}')",
                run.id,
                run.status.as_str()
            );
        }
        let now = Utc::now();
        run.status = QuestRunStatus::Completed;
        run.finished_at = Some(now);
        run.updated_at = now;
        tx.execute(
            "UPDATE quest_runs SET status = 'completed', finished_at = ?2, updated_at = ?2 WHERE id = ?1",
            params![run.id, now.to_rfc3339()],
        )?;
        tx.execute(
            "UPDATE quests SET status = 'completed', updated_at = ?2 WHERE id = ?1",
            params![quest_id, now.to_rfc3339()],
        )?;
        tx.commit()?;
        Ok(run)
    }

    /// Resolves the `(quest_id, project_id)` currently led by `leader_session_id` directly from SQLite,
    /// independent of which project is currently selected in the UI.
    pub fn get_quest_by_leader_session(
        &self,
        leader_session_id: &str,
    ) -> Result<Option<(String, String)>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, project_id FROM quests WHERE leader_session_id = ?1 LIMIT 1",
            params![leader_session_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(Into::into)
    }

    /// Called once on application startup to safely recover any runs/tasks that were still
    /// in flight when the app exited. Never auto-restarts or auto-retries tasks:
    /// - `Running` / `Pausing` runs -> `Paused` (and parent Quest -> `Paused`)
    /// - `Running` / `CompletionReported` tasks & attempts -> `Interrupted`
    /// - `Working` party members -> `Paused`
    pub fn recover_interrupted_runs_on_startup(&self) -> Result<usize> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();

        let interrupted_runs = tx.execute(
            "UPDATE quest_runs SET status = 'paused', updated_at = ?1
             WHERE status IN ('running', 'pausing')",
            params![now],
        )?;
        tx.execute(
            "UPDATE quests SET status = 'paused', updated_at = ?1
             WHERE status = 'running'",
            params![now],
        )?;
        tx.execute(
            "UPDATE quest_tasks
             SET status = 'interrupted', active_attempt_id = NULL,
                 attempt_count = MAX(attempt_count - 1, 0), updated_at = ?1
             WHERE status IN ('running', 'completion_reported') OR active_attempt_id IS NOT NULL",
            params![now],
        )?;
        tx.execute(
            "UPDATE task_attempts
             SET status = 'interrupted', finished_at = COALESCE(finished_at, ?1)
             WHERE status IN ('running', 'completion_reported') OR finished_at IS NULL",
            params![now],
        )?;
        tx.execute(
            "UPDATE party_members
             SET status = 'paused', current_task_id = NULL, current_attempt_id = NULL, updated_at = ?1
             WHERE status = 'working' OR current_attempt_id IS NOT NULL",
            params![now],
        )?;
        tx.commit()?;
        Ok(interrupted_runs)
    }

    pub fn list_pending_leader_events(&self, run_id: &str) -> Result<Vec<LeaderEvent>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, run_id, quest_id, kind, task_id, summary, delivered, created_at, delivered_at
             FROM quest_leader_events
             WHERE run_id = ?1 AND delivered = 0
             ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![run_id], row_to_leader_event)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn mark_leader_events_delivered(&self, event_ids: &[String]) -> Result<()> {
        if event_ids.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();
        for eid in event_ids {
            tx.execute(
                "UPDATE quest_leader_events SET delivered = 1, delivered_at = ?2 WHERE id = ?1",
                params![eid, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Records the Party Leader's evaluation after verifying results against success criteria.
    /// - Only the currently authorized Party Leader session may call this.
    /// - If `ready_for_completion` is true, verifies every task in the run is `Completed` and
    ///   transitions both the Run and Quest to `AwaitingCompletion` (NEVER directly to `Completed`;
    ///   only the user may explicitly complete a Quest).
    pub fn record_leader_evaluation(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: &str,
        summary: &str,
        ready_for_completion: bool,
    ) -> Result<QuestRun> {
        let clean_summary = ContextManager::sanitize_text(summary.trim());
        if clean_summary.is_empty() {
            bail!("Evaluation summary must be non-empty");
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let (proj_id, quest_status_str, leader_sid, approved_plan_id): (
            String,
            String,
            Option<String>,
            Option<String>,
        ) = tx
            .query_row(
                "SELECT project_id, status, leader_session_id, approved_plan_id FROM quests WHERE id = ?1",
                params![quest_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("Quest '{quest_id}' not found"))?;
        if proj_id != expected_project_id {
            bail!("Quest '{quest_id}' does not belong to the active project");
        }
        if leader_sid.as_deref() != Some(acting_leader_session_id) {
            bail!(
                "Session '{acting_leader_session_id}' is not the authorized Party Leader for quest '{quest_id}'"
            );
        }
        let quest_status = QuestStatus::from_str(&quest_status_str);
        if matches!(quest_status, QuestStatus::Completed | QuestStatus::Archived) {
            bail!(
                "Cannot submit evaluation for quest '{quest_id}' in terminal status '{}'",
                quest_status.as_str()
            );
        }

        let mut run: QuestRun = tx
            .query_row(
                "SELECT id, quest_id, plan_id, plan_revision, status, base_commit,
                        max_concurrency, max_retries, leader_summary, started_at, finished_at, updated_at
                 FROM quest_runs WHERE quest_id = ?1
                 ORDER BY started_at DESC LIMIT 1",
                params![quest_id],
                row_to_quest_run,
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("No execution run found for quest '{quest_id}'"))?;

        if matches!(
            run.status,
            QuestRunStatus::Completed | QuestRunStatus::Failed | QuestRunStatus::Cancelled
        ) {
            bail!(
                "Cannot submit evaluation for quest run '{}' in terminal status '{}'",
                run.id,
                run.status.as_str()
            );
        }

        let now = Utc::now();
        run.leader_summary = Some(clean_summary);
        run.updated_at = now;

        if ready_for_completion {
            if approved_plan_id.as_deref() != Some(run.plan_id.as_str()) {
                bail!(
                    "Cannot mark quest '{quest_id}' ready for completion: run '{}' belongs to superseded or invalidated plan '{}'",
                    run.id,
                    run.plan_id
                );
            }
            let plan_status: Option<String> = tx
                .query_row(
                    "SELECT status FROM quest_plans WHERE id = ?1 AND quest_id = ?2",
                    params![run.plan_id, quest_id],
                    |r| r.get(0),
                )
                .optional()?;
            if plan_status.as_deref() != Some("approved") {
                bail!(
                    "Cannot mark quest '{quest_id}' ready for completion: plan '{}' is no longer approved",
                    run.plan_id
                );
            }
            let pending_proposals: i64 = tx.query_row(
                "SELECT COUNT(*) FROM quest_plans
                 WHERE quest_id = ?1 AND status IN ('draft', 'proposed')",
                params![quest_id],
                |r| r.get(0),
            )?;
            if pending_proposals > 0 {
                bail!(
                    "Cannot mark quest '{quest_id}' ready for completion while a replacement plan awaits approval"
                );
            }
            let all_tasks = list_tasks_tx(&tx, &run.id)?;
            let eval = evaluate_dag_schedule(&all_tasks);
            if !eval.all_tasks_completed {
                bail!(
                    "Cannot mark quest '{quest_id}' ready for completion while incomplete, failed, or blocked tasks remain"
                );
            }
            run.status = QuestRunStatus::AwaitingCompletion;
            tx.execute(
                "UPDATE quest_runs
                 SET status = 'awaiting_completion', leader_summary = ?2, updated_at = ?3
                 WHERE id = ?1",
                params![run.id, run.leader_summary, now.to_rfc3339()],
            )?;
            tx.execute(
                "UPDATE quests SET status = 'awaiting_completion', updated_at = ?2 WHERE id = ?1",
                params![quest_id, now.to_rfc3339()],
            )?;
        } else if run.status == QuestRunStatus::AwaitingCompletion {
            // Withdraw pending completion when a later evaluation identifies unresolved gaps.
            run.status = QuestRunStatus::Running;
            tx.execute(
                "UPDATE quest_runs
                 SET status = 'running', leader_summary = ?2, updated_at = ?3
                 WHERE id = ?1",
                params![run.id, run.leader_summary, now.to_rfc3339()],
            )?;
            tx.execute(
                "UPDATE quests SET status = 'running', updated_at = ?2 WHERE id = ?1",
                params![quest_id, now.to_rfc3339()],
            )?;
        } else {
            tx.execute(
                "UPDATE quest_runs SET leader_summary = ?2, updated_at = ?3 WHERE id = ?1",
                params![run.id, run.leader_summary, now.to_rfc3339()],
            )?;
        }

        tx.commit()?;
        Ok(run)
    }
}

fn verify_active_member_attempt(
    conn: &rusqlite::Connection,
    task_id: &str,
    expected_project_id: &str,
    acting_session_id: &str,
    acting_attempt_id: &str,
    require_in_flight: bool,
) -> Result<(QuestTaskRuntime, TaskAttempt)> {
    let task: QuestTaskRuntime = conn
        .query_row(
            "SELECT id, run_id, quest_id, planned_task_id, title, description,
                    assigned_party_member_id, depends_on_json, can_run_parallel,
                    acceptance_criteria_json, status, active_attempt_id, attempt_count,
                    max_retries, result_summary, artifacts_json, progress_notes_json,
                    blocker_reason, failure_kind, error, started_at, finished_at, updated_at
             FROM quest_tasks WHERE id = ?1",
            params![task_id],
            row_to_quest_task,
        )
        .optional()?
        .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' not found"))?;

    let proj_id: String = conn.query_row(
        "SELECT project_id FROM quests WHERE id = ?1",
        params![task.quest_id],
        |r| r.get(0),
    )?;
    if proj_id != expected_project_id {
        bail!("Task '{task_id}' does not belong to the active project");
    }

    if task.active_attempt_id.as_deref() != Some(acting_attempt_id) {
        bail!(
            "Stale or unauthorized attempt '{acting_attempt_id}' for task '{}'",
            task.planned_task_id
        );
    }
    if require_in_flight && !task.status.is_in_flight() {
        bail!(
            "Task '{}' is not in flight (status='{}')",
            task.planned_task_id,
            task.status.as_str()
        );
    }

    let attempt: TaskAttempt = conn
        .query_row(
            "SELECT id, task_id, run_id, party_member_id, session_id, attempt_number,
                    status, workdir_path, branch_name, commit_sha, result_summary,
                    error, failure_kind, started_at, finished_at
             FROM task_attempts WHERE id = ?1",
            params![acting_attempt_id],
            row_to_task_attempt,
        )
        .optional()?
        .ok_or_else(|| anyhow::anyhow!("Attempt '{acting_attempt_id}' not found"))?;

    if attempt.task_id != task.id || attempt.session_id != acting_session_id {
        bail!(
            "Session '{acting_session_id}' is not authorized for attempt '{acting_attempt_id}'"
        );
    }
    Ok((task, attempt))
}

fn insert_leader_event_tx(
    tx: &rusqlite::Transaction<'_>,
    run_id: &str,
    quest_id: &str,
    kind: LeaderEventKind,
    task_id: Option<&str>,
    summary: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    tx.execute(
        "INSERT INTO quest_leader_events (
            id, run_id, quest_id, kind, task_id, summary, delivered, created_at, delivered_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, NULL)",
        params![
            Uuid::new_v4().to_string(),
            run_id,
            quest_id,
            kind.as_str(),
            task_id,
            ContextManager::sanitize_text(summary),
            now.to_rfc3339(),
        ],
    )?;
    Ok(())
}

fn list_tasks_tx(tx: &rusqlite::Transaction<'_>, run_id: &str) -> Result<Vec<QuestTaskRuntime>> {
    list_tasks_conn(tx, run_id)
}

fn list_tasks_conn(conn: &rusqlite::Connection, run_id: &str) -> Result<Vec<QuestTaskRuntime>> {
    let mut stmt = conn.prepare(
        "SELECT id, run_id, quest_id, planned_task_id, title, description,
                assigned_party_member_id, depends_on_json, can_run_parallel,
                acceptance_criteria_json, status, active_attempt_id, attempt_count,
                max_retries, result_summary, artifacts_json, progress_notes_json,
                blocker_reason, failure_kind, error, started_at, finished_at, updated_at
         FROM quest_tasks WHERE run_id = ?1
         ORDER BY rowid ASC",
    )?;
    let rows = stmt.query_map(params![run_id], row_to_quest_task)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

fn list_members_conn(conn: &rusqlite::Connection, run_id: &str) -> Result<Vec<PartyMemberRuntime>> {
    let mut stmt = conn.prepare(
        "SELECT id, run_id, quest_id, planned_member_id, name, role, description,
                provider_id, model, skills_json, approval_mode, constraints_json,
                session_id, workdir_path, branch_name, is_worktree,
                current_task_id, current_attempt_id, status, updated_at
         FROM party_members WHERE run_id = ?1
         ORDER BY rowid ASC",
    )?;
    let rows = stmt.query_map(params![run_id], row_to_party_member)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

fn parse_dt(s: String) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(&s)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

fn parse_opt_dt(s: Option<String>) -> Option<DateTime<Utc>> {
    s.and_then(|raw| DateTime::parse_from_rfc3339(&raw).ok())
        .map(|d| d.with_timezone(&Utc))
}

fn row_to_plan_local(r: &rusqlite::Row<'_>) -> rusqlite::Result<QuestPlan> {
    let status_s: String = r.get(3)?;
    let members_json: String = r.get(5)?;
    let tasks_json: String = r.get(6)?;
    let approved_at: Option<String> = r.get(8)?;
    let created_at: String = r.get(9)?;
    let updated_at: String = r.get(10)?;
    Ok(QuestPlan {
        id: r.get(0)?,
        quest_id: r.get(1)?,
        revision: r.get(2)?,
        status: QuestPlanStatus::from_str(&status_s),
        summary: r.get(4)?,
        party_members: serde_json::from_str(&members_json).unwrap_or_default(),
        tasks: serde_json::from_str(&tasks_json).unwrap_or_default(),
        created_by_session_id: r.get(7)?,
        approved_at: parse_opt_dt(approved_at),
        created_at: parse_dt(created_at),
        updated_at: parse_dt(updated_at),
    })
}

fn row_to_quest_run(r: &rusqlite::Row<'_>) -> rusqlite::Result<QuestRun> {
    let status_s: String = r.get(4)?;
    let max_conc: i64 = r.get(6)?;
    let max_ret: i64 = r.get(7)?;
    let started: String = r.get(9)?;
    let finished: Option<String> = r.get(10)?;
    let updated: String = r.get(11)?;
    Ok(QuestRun {
        id: r.get(0)?,
        quest_id: r.get(1)?,
        plan_id: r.get(2)?,
        plan_revision: r.get(3)?,
        status: QuestRunStatus::from_str(&status_s),
        base_commit: r.get(5)?,
        max_concurrency: max_conc.max(1) as usize,
        max_retries: max_ret.max(0) as u32,
        leader_summary: r.get(8)?,
        started_at: parse_dt(started),
        finished_at: parse_opt_dt(finished),
        updated_at: parse_dt(updated),
    })
}

fn row_to_party_member(r: &rusqlite::Row<'_>) -> rusqlite::Result<PartyMemberRuntime> {
    let skills_json: String = r.get(9)?;
    let mode_s: Option<String> = r.get(10)?;
    let constraints_json: String = r.get(11)?;
    let is_wt: i64 = r.get(15)?;
    let status_s: String = r.get(18)?;
    let updated: String = r.get(19)?;
    Ok(PartyMemberRuntime {
        id: r.get(0)?,
        run_id: r.get(1)?,
        quest_id: r.get(2)?,
        planned_member_id: r.get(3)?,
        name: r.get(4)?,
        role: r.get(5)?,
        description: r.get(6)?,
        provider_id: r.get(7)?,
        model: r.get(8)?,
        skills: serde_json::from_str(&skills_json).unwrap_or_default(),
        approval_mode: mode_s.as_deref().and_then(ApprovalMode::parse),
        constraints: serde_json::from_str(&constraints_json).unwrap_or_default(),
        session_id: r.get(12)?,
        workdir_path: r.get(13)?,
        branch_name: r.get(14)?,
        is_worktree: is_wt != 0,
        current_task_id: r.get(16)?,
        current_attempt_id: r.get(17)?,
        status: PartyMemberStatus::from_str(&status_s),
        updated_at: parse_dt(updated),
    })
}

fn row_to_quest_task(r: &rusqlite::Row<'_>) -> rusqlite::Result<QuestTaskRuntime> {
    let deps_json: String = r.get(7)?;
    let parallel_i: i64 = r.get(8)?;
    let ac_json: String = r.get(9)?;
    let status_s: String = r.get(10)?;
    let attempt_cnt: i64 = r.get(12)?;
    let max_ret: i64 = r.get(13)?;
    let artifacts_json: String = r.get(15)?;
    let notes_json: String = r.get(16)?;
    let fail_kind_s: Option<String> = r.get(18)?;
    let started: Option<String> = r.get(20)?;
    let finished: Option<String> = r.get(21)?;
    let updated: String = r.get(22)?;
    Ok(QuestTaskRuntime {
        id: r.get(0)?,
        run_id: r.get(1)?,
        quest_id: r.get(2)?,
        planned_task_id: r.get(3)?,
        title: r.get(4)?,
        description: r.get(5)?,
        assigned_party_member_id: r.get(6)?,
        depends_on: serde_json::from_str(&deps_json).unwrap_or_default(),
        can_run_parallel: parallel_i != 0,
        acceptance_criteria: serde_json::from_str(&ac_json).unwrap_or_default(),
        status: QuestTaskStatus::from_str(&status_s),
        active_attempt_id: r.get(11)?,
        attempt_count: attempt_cnt.max(0) as u32,
        max_retries: max_ret.max(0) as u32,
        result_summary: r.get(14)?,
        artifacts: serde_json::from_str(&artifacts_json).unwrap_or_default(),
        progress_notes: serde_json::from_str(&notes_json).unwrap_or_default(),
        blocker_reason: r.get(17)?,
        failure_kind: fail_kind_s.as_deref().map(TaskFailureKind::from_str),
        error: r.get(19)?,
        started_at: parse_opt_dt(started),
        finished_at: parse_opt_dt(finished),
        updated_at: parse_dt(updated),
    })
}

fn row_to_task_attempt(r: &rusqlite::Row<'_>) -> rusqlite::Result<TaskAttempt> {
    let attempt_num: i64 = r.get(5)?;
    let status_s: String = r.get(6)?;
    let fail_kind_s: Option<String> = r.get(12)?;
    let started: String = r.get(13)?;
    let finished: Option<String> = r.get(14)?;
    Ok(TaskAttempt {
        id: r.get(0)?,
        task_id: r.get(1)?,
        run_id: r.get(2)?,
        party_member_id: r.get(3)?,
        session_id: r.get(4)?,
        attempt_number: attempt_num.max(1) as u32,
        status: TaskAttemptStatus::from_str(&status_s),
        workdir_path: r.get(7)?,
        branch_name: r.get(8)?,
        commit_sha: r.get(9)?,
        result_summary: r.get(10)?,
        error: r.get(11)?,
        failure_kind: fail_kind_s.as_deref().map(TaskFailureKind::from_str),
        started_at: parse_dt(started),
        finished_at: parse_opt_dt(finished),
    })
}

fn row_to_leader_event(r: &rusqlite::Row<'_>) -> rusqlite::Result<LeaderEvent> {
    let kind_s: String = r.get(3)?;
    let delivered_i: i64 = r.get(6)?;
    let created: String = r.get(7)?;
    let delivered_at: Option<String> = r.get(8)?;
    Ok(LeaderEvent {
        id: r.get(0)?,
        run_id: r.get(1)?,
        quest_id: r.get(2)?,
        kind: LeaderEventKind::from_str(&kind_s),
        task_id: r.get(4)?,
        summary: r.get(5)?,
        delivered: delivered_i != 0,
        created_at: parse_dt(created),
        delivered_at: parse_opt_dt(delivered_at),
    })
}
