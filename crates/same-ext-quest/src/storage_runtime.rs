use crate::quest::{QuestPlan, QuestPlanStatus};
use crate::runtime::{
    evaluate_dag_schedule, instantiate_run_entities, validate_runtime_task_dag,
    DisableQuestRunsReport, DynamicTaskAdd, DynamicTaskUpdate, InstructionSender, LeaderEvent,
    LeaderEventKind, MemberInstruction, PartyMemberModelOverride, PartyMemberRuntime,
    PartyMemberStatus, QuestCompletionReport, QuestCompletionReportInput, QuestRun, QuestRunStatus,
    QuestTaskRuntime, QuestTaskStatus, RecoveredRunSummary, StartupRecoveryReport, TaskArtifact,
    TaskAttempt, TaskAttemptStatus, TaskFailureKind, TurnFinishOutcome,
};
use crate::QuestCrud;
use crate::QuestStatus;
use anyhow::{bail, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use same_core::context::ContextManager;
use same_core::ApprovalMode;
use same_core::Storage;
use std::collections::HashMap;
use uuid::Uuid;

const QUEST_RUN_COLS: &str = "id, quest_id, plan_id, plan_revision, status, base_commit, \
    max_concurrency, max_retries, leader_summary, completion_report_json, failure_reason, \
    started_at, finished_at, updated_at";

pub trait QuestRuntimeStore {
    /// Starts a new [`QuestRun`] from an immutable approved [`QuestPlan`] revision.
    /// - Re-verifies Quest approval state, plan ID/revision, and absence of pending proposals.
    /// - Prevents concurrent active runs (`running` / `pausing` / `paused`) on the same Quest.
    /// - Instantiates `party_members` and `quest_tasks` and transitions the Quest to `Running`.
    #[allow(clippy::too_many_arguments)]
    fn start_quest_run(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        expected_plan_id: &str,
        expected_revision: i64,
        base_commit: Option<String>,
        max_concurrency: usize,
        max_retries: u32,
    ) -> Result<(QuestRun, Vec<PartyMemberRuntime>, Vec<QuestTaskRuntime>)>;
    fn get_quest_run(&self, run_id: &str) -> Result<Option<QuestRun>>;
    fn get_latest_quest_run(
        &self,
        quest_id: &str,
        expected_project_id: &str,
    ) -> Result<Option<QuestRun>>;
    fn list_quest_runs(&self, quest_id: &str, expected_project_id: &str) -> Result<Vec<QuestRun>>;
    fn list_party_members(&self, run_id: &str) -> Result<Vec<PartyMemberRuntime>>;
    fn list_quest_tasks(&self, run_id: &str) -> Result<Vec<QuestTaskRuntime>>;
    fn list_task_attempts(&self, run_id: &str) -> Result<Vec<TaskAttempt>>;
    /// Exclusively claims a `Ready` or `Interrupted` task for execution under a new [`TaskAttempt`].
    /// Enforces `run.status == Running`, concurrency cap, `can_run_parallel`, per-member exclusivity,
    /// and retry cap inside an `IMMEDIATE` transaction so duplicate events can never double-launch a task.
    #[allow(clippy::too_many_arguments)]
    fn claim_task_attempt(
        &self,
        run_id: &str,
        task_id: &str,
        session_id: &str,
        workdir_path: Option<String>,
        branch_name: Option<String>,
        is_worktree: bool,
    ) -> Result<(QuestTaskRuntime, TaskAttempt, PartyMemberRuntime)>;
    /// Releases a freshly claimed attempt back to `Ready` when the agent manager rejects
    /// admission due to temporary capacity limits (so the task is deferred, not failed).
    fn release_claimed_attempt_as_ready(&self, task_id: &str, attempt_id: &str) -> Result<()>;
    /// Looks up the currently active `(task, attempt)` bound to `session_id`, if any.
    /// Uses `quest_tasks.active_attempt_id` as the source of truth so attempts that reported
    /// `blocked` remain finalizable until their provider turn actually exits.
    fn get_active_attempt_for_session(
        &self,
        session_id: &str,
    ) -> Result<Option<(QuestTaskRuntime, TaskAttempt)>>;
    /// Reads a task and its completed prerequisite tasks (for `task_get` MCP tool).
    /// Strictly verifies project boundary, active attempt ownership, and session ownership.
    fn get_task_scoped_for_member(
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
    )>;
    /// Records progress note and/or artifacts for the active task attempt.
    /// Permitted even for Read Only Party Members on their own active task attempt.
    fn record_task_progress(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_session_id: &str,
        acting_attempt_id: &str,
        note: &str,
        artifacts: Vec<TaskArtifact>,
    ) -> Result<QuestTaskRuntime>;
    /// Records an explicit completion report (`task_complete`) from a Party Member.
    /// Transitions the task/attempt to `CompletionReported` — NOT yet `Completed`!
    /// Downstream dependencies remain locked until Runtime confirms clean turn exit via
    /// [`Self::finalize_task_turn`].
    #[allow(clippy::too_many_arguments)]
    fn report_task_completion(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_session_id: &str,
        acting_attempt_id: &str,
        result_summary: &str,
        artifacts: Vec<TaskArtifact>,
        commit_sha: Option<String>,
    ) -> Result<QuestTaskRuntime>;
    /// Records a blocker report (`task_report_blocked`) from a Party Member and enqueues a
    /// [`LeaderEventKind::TaskBlocked`] event for the Party Leader.
    fn report_task_blocked(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_session_id: &str,
        acting_attempt_id: &str,
        reason: &str,
        artifacts: Vec<TaskArtifact>,
    ) -> Result<QuestTaskRuntime>;
    /// Finalizes a task's active turn when the provider session finishes (`Succeeded`, `Failed`,
    /// or `Cancelled`).
    /// - Only confirms `Completed` when `outcome == Succeeded` AND the member explicitly called
    ///   `task_complete` (`CompletionReported`).
    /// - Marks tasks that ended without `task_complete` as `Blocked`.
    /// - Never promotes `CompletionReported` to `Completed` if the turn ended in `Failed`.
    /// - Evaluates DAG dependencies, propagates failure blocks, checks `AllTasksCompleted`,
    ///   and completes `Pausing -> Paused` once all in-flight turns have stopped.
    fn finalize_task_turn(
        &self,
        task_id: &str,
        attempt_id: &str,
        outcome: TurnFinishOutcome,
    ) -> Result<(QuestRun, QuestTaskRuntime)>;
    /// Retries a `Failed` (or member-reported `Blocked`) task if it still has retry budget
    /// remaining (`attempt_count <= max_retries`), resetting downstream dependency blockers
    /// and re-evaluating the DAG schedule so the task becomes `Ready` for dispatch.
    fn retry_failed_task(
        &self,
        task_id: &str,
        expected_project_id: &str,
    ) -> Result<(QuestRun, QuestTaskRuntime)>;
    /// Retries a `Failed` (or member-reported `Blocked`) task on behalf of either the user
    /// (`acting_leader_session_id == None`) or the authorized Party Leader (`Some(sid)`).
    fn retry_runtime_task(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
    ) -> Result<(QuestRun, QuestTaskRuntime)>;
    /// Records a non-terminal setup/dispatch error on a `Ready` task (e.g. disabled approved
    /// provider or missing worktree subdirectory) so it remains visible in the execution UI
    /// without consuming retry budget. Cleared automatically on the next successful claim.
    fn record_task_setup_error(&self, task_id: &str, message: &str) -> Result<()>;
    /// Requests pausing an active `Running` Quest run.
    /// - Stops new task dispatches immediately by entering `Pausing`.
    /// - Transitions directly to `Paused` only if zero tasks are currently in flight;
    ///   otherwise waits for active member sessions to confirm stop via [`Self::finalize_task_turn`].
    ///
    /// Returns `(updated_run, in_flight_session_ids_to_cancel)`.
    fn request_pause_quest_run(
        &self,
        run_id: &str,
        expected_project_id: &str,
    ) -> Result<(QuestRun, Vec<String>)>;
    /// Requests pausing a `Running` or `Pausing` Quest run, accounting for both persisted
    /// in-flight task attempts and any additional runtime-only active member sessions
    /// (such as standalone follow-up instruction turns). Transitions to `Pausing` while any
    /// session remains active, and only enters `Paused` once all sessions have stopped.
    fn request_pause_quest_run_with_active_sessions(
        &self,
        run_id: &str,
        expected_project_id: &str,
        extra_active_sessions: &[String],
    ) -> Result<(QuestRun, Vec<String>)>;
    /// Cancels an active or paused Quest run (`Running`, `Pausing`, `Paused`, or
    /// `AwaitingCompletion`), marking all non-terminal tasks and active attempts `Cancelled`,
    /// releasing party members, recording `failure_reason`, and moving an active Quest to `Paused`.
    /// Returns `(cancelled_run, in_flight_session_ids_to_cancel)`.
    fn cancel_quest_run(
        &self,
        run_id: &str,
        expected_project_id: &str,
        reason: Option<&str>,
    ) -> Result<(QuestRun, Vec<String>)>;
    /// Dynamically adds a new task to an approved active [`QuestRun`] (`Running`, `Paused`, or
    /// `AwaitingCompletion`). Enforces project boundary, optional Party Leader auth, approved
    /// plan integrity, approved-member boundary (never creates or expands members), and acyclic DAG.
    fn add_runtime_task(
        &self,
        run_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        spec: DynamicTaskAdd,
    ) -> Result<(QuestRun, QuestTaskRuntime)>;
    /// Dynamically updates a non-in-flight, non-terminal task inside an active [`QuestRun`].
    /// Enforces project boundary, optional leader auth, approved-member boundary on reassignment,
    /// and strict acyclic DAG validation inside an `IMMEDIATE` transaction.
    fn update_runtime_task(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        update: DynamicTaskUpdate,
    ) -> Result<(QuestRun, QuestTaskRuntime)>;
    /// Atomically applies an optional [`DynamicTaskUpdate`] and optional retry in a single SQLite
    /// transaction so a failed retry validation (e.g. exhausted retry budget) rolls back any
    /// reassignment or dependency edit cleanly.
    fn update_and_optionally_retry_runtime_task(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        update: Option<DynamicTaskUpdate>,
        retry: bool,
    ) -> Result<(QuestRun, QuestTaskRuntime, bool)>;
    /// Reassigns a non-in-flight, non-terminal task to another already-approved party member
    /// within the same [`QuestRun`].
    fn reassign_runtime_task(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        new_member_id: &str,
    ) -> Result<(QuestRun, QuestTaskRuntime)>;
    /// Dynamically cancels a single task inside an active [`QuestRun`].
    /// - Rejects already `Completed` or `Cancelled` tasks.
    /// - If the task is currently in flight, cancels its active attempt, releases the member,
    ///   and returns `Some(session_id)` so the caller can cancel the provider session.
    /// - Re-evaluates DAG dependencies (blocking dependent tasks, checking `AllTasksCompleted`,
    ///   and finalizing `Pausing -> Paused` if no in-flight turns remain).
    fn cancel_runtime_task(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        reason: Option<&str>,
    ) -> Result<(QuestRun, QuestTaskRuntime, Option<String>)>;
    /// Overrides the `provider_id` and/or `model` of an existing approved [`PartyMemberRuntime`]
    /// during a non-terminal [`QuestRun`]. Never modifies the member's approved `approval_mode`,
    /// `skills`, `constraints`, or `role`. Also syncs the bound `sessions` row when present.
    fn override_party_member_model(
        &self,
        run_id: &str,
        member_id_or_planned: &str,
        expected_project_id: &str,
        override_spec: PartyMemberModelOverride,
    ) -> Result<PartyMemberRuntime>;
    /// Queues an additional mid-run instruction for an existing approved [`PartyMemberRuntime`].
    /// - Enforces project isolation, non-terminal run status, approved-member boundary, and
    ///   (when `acting_leader_session_id` is `Some`) current Party Leader ownership.
    /// - User-originated instructions (`acting_leader_session_id == None`) also emit a
    ///   [`LeaderEventKind::AdditionalInstruction`] event so the Party Leader stays aligned.
    fn enqueue_member_instruction(
        &self,
        run_id: &str,
        member_id_or_planned: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        task_id: Option<&str>,
        content: &str,
    ) -> Result<MemberInstruction>;
    fn list_pending_member_instructions(
        &self,
        run_id: &str,
        party_member_id: &str,
    ) -> Result<Vec<MemberInstruction>>;
    fn list_run_member_instructions(
        &self,
        run_id: &str,
        include_delivered: bool,
    ) -> Result<Vec<MemberInstruction>>;
    fn mark_member_instructions_delivered(&self, instruction_ids: &[String]) -> Result<()>;
    /// Explicitly records a `QuotaExceeded` (`TaskFailureKind::QuotaExhausted`) failure on a
    /// `Ready` or in-flight task, emits [`LeaderEventKind::QuotaExceeded`], propagates dependency
    /// blocks, and optionally pauses the run (`pause_run = true`).
    /// Returns `(updated_run, failed_task, other_in_flight_sessions_to_cancel)`.
    fn record_quota_exceeded(
        &self,
        task_id: &str,
        expected_project_id: &str,
        error: &str,
        pause_run: bool,
    ) -> Result<(QuestRun, QuestTaskRuntime, Vec<String>)>;
    /// Recovers a task that failed with [`TaskFailureKind::QuotaExhausted`]:
    /// - Optionally reassigns it to another already-approved member in the run
    /// - Optionally overrides the target member's `provider_id`/`model` (without expanding permissions)
    /// - Restores the quota-failed attempt from the retry cap so recovery is not blocked by `max_retries`
    /// - Resets scheduler-blocked downstream tasks and re-evaluates the DAG
    /// - Optionally resumes the run if it was `Paused` (after re-verifying approved plan validity)
    fn recover_quota_exceeded_task(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        new_member_id: Option<&str>,
        model_override: Option<PartyMemberModelOverride>,
        resume_run_if_paused: bool,
    ) -> Result<(QuestRun, QuestTaskRuntime, PartyMemberRuntime)>;
    /// Resumes a `Paused` Quest run after re-verifying the approved plan is still valid and
    /// no pending replacement proposal awaits approval.
    fn resume_quest_run(&self, run_id: &str, expected_project_id: &str) -> Result<QuestRun>;
    /// Explicitly completes an `AwaitingCompletion` Quest and its latest Run on user approval.
    fn complete_quest_run(&self, quest_id: &str, expected_project_id: &str) -> Result<QuestRun>;
    /// Explicitly completes an `AwaitingCompletion` Quest and its latest Run on user approval,
    /// optionally recording or updating the structured [`QuestCompletionReport`].
    fn complete_quest_run_with_report(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        final_report: Option<QuestCompletionReportInput>,
    ) -> Result<QuestRun>;
    /// Resolves the `(quest_id, project_id)` currently led by `leader_session_id` directly from SQLite,
    /// independent of which project is currently selected in the UI.
    fn get_quest_by_leader_session(
        &self,
        leader_session_id: &str,
    ) -> Result<Option<(String, String)>>;
    /// Called once on application startup to safely recover any runs/tasks that were still
    /// in flight when the app exited. Returns the count of recovered runs.
    fn recover_interrupted_runs_on_startup(&self) -> Result<usize>;
    /// Called once on application startup to safely recover any runs/tasks that were still
    /// in flight when the app exited, returning a structured [`StartupRecoveryReport`].
    /// Never auto-restarts or auto-retries tasks:
    /// - `Running` / `Pausing` runs -> `Paused` (and parent Quest -> `Paused`)
    /// - `Running` / `CompletionReported` tasks & attempts -> `Interrupted` (without burning retries)
    /// - `Working` / `WaitingApproval` party members -> `Paused`
    /// - Enqueues a [`LeaderEventKind::RunInterrupted`] event per recovered run
    fn recover_interrupted_runs_detailed(&self) -> Result<StartupRecoveryReport>;
    /// Counts active (`Running` or `Pausing`) Quest runs and in-flight Party Member tasks across
    /// all workspaces and projects, matching the exact scope of
    /// [`Self::pause_all_active_quest_runs_for_disable`].
    fn count_active_quest_runs_and_tasks(&self) -> Result<(usize, usize)>;
    /// Atomically pauses all active Quest runs across all projects when disabling the `same.quest`
    /// extension, reusing the exact transition semantics of [`Self::recover_interrupted_runs_detailed`].
    /// Never leaves any run stranded in `Pausing` and never deletes Quest data or worktrees.
    /// Returns all active Party Member and Party Leader session IDs that should be cancelled.
    fn pause_all_active_quest_runs_for_disable(&self) -> Result<DisableQuestRunsReport>;
    /// Lists paused runs (optionally filtered to `project_id`) that still have interrupted,
    /// quota-failed, or pending/ready work available for user recovery/resume.
    fn list_recoverable_runs(&self, project_id: Option<&str>) -> Result<Vec<QuestRun>>;
    fn list_pending_leader_events(&self, run_id: &str) -> Result<Vec<LeaderEvent>>;
    /// Lists all [`LeaderEvent`] records (both delivered and pending) for a [`QuestRun`],
    /// ordered chronologically so the Quest Board timeline preserves full audit history.
    fn list_leader_events(&self, run_id: &str) -> Result<Vec<LeaderEvent>>;
    fn mark_leader_events_delivered(&self, event_ids: &[String]) -> Result<()>;
    /// Records the Party Leader's evaluation after verifying results against success criteria.
    /// Delegates to [`Self::record_leader_completion_report`] with a summary-only report.
    fn record_leader_evaluation(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: &str,
        summary: &str,
        ready_for_completion: bool,
    ) -> Result<QuestRun>;
    /// Records the Party Leader's structured final report / evaluation after verifying results
    /// against Quest success criteria.
    /// - Only the currently authorized Party Leader session may call this.
    /// - Persists both `completion_report_json` (structured outcomes, artifacts, decisions,
    ///   lessons learned, unresolved items) and `leader_summary` (for backward compatibility).
    /// - If `ready_for_completion` is true, verifies every active task in the run is `Completed`
    ///   and transitions both the Run and Quest to `AwaitingCompletion` (NEVER directly to
    ///   `Completed`; only the user may explicitly complete a Quest).
    fn record_leader_completion_report(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: &str,
        report_input: QuestCompletionReportInput,
    ) -> Result<QuestRun>;
}

impl QuestRuntimeStore for Storage {
    fn start_quest_run(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        expected_plan_id: &str,
        expected_revision: i64,
        base_commit: Option<String>,
        max_concurrency: usize,
        max_retries: u32,
    ) -> Result<(QuestRun, Vec<PartyMemberRuntime>, Vec<QuestTaskRuntime>)> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {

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
            completion_report: None,
            failure_reason: None,
            started_at: now,
            finished_at: None,
            updated_at: now,
        };

        tx.execute(
            "INSERT INTO quest_runs (
                id, quest_id, plan_id, plan_revision, status, base_commit,
                max_concurrency, max_retries, leader_summary, completion_report_json, failure_reason,
                started_at, finished_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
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
                Option::<String>::None,
                run.failure_reason,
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
        Ok((run, members, tasks))
        })
    }

    fn get_quest_run(&self, run_id: &str) -> Result<Option<QuestRun>> {
        self.with_conn(|conn| get_quest_run_conn(conn, run_id))
    }

    fn get_latest_quest_run(
        &self,
        quest_id: &str,
        expected_project_id: &str,
    ) -> Result<Option<QuestRun>> {
        if self
            .get_quest_scoped(quest_id, expected_project_id)?
            .is_none()
        {
            return Ok(None);
        }
        self.with_conn(|conn| get_latest_quest_run_conn(conn, quest_id))
    }

    fn list_quest_runs(&self, quest_id: &str, expected_project_id: &str) -> Result<Vec<QuestRun>> {
        if self
            .get_quest_scoped(quest_id, expected_project_id)?
            .is_none()
        {
            return Ok(Vec::new());
        }
        self.with_conn(|conn| {
            let sql = format!(
            "SELECT {QUEST_RUN_COLS} FROM quest_runs WHERE quest_id = ?1 ORDER BY started_at DESC"
        );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![quest_id], row_to_quest_run)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        })
    }

    fn list_party_members(&self, run_id: &str) -> Result<Vec<PartyMemberRuntime>> {
        self.with_conn(|conn| {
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
        })
    }

    fn list_quest_tasks(&self, run_id: &str) -> Result<Vec<QuestTaskRuntime>> {
        self.with_conn(|conn| {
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
        })
    }

    fn list_task_attempts(&self, run_id: &str) -> Result<Vec<TaskAttempt>> {
        self.with_conn(|conn| {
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
        })
    }

    fn claim_task_attempt(
        &self,
        run_id: &str,
        task_id: &str,
        session_id: &str,
        workdir_path: Option<String>,
        branch_name: Option<String>,
        is_worktree: bool,
    ) -> Result<(QuestTaskRuntime, TaskAttempt, PartyMemberRuntime)> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let run = get_quest_run_conn(tx, run_id)?
                .ok_or_else(|| anyhow::anyhow!("Quest run '{run_id}' not found"))?;

            if run.status != QuestRunStatus::Running {
                bail!(
                    "Cannot claim task '{task_id}': run '{run_id}' is in status '{}'",
                    run.status.as_str()
                );
            }

            let all_tasks = list_tasks_tx(tx, run_id)?;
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
                params![
                    task.id,
                    task.active_attempt_id,
                    task.attempt_count as i64,
                    now.to_rfc3339()
                ],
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

            Ok((task, attempt, member))
        })
    }

    fn release_claimed_attempt_as_ready(&self, task_id: &str, attempt_id: &str) -> Result<()> {
        self.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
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
            tx.execute(
                "DELETE FROM task_attempts WHERE id = ?1",
                params![attempt_id],
            )?;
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
        })
    }

    fn get_active_attempt_for_session(
        &self,
        session_id: &str,
    ) -> Result<Option<(QuestTaskRuntime, TaskAttempt)>> {
        self.with_conn(|conn| {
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
        })
    }

    fn get_task_scoped_for_member(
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
        self.with_conn(|conn| {
            let (task, attempt) = verify_active_member_attempt(
                conn,
                task_id,
                expected_project_id,
                acting_session_id,
                acting_attempt_id,
                false,
            )?;
            let all_tasks = list_tasks_conn(conn, &task.run_id)?;
            let prereqs: Vec<QuestTaskRuntime> = all_tasks
                .into_iter()
                .filter(|t| task.depends_on.contains(&t.planned_task_id))
                .collect();
            let members = list_members_conn(conn, &task.run_id)?;
            Ok((task, attempt, prereqs, members))
        })
    }

    fn record_task_progress(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_session_id: &str,
        acting_attempt_id: &str,
        note: &str,
        artifacts: Vec<TaskArtifact>,
    ) -> Result<QuestTaskRuntime> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let (mut task, _attempt) = verify_active_member_attempt(
                tx,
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
            Ok(task)
        })
    }

    fn report_task_completion(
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
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let (mut task, attempt) = verify_active_member_attempt(
                tx,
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
            Ok(task)
        })
    }

    fn report_task_blocked(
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
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let (mut task, attempt) = verify_active_member_attempt(
                tx,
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
                tx,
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
            Ok(task)
        })
    }

    fn finalize_task_turn(
        &self,
        task_id: &str,
        attempt_id: &str,
        outcome: TurnFinishOutcome,
    ) -> Result<(QuestRun, QuestTaskRuntime)> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {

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

        let mut run = get_quest_run_conn(tx, &task.run_id)?
            .ok_or_else(|| anyhow::anyhow!("Quest run '{}' not found", task.run_id))?;

        let now = Utc::now();
        let (next_task_status, next_attempt_status, next_member_status) = match outcome {
            TurnFinishOutcome::Succeeded => match task.status {
                QuestTaskStatus::CompletionReported => {
                    insert_leader_event_tx(
                        tx,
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
                        tx,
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
                let event_kind = if kind == TaskFailureKind::QuotaExhausted {
                    LeaderEventKind::QuotaExceeded
                } else {
                    LeaderEventKind::TaskFailed
                };
                insert_leader_event_tx(
                    tx,
                    &run.id,
                    &task.quest_id,
                    event_kind,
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
                    tx,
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
        let all_tasks = list_tasks_tx(tx, &run.id)?;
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
                tx,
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
                 WHERE run_id = ?1 AND kind = 'all_tasks_completed' AND delivered = 0",
                params![run.id],
                |r| r.get(0),
            )?;
            if already_queued == 0 {
                insert_leader_event_tx(
                    tx,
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
                    tx,
                    &run.id,
                    &run.quest_id,
                    LeaderEventKind::RunPaused,
                    None,
                    "All running member turns stopped; Quest run is now Paused.",
                    now,
                )?;
            }
        }

        Ok((run, task))
        })
    }

    fn retry_failed_task(
        &self,
        task_id: &str,
        expected_project_id: &str,
    ) -> Result<(QuestRun, QuestTaskRuntime)> {
        self.retry_runtime_task(task_id, expected_project_id, None)
    }

    fn retry_runtime_task(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
    ) -> Result<(QuestRun, QuestTaskRuntime)> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let res =
                retry_runtime_task_tx(tx, task_id, expected_project_id, acting_leader_session_id)?;
            Ok(res)
        })
    }

    fn record_task_setup_error(&self, task_id: &str, message: &str) -> Result<()> {
        self.with_conn(|conn| {
            let clean = ContextManager::sanitize_text(message.trim());
            conn.execute(
                "UPDATE quest_tasks
             SET error = ?2, updated_at = ?3
             WHERE id = ?1 AND status = 'ready' AND active_attempt_id IS NULL",
                params![task_id, clean, Utc::now().to_rfc3339()],
            )?;
            Ok(())
        })
    }

    fn request_pause_quest_run(
        &self,
        run_id: &str,
        expected_project_id: &str,
    ) -> Result<(QuestRun, Vec<String>)> {
        self.request_pause_quest_run_with_active_sessions(run_id, expected_project_id, &[])
    }

    fn request_pause_quest_run_with_active_sessions(
        &self,
        run_id: &str,
        expected_project_id: &str,
        extra_active_sessions: &[String],
    ) -> Result<(QuestRun, Vec<String>)> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let mut run = get_quest_run_conn(tx, run_id)?
                .ok_or_else(|| anyhow::anyhow!("Quest run '{run_id}' not found"))?;

            let proj_id: String = tx.query_row(
                "SELECT project_id FROM quests WHERE id = ?1",
                params![run.quest_id],
                |r| r.get(0),
            )?;
            if proj_id != expected_project_id {
                bail!("Quest run '{run_id}' does not belong to the active project");
            }
            if !matches!(
                run.status,
                QuestRunStatus::Running | QuestRunStatus::Pausing
            ) {
                bail!(
                    "Quest run '{run_id}' cannot be paused from status '{}'",
                    run.status.as_str()
                );
            }

            let mut active_sessions = list_in_flight_session_ids_tx(tx, run_id)?;
            for sid in extra_active_sessions {
                let trimmed = sid.trim();
                if !trimmed.is_empty() && !active_sessions.iter().any(|s| s == trimmed) {
                    active_sessions.push(trimmed.to_string());
                }
            }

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
            Ok((run, active_sessions))
        })
    }

    fn cancel_quest_run(
        &self,
        run_id: &str,
        expected_project_id: &str,
        reason: Option<&str>,
    ) -> Result<(QuestRun, Vec<String>)> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {

        let mut run = get_quest_run_conn(tx, run_id)?
            .ok_or_else(|| anyhow::anyhow!("Quest run '{run_id}' not found"))?;
        verify_quest_scope_and_leader_tx(tx, &run.quest_id, expected_project_id, None)?;

        if matches!(
            run.status,
            QuestRunStatus::Completed | QuestRunStatus::Failed | QuestRunStatus::Cancelled
        ) {
            bail!(
                "Quest run '{run_id}' is already in terminal status '{}'",
                run.status.as_str()
            );
        }

        let active_sessions = list_in_flight_session_ids_tx(tx, run_id)?;
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let clean_reason = reason
            .map(|r| ContextManager::sanitize_text(r.trim()))
            .filter(|r| !r.is_empty());

        tx.execute(
            "UPDATE quest_tasks
             SET status = 'cancelled', active_attempt_id = NULL,
                 failure_kind = COALESCE(failure_kind, 'cancelled'),
                 error = COALESCE(?2, error),
                 finished_at = COALESCE(finished_at, ?3),
                 updated_at = ?3
             WHERE run_id = ?1 AND status NOT IN ('completed', 'failed', 'cancelled')",
            params![run.id, clean_reason, now_str],
        )?;
        tx.execute(
            "UPDATE task_attempts
             SET status = 'cancelled',
                 failure_kind = COALESCE(failure_kind, 'cancelled'),
                 error = COALESCE(?2, error),
                 finished_at = COALESCE(finished_at, ?3)
             WHERE run_id = ?1 AND (status IN ('running', 'completion_reported') OR finished_at IS NULL)",
            params![run.id, clean_reason, now_str],
        )?;
        tx.execute(
            "UPDATE party_members
             SET current_task_id = NULL, current_attempt_id = NULL,
                 status = CASE WHEN status IN ('completed', 'failed') THEN status ELSE 'idle' END,
                 updated_at = ?2
             WHERE run_id = ?1",
            params![run.id, now_str],
        )?;

        run.status = QuestRunStatus::Cancelled;
        run.failure_reason = clean_reason.clone();
        run.finished_at = Some(now);
        run.updated_at = now;
        tx.execute(
            "UPDATE quest_runs
             SET status = 'cancelled', failure_reason = ?2, finished_at = ?3, updated_at = ?3
             WHERE id = ?1",
            params![run.id, run.failure_reason, now_str],
        )?;
        tx.execute(
            "UPDATE quests
             SET status = 'paused', updated_at = ?2
             WHERE id = ?1 AND status IN ('running', 'awaiting_completion')",
            params![run.quest_id, now_str],
        )?;

        let summary = match clean_reason.as_deref() {
            Some(r) => format!("Quest run '{}' was cancelled: {r}", run.id),
            None => format!("Quest run '{}' was cancelled by user.", run.id),
        };
        insert_leader_event_tx(
            tx,
            &run.id,
            &run.quest_id,
            LeaderEventKind::RunCancelled,
            None,
            &summary,
            now,
        )?;

        Ok((run, active_sessions))
        })
    }

    fn add_runtime_task(
        &self,
        run_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        spec: DynamicTaskAdd,
    ) -> Result<(QuestRun, QuestTaskRuntime)> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {

        let mut run = get_quest_run_conn(tx, run_id)?
            .ok_or_else(|| anyhow::anyhow!("Quest run '{run_id}' not found"))?;
        verify_run_mutable_tx(
            tx,
            &run,
            expected_project_id,
            acting_leader_session_id,
            true,
            false,
        )?;

        let pid_trimmed = spec.planned_task_id.trim();
        if pid_trimmed.is_empty() || pid_trimmed != spec.planned_task_id {
            bail!(
                "Invalid planned_task_id '{}': must be non-empty without surrounding whitespace",
                spec.planned_task_id
            );
        }
        let clean_title = ContextManager::sanitize_text(spec.title.trim());
        if clean_title.is_empty() {
            bail!("Task '{pid_trimmed}' must have a non-empty title");
        }

        // Strict approved-member boundary: member must already exist in this run's party_members.
        let member = resolve_approved_member_tx(tx, &run.id, &spec.assigned_member_id)?;

        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let new_task = QuestTaskRuntime {
            id: Uuid::new_v4().to_string(),
            run_id: run.id.clone(),
            quest_id: run.quest_id.clone(),
            planned_task_id: spec.planned_task_id,
            title: clean_title,
            description: ContextManager::sanitize_text(spec.description.trim()),
            assigned_party_member_id: member.id.clone(),
            depends_on: spec.depends_on,
            can_run_parallel: spec.can_run_parallel,
            acceptance_criteria: spec
                .acceptance_criteria
                .into_iter()
                .map(|c| ContextManager::sanitize_text(c.trim()))
                .filter(|c| !c.is_empty())
                .collect(),
            status: QuestTaskStatus::Pending,
            active_attempt_id: None,
            attempt_count: 0,
            max_retries: spec.max_retries.unwrap_or(run.max_retries).min(10),
            result_summary: None,
            artifacts: Vec::new(),
            progress_notes: Vec::new(),
            blocker_reason: None,
            failure_kind: None,
            error: None,
            started_at: None,
            finished_at: None,
            updated_at: now,
        };

        let mut candidate_tasks = list_tasks_tx(tx, &run.id)?;
        candidate_tasks.push(new_task.clone());
        validate_runtime_task_dag(&candidate_tasks)?;

        tx.execute(
            "INSERT INTO quest_tasks (
                id, run_id, quest_id, planned_task_id, title, description,
                assigned_party_member_id, depends_on_json, can_run_parallel,
                acceptance_criteria_json, status, active_attempt_id, attempt_count,
                max_retries, result_summary, artifacts_json, progress_notes_json,
                blocker_reason, failure_kind, error, started_at, finished_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23)",
            params![
                new_task.id,
                new_task.run_id,
                new_task.quest_id,
                new_task.planned_task_id,
                new_task.title,
                new_task.description,
                new_task.assigned_party_member_id,
                serde_json::to_string(&new_task.depends_on)?,
                new_task.can_run_parallel as i64,
                serde_json::to_string(&new_task.acceptance_criteria)?,
                new_task.status.as_str(),
                new_task.active_attempt_id,
                new_task.attempt_count as i64,
                new_task.max_retries as i64,
                new_task.result_summary,
                serde_json::to_string(&new_task.artifacts)?,
                serde_json::to_string(&new_task.progress_notes)?,
                new_task.blocker_reason,
                Option::<String>::None,
                new_task.error,
                Option::<String>::None,
                Option::<String>::None,
                now_str,
            ],
        )?;

        // Adding a new task to an `AwaitingCompletion` run reopens execution.
        if run.status == QuestRunStatus::AwaitingCompletion {
            run.status = QuestRunStatus::Running;
            run.updated_at = now;
            tx.execute(
                "UPDATE quest_runs SET status = 'running', updated_at = ?2 WHERE id = ?1",
                params![run.id, now_str],
            )?;
            tx.execute(
                "UPDATE quests SET status = 'running', updated_at = ?2 WHERE id = ?1",
                params![run.quest_id, now_str],
            )?;
        }

        let all_tasks = list_tasks_tx(tx, &run.id)?;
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

        let persisted = get_task_conn(tx, &new_task.id)?
            .ok_or_else(|| anyhow::anyhow!("Inserted runtime task missing"))?;
        Ok((run, persisted))
        })
    }

    fn update_runtime_task(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        update: DynamicTaskUpdate,
    ) -> Result<(QuestRun, QuestTaskRuntime)> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let res = update_runtime_task_tx(
                tx,
                task_id,
                expected_project_id,
                acting_leader_session_id,
                update,
            )?;
            Ok(res)
        })
    }

    fn update_and_optionally_retry_runtime_task(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        update: Option<DynamicTaskUpdate>,
        retry: bool,
    ) -> Result<(QuestRun, QuestTaskRuntime, bool)> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let has_patch = update.is_some();
            let (mut final_run, mut final_task) = if let Some(patch) = update {
                update_runtime_task_tx(
                    tx,
                    task_id,
                    expected_project_id,
                    acting_leader_session_id,
                    patch,
                )?
            } else {
                let t = get_task_conn(tx, task_id)?
                    .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' not found"))?;
                let r = get_quest_run_conn(tx, &t.run_id)?
                    .ok_or_else(|| anyhow::anyhow!("Quest run '{}' not found", t.run_id))?;
                (r, t)
            };

            let mut retried = false;
            if retry
                && (!has_patch
                    || matches!(
                        final_task.status,
                        QuestTaskStatus::Failed | QuestTaskStatus::Blocked
                    ))
            {
                let (r, t) = retry_runtime_task_tx(
                    tx,
                    &final_task.id,
                    expected_project_id,
                    acting_leader_session_id,
                )?;
                final_run = r;
                final_task = t;
                retried = true;
            }
            Ok((final_run, final_task, retried))
        })
    }

    fn reassign_runtime_task(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        new_member_id: &str,
    ) -> Result<(QuestRun, QuestTaskRuntime)> {
        self.update_runtime_task(
            task_id,
            expected_project_id,
            acting_leader_session_id,
            DynamicTaskUpdate {
                assigned_member_id: Some(new_member_id.to_string()),
                ..Default::default()
            },
        )
    }

    fn cancel_runtime_task(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        reason: Option<&str>,
    ) -> Result<(QuestRun, QuestTaskRuntime, Option<String>)> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {

        let mut task = get_task_conn(tx, task_id)?
            .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' not found"))?;
        let mut run = get_quest_run_conn(tx, &task.run_id)?
            .ok_or_else(|| anyhow::anyhow!("Quest run '{}' not found", task.run_id))?;
        verify_run_mutable_tx(
            tx,
            &run,
            expected_project_id,
            acting_leader_session_id,
            false,
            true,
        )?;

        if matches!(
            task.status,
            QuestTaskStatus::Completed | QuestTaskStatus::Cancelled
        ) {
            bail!(
                "Cannot cancel task '{}' in terminal status '{}'",
                task.planned_task_id,
                task.status.as_str()
            );
        }

        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let clean_reason = reason
            .map(|r| ContextManager::sanitize_text(r.trim()))
            .filter(|r| !r.is_empty());

        let mut session_to_cancel: Option<String> = None;
        if let Some(ref aid) = task.active_attempt_id {
            session_to_cancel = tx
                .query_row(
                    "SELECT session_id FROM task_attempts WHERE id = ?1",
                    params![aid],
                    |r| r.get(0),
                )
                .optional()?;
            tx.execute(
                "UPDATE task_attempts
                 SET status = 'cancelled', failure_kind = 'cancelled',
                     error = COALESCE(?2, error), finished_at = ?3
                 WHERE id = ?1",
                params![aid, clean_reason, now_str],
            )?;
            tx.execute(
                "UPDATE party_members
                 SET current_task_id = NULL, current_attempt_id = NULL, status = 'idle', updated_at = ?2
                 WHERE id = ?1",
                params![task.assigned_party_member_id, now_str],
            )?;
        }

        task.status = QuestTaskStatus::Cancelled;
        task.active_attempt_id = None;
        task.failure_kind = Some(TaskFailureKind::Cancelled);
        task.error = clean_reason;
        task.finished_at = Some(now);
        task.updated_at = now;

        tx.execute(
            "UPDATE quest_tasks
             SET status = 'cancelled', active_attempt_id = NULL,
                 failure_kind = 'cancelled', error = ?2, finished_at = ?3, updated_at = ?3
             WHERE id = ?1",
            params![task.id, task.error, now_str],
        )?;

        let all_tasks = list_tasks_tx(tx, &run.id)?;
        let eval = evaluate_dag_schedule(&all_tasks);
        for ready_id in &eval.promote_to_ready {
            tx.execute(
                "UPDATE quest_tasks SET status = 'ready', updated_at = ?2 WHERE id = ?1",
                params![ready_id, now_str],
            )?;
        }
        for (blocked_id, block_reason) in &eval.block_due_to_deps {
            tx.execute(
                "UPDATE quest_tasks
                 SET status = 'blocked', blocker_reason = ?2, updated_at = ?3
                 WHERE id = ?1",
                params![blocked_id, block_reason, now_str],
            )?;
            insert_leader_event_tx(
                tx,
                &run.id,
                &run.quest_id,
                LeaderEventKind::TaskBlocked,
                Some(blocked_id),
                block_reason,
                now,
            )?;
        }
        if eval.all_tasks_completed {
            let already_queued: i64 = tx.query_row(
                "SELECT COUNT(*) FROM quest_leader_events
                 WHERE run_id = ?1 AND kind = 'all_tasks_completed' AND delivered = 0",
                params![run.id],
                |r| r.get(0),
            )?;
            if already_queued == 0 {
                insert_leader_event_tx(
                    tx,
                    &run.id,
                    &run.quest_id,
                    LeaderEventKind::AllTasksCompleted,
                    None,
                    "All remaining active tasks have completed. Party Leader should verify results against Quest success criteria.",
                    now,
                )?;
            }
        }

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
                    params![run.id, now_str],
                )?;
                tx.execute(
                    "UPDATE quests SET status = 'paused', updated_at = ?2 WHERE id = ?1",
                    params![run.quest_id, now_str],
                )?;
                insert_leader_event_tx(
                    tx,
                    &run.id,
                    &run.quest_id,
                    LeaderEventKind::RunPaused,
                    None,
                    "All running member turns stopped; Quest run is now Paused.",
                    now,
                )?;
            }
        }

        Ok((run, task, session_to_cancel))
        })
    }

    fn override_party_member_model(
        &self,
        run_id: &str,
        member_id_or_planned: &str,
        expected_project_id: &str,
        override_spec: PartyMemberModelOverride,
    ) -> Result<PartyMemberRuntime> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let run = get_quest_run_conn(tx, run_id)?
                .ok_or_else(|| anyhow::anyhow!("Quest run '{run_id}' not found"))?;
            verify_quest_scope_and_leader_tx(tx, &run.quest_id, expected_project_id, None)?;
            if matches!(
                run.status,
                QuestRunStatus::Completed | QuestRunStatus::Failed | QuestRunStatus::Cancelled
            ) {
                bail!(
                    "Cannot override member model on quest run '{}' in terminal status '{}'",
                    run.id,
                    run.status.as_str()
                );
            }

            let member = resolve_approved_member_tx(tx, &run.id, member_id_or_planned)?;
            let updated = apply_member_model_override_tx(tx, member, override_spec, Utc::now())?;
            Ok(updated)
        })
    }

    fn enqueue_member_instruction(
        &self,
        run_id: &str,
        member_id_or_planned: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        task_id: Option<&str>,
        content: &str,
    ) -> Result<MemberInstruction> {
        let clean_content = ContextManager::sanitize_text(content.trim());
        if clean_content.is_empty() {
            bail!("Additional instruction content must be non-empty");
        }

        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let run = get_quest_run_conn(tx, run_id)?
                .ok_or_else(|| anyhow::anyhow!("Quest run '{run_id}' not found"))?;
            verify_quest_scope_and_leader_tx(
                tx,
                &run.quest_id,
                expected_project_id,
                acting_leader_session_id,
            )?;
            if matches!(
                run.status,
                QuestRunStatus::Completed | QuestRunStatus::Failed | QuestRunStatus::Cancelled
            ) {
                bail!(
                    "Cannot queue instruction on quest run '{}' in terminal status '{}'",
                    run.id,
                    run.status.as_str()
                );
            }

            let member = resolve_approved_member_tx(tx, &run.id, member_id_or_planned)?;
            let resolved_task_id = match task_id.map(str::trim).filter(|s| !s.is_empty()) {
                Some(tid_or_planned) => {
                    let found: Option<String> = tx
                        .query_row(
                            "SELECT id FROM quest_tasks
                         WHERE run_id = ?1 AND (id = ?2 OR planned_task_id = ?2)
                         LIMIT 1",
                            params![run.id, tid_or_planned],
                            |r| r.get(0),
                        )
                        .optional()?;
                    let Some(tid) = found else {
                        bail!("Task '{tid_or_planned}' not found in run '{}'", run.id);
                    };
                    Some(tid)
                }
                None => None,
            };

            let sender = if acting_leader_session_id.is_some() {
                InstructionSender::Leader
            } else {
                InstructionSender::User
            };
            let now = Utc::now();
            let instruction = MemberInstruction {
                id: Uuid::new_v4().to_string(),
                run_id: run.id.clone(),
                quest_id: run.quest_id.clone(),
                party_member_id: member.id.clone(),
                task_id: resolved_task_id,
                sender,
                content: clean_content,
                delivered: false,
                created_at: now,
                delivered_at: None,
            };

            tx.execute(
                "INSERT INTO quest_member_instructions (
                id, run_id, quest_id, party_member_id, task_id, sender,
                content, delivered, created_at, delivered_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, NULL)",
                params![
                    instruction.id,
                    instruction.run_id,
                    instruction.quest_id,
                    instruction.party_member_id,
                    instruction.task_id,
                    instruction.sender.as_str(),
                    instruction.content,
                    instruction.created_at.to_rfc3339(),
                ],
            )?;

            if sender == InstructionSender::User {
                insert_leader_event_tx(
                    tx,
                    &run.id,
                    &run.quest_id,
                    LeaderEventKind::AdditionalInstruction,
                    instruction.task_id.as_deref(),
                    &format!(
                        "User queued an additional instruction for member '{}' [{}]: {}",
                        member.name, member.planned_member_id, instruction.content
                    ),
                    now,
                )?;
            }

            Ok(instruction)
        })
    }

    fn list_pending_member_instructions(
        &self,
        run_id: &str,
        party_member_id: &str,
    ) -> Result<Vec<MemberInstruction>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, run_id, quest_id, party_member_id, task_id, sender,
                    content, delivered, created_at, delivered_at
             FROM quest_member_instructions
             WHERE run_id = ?1 AND party_member_id = ?2 AND delivered = 0
             ORDER BY created_at ASC",
            )?;
            let rows =
                stmt.query_map(params![run_id, party_member_id], row_to_member_instruction)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        })
    }

    fn list_run_member_instructions(
        &self,
        run_id: &str,
        include_delivered: bool,
    ) -> Result<Vec<MemberInstruction>> {
        self.with_conn(|conn| {
            let sql = if include_delivered {
                "SELECT id, run_id, quest_id, party_member_id, task_id, sender,
                    content, delivered, created_at, delivered_at
             FROM quest_member_instructions
             WHERE run_id = ?1
             ORDER BY created_at ASC"
            } else {
                "SELECT id, run_id, quest_id, party_member_id, task_id, sender,
                    content, delivered, created_at, delivered_at
             FROM quest_member_instructions
             WHERE run_id = ?1 AND delivered = 0
             ORDER BY created_at ASC"
            };
            let mut stmt = conn.prepare(sql)?;
            let rows = stmt.query_map(params![run_id], row_to_member_instruction)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        })
    }

    fn mark_member_instructions_delivered(&self, instruction_ids: &[String]) -> Result<()> {
        if instruction_ids.is_empty() {
            return Ok(());
        }
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let now = Utc::now().to_rfc3339();
            for iid in instruction_ids {
                tx.execute(
                    "UPDATE quest_member_instructions
                 SET delivered = 1, delivered_at = ?2
                 WHERE id = ?1",
                    params![iid, now],
                )?;
            }
            Ok(())
        })
    }

    fn record_quota_exceeded(
        &self,
        task_id: &str,
        expected_project_id: &str,
        error: &str,
        pause_run: bool,
    ) -> Result<(QuestRun, QuestTaskRuntime, Vec<String>)> {
        let clean_err = ContextManager::sanitize_text(error.trim());
        let err_msg = if clean_err.is_empty() {
            "Provider quota exceeded".to_string()
        } else {
            clean_err
        };

        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let mut task = get_task_conn(tx, task_id)?
                .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' not found"))?;
            let mut run = get_quest_run_conn(tx, &task.run_id)?
                .ok_or_else(|| anyhow::anyhow!("Quest run '{}' not found", task.run_id))?;
            verify_quest_scope_and_leader_tx(tx, &run.quest_id, expected_project_id, None)?;

            if !run.status.is_active() {
                bail!(
                    "Cannot record quota failure while quest run '{}' is in status '{}'",
                    run.id,
                    run.status.as_str()
                );
            }
            if !matches!(
                task.status,
                QuestTaskStatus::Ready
                    | QuestTaskStatus::Running
                    | QuestTaskStatus::CompletionReported
            ) {
                bail!(
                    "Cannot record quota failure on task '{}' in status '{}'",
                    task.planned_task_id,
                    task.status.as_str()
                );
            }

            let now = Utc::now();
            let now_str = now.to_rfc3339();
            if let Some(ref aid) = task.active_attempt_id {
                tx.execute(
                    "UPDATE task_attempts
                 SET status = 'failed', failure_kind = 'quota_exhausted',
                     error = ?2, finished_at = ?3
                 WHERE id = ?1",
                    params![aid, err_msg, now_str],
                )?;
            }

            task.status = QuestTaskStatus::Failed;
            task.active_attempt_id = None;
            task.failure_kind = Some(TaskFailureKind::QuotaExhausted);
            task.error = Some(err_msg.clone());
            task.finished_at = Some(now);
            task.updated_at = now;

            tx.execute(
                "UPDATE quest_tasks
             SET status = 'failed', active_attempt_id = NULL,
                 failure_kind = 'quota_exhausted', error = ?2,
                 finished_at = ?3, updated_at = ?3
             WHERE id = ?1",
                params![task.id, err_msg, now_str],
            )?;
            tx.execute(
                "UPDATE party_members
             SET current_task_id = NULL, current_attempt_id = NULL,
                 status = 'failed', updated_at = ?2
             WHERE id = ?1",
                params![task.assigned_party_member_id, now_str],
            )?;

            insert_leader_event_tx(
                tx,
                &run.id,
                &run.quest_id,
                LeaderEventKind::QuotaExceeded,
                Some(&task.id),
                &format!(
                    "Task [{}] '{}' failed due to provider quota limit: {}",
                    task.planned_task_id, task.title, err_msg
                ),
                now,
            )?;

            let all_tasks = list_tasks_tx(tx, &run.id)?;
            let eval = evaluate_dag_schedule(&all_tasks);
            for (blocked_id, block_reason) in &eval.block_due_to_deps {
                tx.execute(
                    "UPDATE quest_tasks
                 SET status = 'blocked', blocker_reason = ?2, updated_at = ?3
                 WHERE id = ?1",
                    params![blocked_id, block_reason, now_str],
                )?;
                insert_leader_event_tx(
                    tx,
                    &run.id,
                    &run.quest_id,
                    LeaderEventKind::TaskBlocked,
                    Some(blocked_id),
                    block_reason,
                    now,
                )?;
            }

            let mut sessions_to_cancel = Vec::new();
            if pause_run {
                sessions_to_cancel = list_in_flight_session_ids_tx(tx, &run.id)?;
                if sessions_to_cancel.is_empty() {
                    run.status = QuestRunStatus::Paused;
                    run.updated_at = now;
                    tx.execute(
                        "UPDATE quest_runs SET status = 'paused', updated_at = ?2 WHERE id = ?1",
                        params![run.id, now_str],
                    )?;
                    tx.execute(
                        "UPDATE quests SET status = 'paused', updated_at = ?2 WHERE id = ?1",
                        params![run.quest_id, now_str],
                    )?;
                } else {
                    run.status = QuestRunStatus::Pausing;
                    run.updated_at = now;
                    tx.execute(
                        "UPDATE quest_runs SET status = 'pausing', updated_at = ?2 WHERE id = ?1",
                        params![run.id, now_str],
                    )?;
                }
            }

            Ok((run, task, sessions_to_cancel))
        })
    }

    fn recover_quota_exceeded_task(
        &self,
        task_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        new_member_id: Option<&str>,
        model_override: Option<PartyMemberModelOverride>,
        resume_run_if_paused: bool,
    ) -> Result<(QuestRun, QuestTaskRuntime, PartyMemberRuntime)> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {

        let mut task = get_task_conn(tx, task_id)?
            .ok_or_else(|| anyhow::anyhow!("Task '{task_id}' not found"))?;
        let mut run = get_quest_run_conn(tx, &task.run_id)?
            .ok_or_else(|| anyhow::anyhow!("Quest run '{}' not found", task.run_id))?;
        verify_quest_scope_and_leader_tx(
            tx,
            &run.quest_id,
            expected_project_id,
            acting_leader_session_id,
        )?;

        if !matches!(run.status, QuestRunStatus::Running | QuestRunStatus::Paused) {
            bail!(
                "Cannot recover quota-exceeded task while run '{}' is in status '{}'",
                run.id,
                run.status.as_str()
            );
        }
        if task.status != QuestTaskStatus::Failed
            || task.failure_kind != Some(TaskFailureKind::QuotaExhausted)
            || task.active_attempt_id.is_some()
        {
            bail!(
                "Task '{}' is not in recoverable quota_exhausted state (status='{}', failure_kind={:?})",
                task.planned_task_id,
                task.status.as_str(),
                task.failure_kind.map(|f| f.as_str())
            );
        }

        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let all_tasks_before = list_tasks_tx(tx, &run.id)?;
        let old_member_id = task.assigned_party_member_id.clone();

        let mut target_member = if let Some(mid) = new_member_id {
            let resolved = resolve_approved_member_tx(tx, &run.id, mid)?;
            task.assigned_party_member_id = resolved.id.clone();
            resolved
        } else {
            resolve_approved_member_tx(tx, &run.id, &task.assigned_party_member_id)?
        };

        if let Some(ov) = model_override {
            target_member = apply_member_model_override_tx(tx, target_member, ov, now)?;
        }

        // Refund the quota-failed attempt against retry budget so recovery after model/member switch succeeds.
        let restored_attempt_count = task.attempt_count.saturating_sub(1);
        tx.execute(
            "UPDATE quest_tasks
             SET assigned_party_member_id = ?2,
                 status = 'pending',
                 active_attempt_id = NULL,
                 attempt_count = ?3,
                 result_summary = NULL,
                 artifacts_json = '[]',
                 blocker_reason = NULL,
                 failure_kind = NULL,
                 error = NULL,
                 finished_at = NULL,
                 updated_at = ?4
             WHERE id = ?1",
            params![
                task.id,
                task.assigned_party_member_id,
                restored_attempt_count as i64,
                now_str,
            ],
        )?;

        if old_member_id != target_member.id {
            tx.execute(
                "UPDATE party_members
                 SET status = 'idle', current_task_id = NULL, updated_at = ?2
                 WHERE id = ?1 AND status IN ('failed', 'blocked')",
                params![old_member_id, now_str],
            )?;
            tx.execute(
                "UPDATE quest_member_instructions
                 SET party_member_id = ?2
                 WHERE run_id = ?1 AND task_id = ?3 AND party_member_id = ?4 AND delivered = 0",
                params![run.id, target_member.id, task.id, old_member_id],
            )?;
        }
        tx.execute(
            "UPDATE party_members
             SET status = 'idle', current_task_id = NULL, updated_at = ?2
             WHERE id = ?1 AND status IN ('failed', 'blocked', 'paused')",
            params![target_member.id, now_str],
        )?;
        if matches!(
            target_member.status,
            PartyMemberStatus::Failed | PartyMemberStatus::Blocked | PartyMemberStatus::Paused
        ) {
            target_member.status = PartyMemberStatus::Idle;
            target_member.current_task_id = None;
            target_member.updated_at = now;
        }

        reset_scheduler_blocked_dependents_tx(tx, &all_tasks_before, Some(&task.id), &now_str)?;

        let all_tasks = list_tasks_tx(tx, &run.id)?;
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

        if resume_run_if_paused && run.status == QuestRunStatus::Paused {
            verify_approved_plan_active_tx(tx, &run)?;
            run.status = QuestRunStatus::Running;
            run.updated_at = now;
            tx.execute(
                "UPDATE quest_runs SET status = 'running', updated_at = ?2 WHERE id = ?1",
                params![run.id, now_str],
            )?;
            tx.execute(
                "UPDATE quests SET status = 'running', updated_at = ?2 WHERE id = ?1",
                params![run.quest_id, now_str],
            )?;
            tx.execute(
                "UPDATE party_members SET status = 'idle', updated_at = ?2
                 WHERE run_id = ?1 AND status = 'paused'",
                params![run.id, now_str],
            )?;
            tx.execute(
                "UPDATE quest_tasks SET status = 'ready', updated_at = ?2
                 WHERE run_id = ?1 AND status = 'interrupted'",
                params![run.id, now_str],
            )?;
        }

        if acting_leader_session_id.is_none() {
            insert_leader_event_tx(
                tx,
                &run.id,
                &run.quest_id,
                LeaderEventKind::RunRecovered,
                Some(&task.id),
                &format!(
                    "Recovered task [{}] '{}' from quota failure (assigned to '{}').",
                    task.planned_task_id, task.title, target_member.name
                ),
                now,
            )?;
        }

        let updated_task = get_task_conn(tx, &task.id)?
            .ok_or_else(|| anyhow::anyhow!("Task missing after quota recovery"))?;
        Ok((run, updated_task, target_member))
        })
    }

    fn resume_quest_run(&self, run_id: &str, expected_project_id: &str) -> Result<QuestRun> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let mut run = get_quest_run_conn(tx, run_id)?
                .ok_or_else(|| anyhow::anyhow!("Quest run '{run_id}' not found"))?;

            verify_quest_scope_and_leader_tx(tx, &run.quest_id, expected_project_id, None)?;
            if run.status != QuestRunStatus::Paused {
                bail!(
                    "Quest run '{run_id}' cannot be resumed from status '{}'",
                    run.status.as_str()
                );
            }
            verify_approved_plan_active_tx(tx, &run)?;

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
            // Return Interrupted tasks to Pending and re-evaluate DAG prerequisites on explicit
            // user resume so only dependency-satisfied tasks are promoted to Ready (without
            // auto-relaunching user-stopped tasks while Running or bypassing newly added deps).
            let now_str = now.to_rfc3339();
            tx.execute(
                "UPDATE quest_tasks SET status = 'pending', updated_at = ?2
             WHERE run_id = ?1 AND status = 'interrupted'",
                params![run.id, now_str],
            )?;
            let all_tasks = list_tasks_tx(tx, &run.id)?;
            let eval = evaluate_dag_schedule(&all_tasks);
            for ready_id in &eval.promote_to_ready {
                tx.execute(
                    "UPDATE quest_tasks SET status = 'ready', updated_at = ?2 WHERE id = ?1",
                    params![ready_id, now_str],
                )?;
            }
            Ok(run)
        })
    }

    fn complete_quest_run(&self, quest_id: &str, expected_project_id: &str) -> Result<QuestRun> {
        self.complete_quest_run_with_report(quest_id, expected_project_id, None)
    }

    fn complete_quest_run_with_report(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        final_report: Option<QuestCompletionReportInput>,
    ) -> Result<QuestRun> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {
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
            let mut run = get_latest_quest_run_conn(tx, quest_id)?
                .ok_or_else(|| anyhow::anyhow!("No run found for quest '{quest_id}'"))?;
            if run.status != QuestRunStatus::AwaitingCompletion {
                bail!(
                    "Quest run '{}' is not awaiting completion (status='{}')",
                    run.id,
                    run.status.as_str()
                );
            }
            let now = Utc::now();
            if let Some(mut input) = final_report {
                input.ready_for_completion = true;
                let report = input.into_report(now);
                if !report.summary.is_empty() {
                    run.leader_summary = Some(report.summary.clone());
                }
                run.completion_report = Some(report);
            }
            let report_json = run
                .completion_report
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;

            run.status = QuestRunStatus::Completed;
            run.finished_at = Some(now);
            run.updated_at = now;
            tx.execute(
                "UPDATE quest_runs
                 SET status = 'completed', leader_summary = ?2, completion_report_json = ?3,
                     finished_at = ?4, updated_at = ?4
                 WHERE id = ?1",
                params![run.id, run.leader_summary, report_json, now.to_rfc3339()],
            )?;
            tx.execute(
                "UPDATE quests SET status = 'completed', updated_at = ?2 WHERE id = ?1",
                params![quest_id, now.to_rfc3339()],
            )?;
            Ok(run)
        })
    }

    fn get_quest_by_leader_session(
        &self,
        leader_session_id: &str,
    ) -> Result<Option<(String, String)>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT id, project_id FROM quests WHERE leader_session_id = ?1 LIMIT 1",
                params![leader_session_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(Into::into)
        })
    }

    fn recover_interrupted_runs_on_startup(&self) -> Result<usize> {
        let report = self.recover_interrupted_runs_detailed()?;
        Ok(report.recovered_runs.len())
    }

    fn recover_interrupted_runs_detailed(&self) -> Result<StartupRecoveryReport> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let now = Utc::now();
            let now_str = now.to_rfc3339();

            let out = pause_active_quest_runs_tx(tx, &now_str)?;

            let mut tasks_by_run: HashMap<String, Vec<(String, String)>> = HashMap::new();
            for (tid, rid, ptid) in out.interrupted_tasks {
                tasks_by_run.entry(rid).or_default().push((tid, ptid));
            }

            let mut recovered_runs = Vec::with_capacity(out.interrupted_runs.len());
            for (rid, qid) in out.interrupted_runs {
                let pairs = tasks_by_run.remove(&rid).unwrap_or_default();
                let interrupted_task_ids: Vec<String> =
                    pairs.iter().map(|(id, _)| id.clone()).collect();
                let interrupted_planned_task_ids: Vec<String> =
                    pairs.iter().map(|(_, pid)| pid.clone()).collect();
                let summary = if interrupted_planned_task_ids.is_empty() {
                    "Application restarted while Quest run was active; run was paused safely for manual resume."
                        .to_string()
                } else {
                    format!(
                        "Application restarted while Quest run was active; interrupted task(s) [{}] were marked interrupted and run was paused for manual resume.",
                        interrupted_planned_task_ids.join(", ")
                    )
                };
                insert_leader_event_tx(
                    tx,
                    &rid,
                    &qid,
                    LeaderEventKind::RunInterrupted,
                    None,
                    &summary,
                    now,
                )?;
                recovered_runs.push(RecoveredRunSummary {
                    run_id: rid,
                    quest_id: qid,
                    interrupted_task_ids,
                    interrupted_planned_task_ids,
                });
            }

            Ok(StartupRecoveryReport {
                recovered_runs,
                interrupted_tasks_count: out.interrupted_tasks_count,
                interrupted_attempts_count: out.interrupted_attempts_count,
        })
        })
    }

    fn count_active_quest_runs_and_tasks(&self) -> Result<(usize, usize)> {
        self.with_conn(|conn| {
            let active_runs: i64 = conn.query_row(
                "SELECT COUNT(*) FROM quest_runs WHERE status IN ('running', 'pausing')",
                [],
                |r| r.get(0),
            )?;
            let active_tasks: i64 = conn.query_row(
                "SELECT COUNT(*) FROM quest_tasks
             WHERE status IN ('running', 'completion_reported') OR active_attempt_id IS NOT NULL",
                [],
                |r| r.get(0),
            )?;
            Ok((active_runs.max(0) as usize, active_tasks.max(0) as usize))
        })
    }

    fn pause_all_active_quest_runs_for_disable(&self) -> Result<DisableQuestRunsReport> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let now = Utc::now();
            let now_str = now.to_rfc3339();

            let out = pause_active_quest_runs_tx(tx, &now_str)?;

            let mut tasks_by_run: HashMap<String, Vec<String>> = HashMap::new();
            for (_tid, rid, ptid) in out.interrupted_tasks {
                tasks_by_run.entry(rid).or_default().push(ptid);
            }

            let paused_runs_count = out.interrupted_runs.len();
            for (rid, qid) in out.interrupted_runs {
                let interrupted_planned_task_ids = tasks_by_run.remove(&rid).unwrap_or_default();
                let summary = if interrupted_planned_task_ids.is_empty() {
                    "Quest extension was disabled while Quest run was active; run was paused safely for manual resume."
                        .to_string()
                } else {
                    format!(
                        "Quest extension was disabled while Quest run was active; interrupted task(s) [{}] were marked interrupted and run was paused for manual resume.",
                        interrupted_planned_task_ids.join(", ")
                    )
                };
                insert_leader_event_tx(
                    tx,
                    &rid,
                    &qid,
                    LeaderEventKind::RunInterrupted,
                    None,
                    &summary,
                    now,
                )?;
            }

            Ok(DisableQuestRunsReport {
                paused_runs_count,
                interrupted_tasks_count: out.interrupted_tasks_count,
                interrupted_attempts_count: out.interrupted_attempts_count,
                session_ids_to_cancel: out.active_session_ids,
        })
        })
    }

    fn list_recoverable_runs(&self, project_id: Option<&str>) -> Result<Vec<QuestRun>> {
        self.with_conn(|conn| {
            let cols_prefixed = QUEST_RUN_COLS
                .split(", ")
                .map(|c| format!("r.{c}"))
                .collect::<Vec<_>>()
                .join(", ");
            if let Some(pid) = project_id {
                let sql = format!(
                    "SELECT {cols_prefixed}
                 FROM quest_runs r
                 JOIN quests q ON q.id = r.quest_id
                 WHERE q.project_id = ?1 AND r.status = 'paused'
                 ORDER BY r.updated_at DESC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![pid], row_to_quest_run)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            } else {
                let sql = format!(
                    "SELECT {cols_prefixed}
                 FROM quest_runs r
                 WHERE r.status = 'paused'
                 ORDER BY r.updated_at DESC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], row_to_quest_run)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            }
        })
    }

    fn list_pending_leader_events(&self, run_id: &str) -> Result<Vec<LeaderEvent>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, run_id, quest_id, kind, task_id, summary, delivered, created_at, delivered_at
                 FROM quest_leader_events
                 WHERE run_id = ?1 AND delivered = 0
                 ORDER BY created_at ASC",
            )?;
            let rows = stmt.query_map(params![run_id], row_to_leader_event)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        })
    }

    fn list_leader_events(&self, run_id: &str) -> Result<Vec<LeaderEvent>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, run_id, quest_id, kind, task_id, summary, delivered, created_at, delivered_at
                 FROM quest_leader_events
                 WHERE run_id = ?1
                 ORDER BY created_at ASC",
            )?;
            let rows = stmt.query_map(params![run_id], row_to_leader_event)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        })
    }

    fn mark_leader_events_delivered(&self, event_ids: &[String]) -> Result<()> {
        if event_ids.is_empty() {
            return Ok(());
        }
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let now = Utc::now().to_rfc3339();
            for eid in event_ids {
                tx.execute(
                    "UPDATE quest_leader_events SET delivered = 1, delivered_at = ?2 WHERE id = ?1",
                    params![eid, now],
                )?;
            }
            Ok(())
        })
    }

    fn record_leader_evaluation(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: &str,
        summary: &str,
        ready_for_completion: bool,
    ) -> Result<QuestRun> {
        self.record_leader_completion_report(
            quest_id,
            expected_project_id,
            acting_leader_session_id,
            QuestCompletionReportInput {
                summary: summary.to_string(),
                ready_for_completion,
                ..Default::default()
            },
        )
    }

    fn record_leader_completion_report(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: &str,
        report_input: QuestCompletionReportInput,
    ) -> Result<QuestRun> {
        let now = Utc::now();
        let ready_for_completion = report_input.ready_for_completion;
        let report = report_input.into_report(now);
        if report.summary.is_empty() {
            bail!("Evaluation summary must be non-empty");
        }
        self.with_tx(TransactionBehavior::Immediate, |tx| {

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

        let mut run = get_latest_quest_run_conn(tx, quest_id)?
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

        let report_json = serde_json::to_string(&report)?;
        run.leader_summary = Some(report.summary.clone());
        run.completion_report = Some(report);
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
            let all_tasks = list_tasks_tx(tx, &run.id)?;
            let eval = evaluate_dag_schedule(&all_tasks);
            if !eval.all_tasks_completed {
                bail!(
                    "Cannot mark quest '{quest_id}' ready for completion while incomplete, failed, or blocked tasks remain"
                );
            }
            run.status = QuestRunStatus::AwaitingCompletion;
            tx.execute(
                "UPDATE quest_runs
                 SET status = 'awaiting_completion', leader_summary = ?2,
                     completion_report_json = ?3, updated_at = ?4
                 WHERE id = ?1",
                params![run.id, run.leader_summary, report_json, now.to_rfc3339()],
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
                 SET status = 'running', leader_summary = ?2,
                     completion_report_json = ?3, updated_at = ?4
                 WHERE id = ?1",
                params![run.id, run.leader_summary, report_json, now.to_rfc3339()],
            )?;
            tx.execute(
                "UPDATE quests SET status = 'running', updated_at = ?2 WHERE id = ?1",
                params![quest_id, now.to_rfc3339()],
            )?;
        } else {
            tx.execute(
                "UPDATE quest_runs
                 SET leader_summary = ?2, completion_report_json = ?3, updated_at = ?4
                 WHERE id = ?1",
                params![run.id, run.leader_summary, report_json, now.to_rfc3339()],
            )?;
        }

        Ok(run)
        })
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
        bail!("Session '{acting_session_id}' is not authorized for attempt '{acting_attempt_id}'");
    }
    Ok((task, attempt))
}

struct PauseActiveRunsTxOutput {
    interrupted_runs: Vec<(String, String)>,
    interrupted_tasks: Vec<(String, String, String)>,
    interrupted_tasks_count: usize,
    interrupted_attempts_count: usize,
    active_session_ids: Vec<String>,
}

/// Shared SQL state-transition helper used by both [`Storage::recover_interrupted_runs_detailed`]
/// and [`Storage::pause_all_active_quest_runs_for_disable`] so status and attempt-count semantics
/// remain strictly identical.
fn pause_active_quest_runs_tx(
    tx: &rusqlite::Transaction<'_>,
    now_str: &str,
) -> Result<PauseActiveRunsTxOutput> {
    let mut run_stmt =
        tx.prepare("SELECT id, quest_id FROM quest_runs WHERE status IN ('running', 'pausing')")?;
    let interrupted_runs: Vec<(String, String)> = run_stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(run_stmt);

    let mut task_stmt = tx.prepare(
        "SELECT id, run_id, planned_task_id FROM quest_tasks
         WHERE status IN ('running', 'completion_reported') OR active_attempt_id IS NOT NULL",
    )?;
    let interrupted_tasks: Vec<(String, String, String)> = task_stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(task_stmt);

    // Collect active Party Member and Party Leader session IDs BEFORE mutating row statuses.
    let mut active_session_ids = Vec::new();
    let mut seen_sessions = std::collections::HashSet::new();

    let mut member_sess_stmt = tx.prepare(
        "SELECT DISTINCT session_id FROM party_members
         WHERE session_id IS NOT NULL
           AND (status IN ('working', 'waiting_approval')
                OR current_attempt_id IS NOT NULL
                OR (run_id IN (SELECT id FROM quest_runs WHERE status IN ('running', 'pausing'))
                    AND session_id IN (
                        SELECT id FROM sessions WHERE status IN ('running', 'waiting_approval', 'waiting_input')
                    )))",
    )?;
    for row in member_sess_stmt.query_map([], |r| r.get::<_, String>(0))? {
        let sid = row?;
        if seen_sessions.insert(sid.clone()) {
            active_session_ids.push(sid);
        }
    }
    drop(member_sess_stmt);

    let mut leader_sess_stmt = tx.prepare(
        "SELECT DISTINCT q.leader_session_id FROM quests q
         WHERE q.leader_session_id IS NOT NULL
           AND (q.status = 'running'
                OR q.id IN (SELECT quest_id FROM quest_runs WHERE status IN ('running', 'pausing')))",
    )?;
    for row in leader_sess_stmt.query_map([], |r| r.get::<_, String>(0))? {
        let sid = row?;
        if seen_sessions.insert(sid.clone()) {
            active_session_ids.push(sid);
        }
    }
    drop(leader_sess_stmt);

    tx.execute(
        "UPDATE quest_runs SET status = 'paused', updated_at = ?1
         WHERE status IN ('running', 'pausing')",
        params![now_str],
    )?;
    tx.execute(
        "UPDATE quests SET status = 'paused', updated_at = ?1
         WHERE status = 'running'",
        params![now_str],
    )?;
    let interrupted_tasks_count = tx.execute(
        "UPDATE quest_tasks
         SET status = 'interrupted', active_attempt_id = NULL,
             attempt_count = MAX(attempt_count - 1, 0), updated_at = ?1
         WHERE status IN ('running', 'completion_reported') OR active_attempt_id IS NOT NULL",
        params![now_str],
    )?;
    let interrupted_attempts_count = tx.execute(
        "UPDATE task_attempts
         SET status = 'interrupted', finished_at = COALESCE(finished_at, ?1)
         WHERE status IN ('running', 'completion_reported') OR finished_at IS NULL",
        params![now_str],
    )?;
    tx.execute(
        "UPDATE party_members
         SET status = 'paused', current_task_id = NULL, current_attempt_id = NULL, updated_at = ?1
         WHERE status IN ('working', 'waiting_approval') OR current_attempt_id IS NOT NULL",
        params![now_str],
    )?;

    Ok(PauseActiveRunsTxOutput {
        interrupted_runs,
        interrupted_tasks,
        interrupted_tasks_count,
        interrupted_attempts_count,
        active_session_ids,
    })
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

fn get_quest_run_conn(conn: &rusqlite::Connection, run_id: &str) -> Result<Option<QuestRun>> {
    let sql = format!("SELECT {QUEST_RUN_COLS} FROM quest_runs WHERE id = ?1");
    conn.query_row(&sql, params![run_id], row_to_quest_run)
        .optional()
        .map_err(Into::into)
}

fn get_latest_quest_run_conn(
    conn: &rusqlite::Connection,
    quest_id: &str,
) -> Result<Option<QuestRun>> {
    let sql = format!(
        "SELECT {QUEST_RUN_COLS} FROM quest_runs WHERE quest_id = ?1 ORDER BY started_at DESC LIMIT 1"
    );
    conn.query_row(&sql, params![quest_id], row_to_quest_run)
        .optional()
        .map_err(Into::into)
}

fn get_task_conn(conn: &rusqlite::Connection, task_id: &str) -> Result<Option<QuestTaskRuntime>> {
    conn.query_row(
        "SELECT id, run_id, quest_id, planned_task_id, title, description,
                assigned_party_member_id, depends_on_json, can_run_parallel,
                acceptance_criteria_json, status, active_attempt_id, attempt_count,
                max_retries, result_summary, artifacts_json, progress_notes_json,
                blocker_reason, failure_kind, error, started_at, finished_at, updated_at
         FROM quest_tasks WHERE id = ?1",
        params![task_id],
        row_to_quest_task,
    )
    .optional()
    .map_err(Into::into)
}

fn verify_quest_scope_and_leader_tx(
    tx: &rusqlite::Transaction<'_>,
    quest_id: &str,
    expected_project_id: &str,
    acting_leader_session_id: Option<&str>,
) -> Result<()> {
    let (proj_id, leader_sid): (String, Option<String>) = tx
        .query_row(
            "SELECT project_id, leader_session_id FROM quests WHERE id = ?1",
            params![quest_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| anyhow::anyhow!("Quest '{quest_id}' not found"))?;
    if proj_id != expected_project_id {
        bail!("Quest '{quest_id}' does not belong to the active project");
    }
    if let Some(sid) = acting_leader_session_id {
        if leader_sid.as_deref() != Some(sid) {
            bail!("Session '{sid}' is not the authorized Party Leader for quest '{quest_id}'");
        }
    }
    Ok(())
}

fn verify_approved_plan_active_tx(tx: &rusqlite::Transaction<'_>, run: &QuestRun) -> Result<()> {
    let approved_plan_id: Option<String> = tx
        .query_row(
            "SELECT approved_plan_id FROM quests WHERE id = ?1",
            params![run.quest_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if approved_plan_id.as_deref() != Some(run.plan_id.as_str()) {
        bail!(
            "Quest run '{}' cannot proceed: approved plan '{}' is no longer active",
            run.id,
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
        bail!(
            "Quest run '{}' cannot proceed: a pending replacement plan awaits approval",
            run.id
        );
    }
    Ok(())
}

fn retry_runtime_task_tx(
    tx: &rusqlite::Transaction<'_>,
    task_id: &str,
    expected_project_id: &str,
    acting_leader_session_id: Option<&str>,
) -> Result<(QuestRun, QuestTaskRuntime)> {
    let task =
        get_task_conn(tx, task_id)?.ok_or_else(|| anyhow::anyhow!("quest task not found"))?;
    let run = get_quest_run_conn(tx, &task.run_id)?
        .ok_or_else(|| anyhow::anyhow!("quest run not found"))?;

    verify_quest_scope_and_leader_tx(
        tx,
        &run.quest_id,
        expected_project_id,
        acting_leader_session_id,
    )?;
    if !matches!(run.status, QuestRunStatus::Running | QuestRunStatus::Paused) {
        bail!(
            "cannot retry task while quest run is in '{}' state",
            run.status.as_str()
        );
    }
    verify_approved_plan_active_tx(tx, &run)?;
    if !matches!(
        task.status,
        QuestTaskStatus::Failed | QuestTaskStatus::Blocked
    ) || task.active_attempt_id.is_some()
    {
        bail!(
            "task '{}' is in '{}' state and cannot be retried",
            task.planned_task_id,
            task.status.as_str()
        );
    }
    let all_tasks_before = list_tasks_tx(tx, &run.id)?;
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

    reset_scheduler_blocked_dependents_tx(tx, &all_tasks_before, Some(&task.id), &now_str)?;

    let all_tasks = list_tasks_tx(tx, &run.id)?;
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

    let updated_task = get_task_conn(tx, &task.id)?
        .ok_or_else(|| anyhow::anyhow!("quest task missing after retry"))?;
    Ok((run, updated_task))
}

fn update_runtime_task_tx(
    tx: &rusqlite::Transaction<'_>,
    task_id: &str,
    expected_project_id: &str,
    acting_leader_session_id: Option<&str>,
    update: DynamicTaskUpdate,
) -> Result<(QuestRun, QuestTaskRuntime)> {
    let mut task =
        get_task_conn(tx, task_id)?.ok_or_else(|| anyhow::anyhow!("Task '{task_id}' not found"))?;
    let run = get_quest_run_conn(tx, &task.run_id)?
        .ok_or_else(|| anyhow::anyhow!("Quest run '{}' not found", task.run_id))?;
    verify_run_mutable_tx(
        tx,
        &run,
        expected_project_id,
        acting_leader_session_id,
        false,
        false,
    )?;

    if task.status.is_in_flight() || task.active_attempt_id.is_some() {
        bail!(
            "Cannot update task '{}' while an attempt is in flight (status='{}')",
            task.planned_task_id,
            task.status.as_str()
        );
    }
    if matches!(
        task.status,
        QuestTaskStatus::Completed | QuestTaskStatus::Cancelled
    ) {
        bail!(
            "Cannot update task '{}' in terminal status '{}'",
            task.planned_task_id,
            task.status.as_str()
        );
    }

    let all_tasks_before = list_tasks_tx(tx, &run.id)?;
    let was_dep_blocked = crate::runtime::is_dependency_blocked(&task, &all_tasks_before);
    let old_member_id = task.assigned_party_member_id.clone();

    if let Some(title) = update.title {
        let clean = ContextManager::sanitize_text(title.trim());
        if clean.is_empty() {
            bail!("Task '{}' title must be non-empty", task.planned_task_id);
        }
        task.title = clean;
    }
    if let Some(desc) = update.description {
        task.description = ContextManager::sanitize_text(desc.trim());
    }
    if let Some(ref new_member_ref) = update.assigned_member_id {
        let member = resolve_approved_member_tx(tx, &run.id, new_member_ref)?;
        task.assigned_party_member_id = member.id;
    }
    let deps_changed = if let Some(new_deps) = update.depends_on {
        let changed = new_deps != task.depends_on;
        task.depends_on = new_deps;
        changed
    } else {
        false
    };
    if let Some(parallel) = update.can_run_parallel {
        task.can_run_parallel = parallel;
    }
    if let Some(ac) = update.acceptance_criteria {
        task.acceptance_criteria = ac
            .into_iter()
            .map(|c| ContextManager::sanitize_text(c.trim()))
            .filter(|c| !c.is_empty())
            .collect();
    }
    if let Some(max_retries) = update.max_retries {
        task.max_retries = max_retries.min(10);
    }

    // Validate full DAG before mutating any rows.
    let mut candidate_tasks = all_tasks_before.clone();
    if let Some(slot) = candidate_tasks.iter_mut().find(|t| t.id == task.id) {
        *slot = task.clone();
    }
    validate_runtime_task_dag(&candidate_tasks)?;

    let now = Utc::now();
    let now_str = now.to_rfc3339();

    // Re-check status if dependencies changed.
    if deps_changed {
        if matches!(
            task.status,
            QuestTaskStatus::Ready | QuestTaskStatus::Interrupted
        ) {
            task.status = QuestTaskStatus::Pending;
        } else if was_dep_blocked {
            let latest_attempt_status: Option<String> = tx
                .query_row(
                    "SELECT status FROM task_attempts
                     WHERE task_id = ?1
                     ORDER BY attempt_number DESC LIMIT 1",
                    params![task.id],
                    |r| r.get(0),
                )
                .optional()?;
            if latest_attempt_status.as_deref() != Some("blocked") {
                task.status = QuestTaskStatus::Pending;
                task.blocker_reason = None;
            }
        }
    }

    tx.execute(
        "UPDATE quest_tasks
         SET title = ?2, description = ?3, assigned_party_member_id = ?4,
             depends_on_json = ?5, can_run_parallel = ?6, acceptance_criteria_json = ?7,
             max_retries = ?8, status = ?9, blocker_reason = ?10, updated_at = ?11
         WHERE id = ?1",
        params![
            task.id,
            task.title,
            task.description,
            task.assigned_party_member_id,
            serde_json::to_string(&task.depends_on)?,
            task.can_run_parallel as i64,
            serde_json::to_string(&task.acceptance_criteria)?,
            task.max_retries as i64,
            task.status.as_str(),
            task.blocker_reason,
            now_str,
        ],
    )?;

    if old_member_id != task.assigned_party_member_id {
        tx.execute(
            "UPDATE party_members
             SET status = 'idle', updated_at = ?2
             WHERE id = ?1 AND status IN ('failed', 'blocked') AND current_task_id IS NULL",
            params![old_member_id, now_str],
        )?;
        // Transfer any undelivered task-scoped instructions to the newly assigned member so
        // they are injected when the new assignee runs this task instead of stranding on the old one.
        tx.execute(
            "UPDATE quest_member_instructions
             SET party_member_id = ?2
             WHERE run_id = ?1 AND task_id = ?3 AND party_member_id = ?4 AND delivered = 0",
            params![
                run.id,
                task.assigned_party_member_id,
                task.id,
                old_member_id
            ],
        )?;
    }

    if deps_changed {
        reset_scheduler_blocked_dependents_tx(tx, &all_tasks_before, Some(&task.id), &now_str)?;
    }

    let all_tasks = list_tasks_tx(tx, &run.id)?;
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

    let updated_task = get_task_conn(tx, &task.id)?
        .ok_or_else(|| anyhow::anyhow!("Updated runtime task missing"))?;
    Ok((run, updated_task))
}

fn verify_run_mutable_tx(
    tx: &rusqlite::Transaction<'_>,
    run: &QuestRun,
    expected_project_id: &str,
    acting_leader_session_id: Option<&str>,
    allow_awaiting_completion: bool,
    allow_pausing: bool,
) -> Result<()> {
    verify_quest_scope_and_leader_tx(
        tx,
        &run.quest_id,
        expected_project_id,
        acting_leader_session_id,
    )?;
    let status_ok = matches!(run.status, QuestRunStatus::Running | QuestRunStatus::Paused)
        || (allow_awaiting_completion && run.status == QuestRunStatus::AwaitingCompletion)
        || (allow_pausing && run.status == QuestRunStatus::Pausing);
    if !status_ok {
        bail!(
            "Quest run '{}' cannot be modified in status '{}'",
            run.id,
            run.status.as_str()
        );
    }
    verify_approved_plan_active_tx(tx, run)?;
    Ok(())
}

fn resolve_approved_member_tx(
    tx: &rusqlite::Transaction<'_>,
    run_id: &str,
    member_id_or_planned: &str,
) -> Result<PartyMemberRuntime> {
    let key = member_id_or_planned.trim();
    if key.is_empty() {
        bail!("Party member identifier must be non-empty");
    }
    tx.query_row(
        "SELECT id, run_id, quest_id, planned_member_id, name, role, description,
                provider_id, model, skills_json, approval_mode, constraints_json,
                session_id, workdir_path, branch_name, is_worktree,
                current_task_id, current_attempt_id, status, updated_at
         FROM party_members
         WHERE run_id = ?1 AND (id = ?2 OR planned_member_id = ?2)
         LIMIT 1",
        params![run_id, key],
        row_to_party_member,
    )
    .optional()?
    .ok_or_else(|| {
        anyhow::anyhow!(
            "Member '{key}' is not an approved party member of run '{run_id}'; adding new members requires user plan approval"
        )
    })
}

fn apply_member_model_override_tx(
    tx: &rusqlite::Transaction<'_>,
    mut member: PartyMemberRuntime,
    override_spec: PartyMemberModelOverride,
    now: DateTime<Utc>,
) -> Result<PartyMemberRuntime> {
    if let Some(pid_opt) = override_spec.provider_id {
        member.provider_id = pid_opt
            .as_deref()
            .map(|s| ContextManager::sanitize_text(s.trim()))
            .filter(|s| !s.is_empty());
    }
    if let Some(model_opt) = override_spec.model {
        member.model = model_opt
            .as_deref()
            .map(|s| ContextManager::sanitize_text(s.trim()))
            .filter(|s| !s.is_empty());
    }
    member.updated_at = now;
    let now_str = now.to_rfc3339();
    tx.execute(
        "UPDATE party_members
         SET provider_id = ?2, model = ?3, updated_at = ?4
         WHERE id = ?1",
        params![member.id, member.provider_id, member.model, now_str],
    )?;
    if let Some(ref sid) = member.session_id {
        if let Some(ref pid) = member.provider_id {
            tx.execute(
                "UPDATE sessions SET provider_id = ?2, model = ?3, updated_at = ?4 WHERE id = ?1",
                params![sid, pid, member.model, now_str],
            )?;
        } else {
            tx.execute(
                "UPDATE sessions SET model = ?2, updated_at = ?3 WHERE id = ?1",
                params![sid, member.model, now_str],
            )?;
        }
    }
    Ok(member)
}

fn list_in_flight_session_ids_tx(
    tx: &rusqlite::Transaction<'_>,
    run_id: &str,
) -> Result<Vec<String>> {
    let mut stmt = tx.prepare(
        "SELECT DISTINCT a.session_id
         FROM task_attempts a
         JOIN quest_tasks t ON t.active_attempt_id = a.id
         WHERE t.run_id = ?1 AND t.active_attempt_id IS NOT NULL",
    )?;
    let active_sessions: Vec<String> = stmt
        .query_map(params![run_id], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(active_sessions)
}

fn reset_scheduler_blocked_dependents_tx(
    tx: &rusqlite::Transaction<'_>,
    all_tasks_before: &[QuestTaskRuntime],
    skip_task_id: Option<&str>,
    now_str: &str,
) -> Result<()> {
    for other in all_tasks_before {
        if skip_task_id == Some(other.id.as_str())
            || !crate::runtime::is_dependency_blocked(other, all_tasks_before)
        {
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
    Ok(())
}

fn row_to_quest_run(r: &rusqlite::Row<'_>) -> rusqlite::Result<QuestRun> {
    let status_s: String = r.get(4)?;
    let max_conc: i64 = r.get(6)?;
    let max_ret: i64 = r.get(7)?;
    let report_json: Option<String> = r.get(9)?;
    let failure_reason: Option<String> = r.get(10)?;
    let started: String = r.get(11)?;
    let finished: Option<String> = r.get(12)?;
    let updated: String = r.get(13)?;
    let completion_report = report_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<QuestCompletionReport>(raw).ok());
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
        completion_report,
        failure_reason,
        started_at: parse_dt(started),
        finished_at: parse_opt_dt(finished),
        updated_at: parse_dt(updated),
    })
}

fn row_to_member_instruction(r: &rusqlite::Row<'_>) -> rusqlite::Result<MemberInstruction> {
    let sender_s: String = r.get(5)?;
    let delivered_i: i64 = r.get(7)?;
    let created: String = r.get(8)?;
    let delivered_at: Option<String> = r.get(9)?;
    Ok(MemberInstruction {
        id: r.get(0)?,
        run_id: r.get(1)?,
        quest_id: r.get(2)?,
        party_member_id: r.get(3)?,
        task_id: r.get(4)?,
        sender: InstructionSender::from_str(&sender_s),
        content: r.get(6)?,
        delivered: delivered_i != 0,
        created_at: parse_dt(created),
        delivered_at: parse_opt_dt(delivered_at),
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
