use crate::quest::{
    build_inherited_quest_fields, validate_quest_plan, validate_quest_status_transition,
    PartyMemberProposalKind, PartyMemberProposalResult, PlannedPartyMember, PlannedTask,
    QuestDefinitionUpdate, QuestInheritableSnapshot, QuestInheritanceRequest, QuestPlan,
    QuestPlanStatus, QuestQuestion, QuestQuestionStatus,
};
use crate::runtime::{QuestTaskStatus, TaskArtifact};
use crate::{Quest, QuestConsolidationInput, QuestRuntimeStore, QuestStatus};
use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use same_core::Storage;
use uuid::Uuid;

pub trait QuestCrud {
    fn create_quest(&self, project_id: &str, title: &str, goal: &str) -> Result<Quest>;
    /// Creates a Phase 3 Quest starting in [`QuestStatus::Clarifying`] from a
    /// natural-language user request (and optional inherited context summary).
    fn create_quest_clarifying(
        &self,
        project_id: &str,
        title: &str,
        initial_request: &str,
        context_summary: &str,
    ) -> Result<Quest>;
    fn list_quests(&self, project_id: &str) -> Result<Vec<Quest>>;
    fn list_child_quests(
        &self,
        parent_quest_id: &str,
        expected_project_id: &str,
    ) -> Result<Vec<Quest>>;
    /// Extracts a sanitized preview of inheritable fields (background, context, artifacts,
    /// decisions, unresolved items, constraints) from an existing Quest and its latest Run.
    /// Enforces strict project isolation.
    fn extract_quest_inheritable_snapshot(
        &self,
        parent_quest_id: &str,
        expected_project_id: &str,
    ) -> Result<QuestInheritableSnapshot>;
    /// Creates a new child [`Quest`] in [`QuestStatus::Clarifying`] by selectively inheriting
    /// ONLY the categories opted into via `request.selection` from `request.parent_quest_id`.
    /// Enforces strict project isolation and never copies plan approvals or leader bindings.
    fn create_inherited_quest(
        &self,
        expected_project_id: &str,
        request: QuestInheritanceRequest,
    ) -> Result<Quest>;
    /// Loads the project-scoped [`QuestConsolidationInput`] (Quest metadata, latest Run,
    /// tasks, and answered clarifying questions) used to construct a `QuestExtracted`
    /// Project Memory consolidation prompt.
    fn load_quest_consolidation_input(
        &self,
        quest_id: &str,
        expected_project_id: &str,
    ) -> Result<QuestConsolidationInput>;
    fn get_quest(&self, quest_id: &str) -> Result<Option<Quest>>;
    fn get_quest_scoped(&self, quest_id: &str, expected_project_id: &str) -> Result<Option<Quest>>;
    /// Assigns (or hands over) the authorized Party Leader session for `quest_id`.
    /// Old leader sessions immediately lose write authorization in Core/Gateway.
    fn set_quest_leader_session(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        leader_session_id: &str,
    ) -> Result<Quest>;
    /// Updates a Quest's structured definition (objective, background, success criteria,
    /// constraints, collected context/sources).
    /// - Enforces project boundary and (when `acting_leader_session_id` is `Some`) current leader ownership.
    /// - Automatically invalidates any existing approved plan if `goal`, `success_criteria`,
    ///   or `constraints` changed materially, returning `(quest, true)`.
    fn update_quest_definition(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        update: QuestDefinitionUpdate,
    ) -> Result<(Quest, bool)>;
    fn transition_quest_status(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        next_status: QuestStatus,
    ) -> Result<Quest>;
    /// Creates a new revisioned `Proposed` execution plan for `quest_id` and transitions
    /// the quest to [`QuestStatus::AwaitingApproval`]. Never mutates previously approved plans.
    fn propose_quest_plan(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        summary: String,
        party_members: Vec<PlannedPartyMember>,
        tasks: Vec<PlannedTask>,
    ) -> Result<QuestPlan>;
    /// Proposes adding a new party member or updating an existing member's permissions,
    /// role, skills, or constraints as a pending user-approval [`QuestPlan`] revision.
    ///
    /// Security & autonomy boundary:
    /// - NEVER inserts into or mutates the runtime `party_members` table.
    /// - NEVER mutates an existing `approved` plan revision.
    /// - When the quest is `Running` or `AwaitingCompletion`, keeps the active run intact,
    ///   records the new `Proposed` plan revision (blocking further autonomous mutations
    ///   until resolved), and files an `open` structured approval [`QuestQuestion`].
    /// - In non-running non-terminal states, transitions the quest to `AwaitingApproval`.
    fn propose_party_member_change(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        member: PlannedPartyMember,
        rationale: &str,
    ) -> Result<PartyMemberProposalResult>;
    fn list_quest_plans(&self, quest_id: &str, expected_project_id: &str)
        -> Result<Vec<QuestPlan>>;
    fn get_latest_quest_plan(
        &self,
        quest_id: &str,
        expected_project_id: &str,
    ) -> Result<Option<QuestPlan>>;
    /// Explicitly approves a `Proposed` quest plan revision, freezing any user-customized
    /// party member provider/model/skills/permissions into the immutable approved plan
    /// and transitioning the quest to [`QuestStatus::Approved`].
    fn approve_quest_plan(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        plan_id: &str,
        expected_revision: i64,
        customized_members: Option<Vec<PlannedPartyMember>>,
    ) -> Result<(Quest, QuestPlan)>;
    /// Explicitly rejects a pending `Proposed` plan revision (including mid-run member addition
    /// or permission change proposals). Never mutates an already-approved plan or active runtime
    /// party members.
    fn reject_quest_plan(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        plan_id: &str,
    ) -> Result<(Quest, QuestPlan)>;
    /// Attempts to mutate a plan in place — always rejected for approved plans to enforce immutability.
    fn update_quest_plan_summary(
        &self,
        plan_id: &str,
        expected_project_id: &str,
        summary: &str,
    ) -> Result<()>;
    fn add_quest_question(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        question: String,
        options: Vec<String>,
    ) -> Result<QuestQuestion>;
    fn answer_quest_question(
        &self,
        question_id: &str,
        expected_project_id: &str,
        answer: &str,
    ) -> Result<QuestQuestion>;
    fn dismiss_quest_question(&self, question_id: &str, expected_project_id: &str) -> Result<()>;
    fn list_quest_questions(
        &self,
        quest_id: &str,
        expected_project_id: &str,
    ) -> Result<Vec<QuestQuestion>>;
}

impl QuestCrud for Storage {
    fn create_quest(&self, project_id: &str, title: &str, goal: &str) -> Result<Quest> {
        let now = Utc::now();
        let quest = Quest {
            id: Uuid::new_v4().to_string(),
            project_id: project_id.to_string(),
            title: title.to_string(),
            goal: goal.to_string(),
            instructions: String::new(),
            initial_request: goal.to_string(),
            background: String::new(),
            success_criteria: Vec::new(),
            constraints: Vec::new(),
            context_summary: String::new(),
            context_sources: Vec::new(),
            leader_session_id: None,
            approved_plan_id: None,
            parent_quest_id: None,
            inherited_fields: Vec::new(),
            status: QuestStatus::Active,
            pinned: false,
            created_at: now,
            updated_at: now,
        };
        insert_quest_record(self, &quest)?;
        Ok(quest)
    }

    fn create_quest_clarifying(
        &self,
        project_id: &str,
        title: &str,
        initial_request: &str,
        context_summary: &str,
    ) -> Result<Quest> {
        let now = Utc::now();
        let quest = Quest {
            id: Uuid::new_v4().to_string(),
            project_id: project_id.to_string(),
            title: title.to_string(),
            goal: String::new(),
            instructions: String::new(),
            initial_request: initial_request.to_string(),
            background: String::new(),
            success_criteria: Vec::new(),
            constraints: Vec::new(),
            context_summary: context_summary.to_string(),
            context_sources: Vec::new(),
            leader_session_id: None,
            approved_plan_id: None,
            parent_quest_id: None,
            inherited_fields: Vec::new(),
            status: QuestStatus::Clarifying,
            pinned: false,
            created_at: now,
            updated_at: now,
        };
        insert_quest_record(self, &quest)?;
        Ok(quest)
    }

    fn list_quests(&self, project_id: &str) -> Result<Vec<Quest>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, project_id, title, goal, instructions,
                    initial_request, background, success_criteria_json, constraints_json,
                    context_summary, context_sources_json, leader_session_id, approved_plan_id,
                    parent_quest_id, inherited_fields_json,
                    status, pinned, created_at, updated_at
             FROM quests WHERE project_id = ?1 AND archived = 0
             ORDER BY pinned DESC, updated_at DESC",
            )?;
            let rows = stmt.query_map(params![project_id], row_to_quest)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        })
    }

    fn list_child_quests(
        &self,
        parent_quest_id: &str,
        expected_project_id: &str,
    ) -> Result<Vec<Quest>> {
        if self
            .get_quest_scoped(parent_quest_id, expected_project_id)?
            .is_none()
        {
            return Ok(Vec::new());
        }
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, project_id, title, goal, instructions,
                    initial_request, background, success_criteria_json, constraints_json,
                    context_summary, context_sources_json, leader_session_id, approved_plan_id,
                    parent_quest_id, inherited_fields_json,
                    status, pinned, created_at, updated_at
             FROM quests WHERE parent_quest_id = ?1 AND project_id = ?2
             ORDER BY created_at DESC",
            )?;
            let rows =
                stmt.query_map(params![parent_quest_id, expected_project_id], row_to_quest)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        })
    }

    fn extract_quest_inheritable_snapshot(
        &self,
        parent_quest_id: &str,
        expected_project_id: &str,
    ) -> Result<QuestInheritableSnapshot> {
        let parent = self
            .get_quest_scoped(parent_quest_id, expected_project_id)?
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Parent quest '{parent_quest_id}' not found in the active project scope"
                )
            })?;
        let latest_run = self.get_latest_quest_run(&parent.id, expected_project_id)?;
        let tasks = match latest_run.as_ref() {
            Some(run) => self.list_quest_tasks(&run.id)?,
            None => Vec::new(),
        };

        let mut artifacts: Vec<TaskArtifact> = Vec::new();
        let mut seen_artifacts = std::collections::HashSet::new();
        let mut push_artifact = |art: &TaskArtifact| {
            let clean = art.sanitized();
            if clean.label.is_empty() && clean.value.is_empty() {
                return;
            }
            let key = (
                clean.kind.as_str().to_string(),
                clean.label.to_lowercase(),
                clean.value.clone(),
            );
            if seen_artifacts.insert(key) {
                artifacts.push(clean);
            }
        };

        let mut decisions: Vec<String> = Vec::new();
        let mut seen_decisions = std::collections::HashSet::new();
        let mut unresolved_items: Vec<String> = Vec::new();
        let mut seen_unresolved = std::collections::HashSet::new();

        if let Some(ref run) = latest_run {
            if let Some(ref report) = run.completion_report {
                let clean = report.sanitized();
                for art in &clean.artifacts {
                    push_artifact(art);
                }
                for d in clean.decisions {
                    if seen_decisions.insert(d.to_lowercase()) {
                        decisions.push(d);
                    }
                }
                for u in clean.unresolved_items {
                    if seen_unresolved.insert(u.to_lowercase()) {
                        unresolved_items.push(u);
                    }
                }
            }
        }

        for task in &tasks {
            if task.status == QuestTaskStatus::Completed {
                for art in &task.artifacts {
                    push_artifact(art);
                }
            } else if matches!(
                task.status,
                QuestTaskStatus::Blocked | QuestTaskStatus::Failed | QuestTaskStatus::Interrupted
            ) {
                let detail = task
                    .blocker_reason
                    .as_deref()
                    .or(task.error.as_deref())
                    .unwrap_or("unfinished");
                let item = same_core::context::ContextManager::sanitize_text(&format!(
                    "[{}] {} ({}): {}",
                    task.planned_task_id,
                    task.title,
                    task.status.as_str(),
                    detail
                ));
                if seen_unresolved.insert(item.to_lowercase()) {
                    unresolved_items.push(item);
                }
            }
        }

        Ok(QuestInheritableSnapshot {
            parent_quest_id: parent.id,
            parent_quest_title: same_core::context::ContextManager::sanitize_text(&parent.title),
            background: same_core::context::ContextManager::sanitize_text(&parent.background),
            context_summary: same_core::context::ContextManager::sanitize_text(
                &parent.context_summary,
            ),
            context_sources: parent
                .context_sources
                .iter()
                .map(|s| same_core::context::ContextManager::sanitize_text(s.trim()))
                .filter(|s| !s.is_empty())
                .collect(),
            constraints: parent
                .constraints
                .iter()
                .map(|c| same_core::context::ContextManager::sanitize_text(c.trim()))
                .filter(|c| !c.is_empty())
                .collect(),
            artifacts,
            decisions,
            unresolved_items,
        })
    }

    fn create_inherited_quest(
        &self,
        expected_project_id: &str,
        request: QuestInheritanceRequest,
    ) -> Result<Quest> {
        let snapshot =
            self.extract_quest_inheritable_snapshot(&request.parent_quest_id, expected_project_id)?;
        let inherited = build_inherited_quest_fields(&snapshot, &request)?;
        let now = Utc::now();
        let child = Quest {
            id: Uuid::new_v4().to_string(),
            project_id: expected_project_id.to_string(),
            title: inherited.title,
            goal: String::new(),
            instructions: String::new(),
            initial_request: inherited.initial_request,
            background: inherited.background,
            success_criteria: Vec::new(),
            constraints: inherited.constraints,
            context_summary: inherited.context_summary,
            context_sources: inherited.context_sources,
            leader_session_id: None,
            approved_plan_id: None,
            parent_quest_id: Some(snapshot.parent_quest_id),
            inherited_fields: inherited.inherited_fields,
            status: QuestStatus::Clarifying,
            pinned: false,
            created_at: now,
            updated_at: now,
        };
        self.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            // Re-verify parent quest still exists in the same project atomically.
            let parent_proj: Option<String> = tx
                .query_row(
                    "SELECT project_id FROM quests WHERE id = ?1",
                    params![request.parent_quest_id],
                    |r| r.get(0),
                )
                .optional()?;
            if parent_proj.as_deref() != Some(expected_project_id) {
                anyhow::bail!(
                    "Parent quest '{}' does not belong to the active project",
                    request.parent_quest_id
                );
            }
            insert_quest_record_conn(&tx, &child)?;
            tx.commit()?;
            Ok(child)
        })
    }

    fn load_quest_consolidation_input(
        &self,
        quest_id: &str,
        expected_project_id: &str,
    ) -> Result<QuestConsolidationInput> {
        let quest = self
            .get_quest_scoped(quest_id, expected_project_id)?
            .ok_or_else(|| {
                anyhow::anyhow!("Quest '{quest_id}' not found in the active project scope")
            })?;
        let run = self.get_latest_quest_run(&quest.id, expected_project_id)?;
        let tasks = match run.as_ref() {
            Some(r) => self.list_quest_tasks(&r.id)?,
            None => Vec::new(),
        };
        let answered_questions: Vec<QuestQuestion> = self
            .list_quest_questions(&quest.id, expected_project_id)?
            .into_iter()
            .filter(|q| q.status == QuestQuestionStatus::Answered)
            .collect();
        Ok(QuestConsolidationInput {
            quest,
            run,
            tasks,
            answered_questions,
        })
    }

    fn get_quest(&self, quest_id: &str) -> Result<Option<Quest>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT id, project_id, title, goal, instructions,
                    initial_request, background, success_criteria_json, constraints_json,
                    context_summary, context_sources_json, leader_session_id, approved_plan_id,
                    parent_quest_id, inherited_fields_json,
                    status, pinned, created_at, updated_at
             FROM quests WHERE id = ?1",
                params![quest_id],
                row_to_quest,
            )
            .optional()
            .map_err(Into::into)
        })
    }

    fn get_quest_scoped(&self, quest_id: &str, expected_project_id: &str) -> Result<Option<Quest>> {
        let Some(q) = self.get_quest(quest_id)? else {
            return Ok(None);
        };
        if q.project_id != expected_project_id {
            return Ok(None);
        }
        Ok(Some(q))
    }

    fn set_quest_leader_session(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        leader_session_id: &str,
    ) -> Result<Quest> {
        self.with_tx(TransactionBehavior::Deferred, |tx| {
            let mut quest = get_quest_tx(tx, quest_id)?
                .ok_or_else(|| anyhow::anyhow!("Quest '{quest_id}' not found"))?;
            if quest.project_id != expected_project_id {
                anyhow::bail!("Quest '{quest_id}' does not belong to the active project");
            }
            let session_row: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT project_id, quest_id FROM sessions WHERE id = ?1",
                    params![leader_session_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            match session_row {
                Some((ref sp, ref sq)) if sp == expected_project_id => {
                    if let Some(other_qid) = sq.as_deref() {
                        if other_qid != quest_id {
                            anyhow::bail!(
                                "Session '{leader_session_id}' is already attached to quest '{other_qid}'"
                            );
                        }
                    }
                }
                _ => anyhow::bail!(
                    "Leader session '{leader_session_id}' does not belong to project '{expected_project_id}'"
                ),
            }
            let now = Utc::now();
            // Adopting a legacy `Active` quest into Party Leader management moves it into the
            // structured `Planning` lifecycle so deleting the leader later cannot undo the write gate.
            if quest.status == QuestStatus::Active {
                quest.status = QuestStatus::Planning;
            }
            tx.execute(
                "UPDATE quests SET leader_session_id = ?2, status = ?3, updated_at = ?4 WHERE id = ?1",
                params![
                    quest_id,
                    leader_session_id,
                    quest.status.as_str(),
                    now.to_rfc3339()
                ],
            )?;
            tx.execute(
                "UPDATE sessions SET quest_id = ?2, updated_at = ?3 WHERE id = ?1",
                params![leader_session_id, quest_id, now.to_rfc3339()],
            )?;
            quest.leader_session_id = Some(leader_session_id.to_string());
            quest.updated_at = now;
            Ok(quest)
        })
    }

    fn update_quest_definition(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        update: QuestDefinitionUpdate,
    ) -> Result<(Quest, bool)> {
        self.with_tx(TransactionBehavior::Deferred, |tx| {
            let mut quest = get_quest_tx(tx, quest_id)?
                .ok_or_else(|| anyhow::anyhow!("Quest '{quest_id}' not found"))?;
            if quest.project_id != expected_project_id {
                anyhow::bail!("Quest '{quest_id}' does not belong to the active project");
            }
            if let Some(sid) = acting_leader_session_id {
                if quest.leader_session_id.as_deref() != Some(sid) {
                    anyhow::bail!(
                        "Session '{sid}' is not the authorized Party Leader for quest '{quest_id}'"
                    );
                }
            }
            if matches!(quest.status, QuestStatus::Completed | QuestStatus::Archived) {
                anyhow::bail!(
                    "Cannot modify quest definition in status '{}'",
                    quest.status.as_str()
                );
            }

            let mut premise_changed = false;
            if let Some(t) = update.title {
                let trimmed = t.trim();
                if !trimmed.is_empty() {
                    quest.title = trimmed.to_string();
                }
            }
            if let Some(g) = update.goal {
                let trimmed = g.trim().to_string();
                if trimmed != quest.goal {
                    premise_changed = true;
                    quest.goal = trimmed;
                }
            }
            if let Some(bg) = update.background {
                quest.background = bg.trim().to_string();
            }
            if let Some(sc) = update.success_criteria {
                let cleaned: Vec<String> = sc
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                if cleaned != quest.success_criteria {
                    premise_changed = true;
                    quest.success_criteria = cleaned;
                }
            }
            if let Some(cs) = update.constraints {
                let cleaned: Vec<String> = cs
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                if cleaned != quest.constraints {
                    premise_changed = true;
                    quest.constraints = cleaned;
                }
            }
            if let Some(ctx) = update.context_summary {
                quest.context_summary = ctx.trim().to_string();
            }
            if let Some(srcs) = update.context_sources {
                quest.context_sources = srcs
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }

            let now = Utc::now();
            let mut invalidated = false;
            if premise_changed {
                if matches!(
                    quest.status,
                    QuestStatus::Running | QuestStatus::AwaitingCompletion
                ) {
                    anyhow::bail!(
                        "Cannot change quest objective, success criteria, or constraints while quest is '{}'; pause execution first",
                        quest.status.as_str()
                    );
                }
                let had_approved = quest.approved_plan_id.is_some();
                if let Some(ref pid) = quest.approved_plan_id {
                    tx.execute(
                        "UPDATE quest_plans SET status = 'invalidated', updated_at = ?2 WHERE id = ?1",
                        params![pid, now.to_rfc3339()],
                    )?;
                }
                let pending_invalidated = tx.execute(
                    "UPDATE quest_plans SET status = 'invalidated', updated_at = ?2
                     WHERE quest_id = ?1 AND status IN ('draft', 'proposed')",
                    params![quest.id, now.to_rfc3339()],
                )?;
                if had_approved
                    || pending_invalidated > 0
                    || matches!(
                        quest.status,
                        QuestStatus::Approved | QuestStatus::AwaitingApproval
                    )
                {
                    invalidated = true;
                    quest.approved_plan_id = None;
                    if matches!(
                        quest.status,
                        QuestStatus::Approved | QuestStatus::AwaitingApproval
                    ) {
                        quest.status = QuestStatus::Clarifying;
                    }
                }
            }
            if !invalidated && quest.status == QuestStatus::Clarifying && !quest.goal.is_empty() {
                quest.status = QuestStatus::Planning;
            }

            quest.updated_at = now;
            tx.execute(
                "UPDATE quests
                 SET title = ?2, goal = ?3, background = ?4,
                     success_criteria_json = ?5, constraints_json = ?6,
                     context_summary = ?7, context_sources_json = ?8,
                     approved_plan_id = ?9, status = ?10, updated_at = ?11
                 WHERE id = ?1",
                params![
                    quest.id,
                    quest.title,
                    quest.goal,
                    quest.background,
                    serde_json::to_string(&quest.success_criteria)?,
                    serde_json::to_string(&quest.constraints)?,
                    quest.context_summary,
                    serde_json::to_string(&quest.context_sources)?,
                    quest.approved_plan_id,
                    quest.status.as_str(),
                    quest.updated_at.to_rfc3339(),
                ],
            )?;
            Ok((quest, invalidated))
        })
    }

    fn transition_quest_status(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        next_status: QuestStatus,
    ) -> Result<Quest> {
        if next_status == QuestStatus::Approved {
            anyhow::bail!(
                "Cannot transition directly to 'approved'; approve a plan revision via approve_quest_plan"
            );
        }
        self.with_tx(TransactionBehavior::Deferred, |tx| {
            let mut quest = get_quest_tx(tx, quest_id)?
                .ok_or_else(|| anyhow::anyhow!("Quest '{quest_id}' not found"))?;
            if quest.project_id != expected_project_id {
                anyhow::bail!("Quest '{quest_id}' does not belong to the active project");
            }
            validate_quest_status_transition(quest.status, next_status)?;
            if next_status == QuestStatus::Running {
                let approved_plan_id = quest.approved_plan_id.as_deref().ok_or_else(|| {
                    anyhow::anyhow!(
                        "Cannot start quest '{quest_id}': no approved execution plan is attached"
                    )
                })?;
                let plan_status: Option<String> = tx
                    .query_row(
                        "SELECT status FROM quest_plans WHERE id = ?1 AND quest_id = ?2",
                        params![approved_plan_id, quest_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if plan_status.as_deref() != Some("approved") {
                    anyhow::bail!(
                        "Cannot start quest '{quest_id}': attached plan '{approved_plan_id}' is not approved"
                    );
                }
                let pending_proposals: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM quest_plans
                     WHERE quest_id = ?1 AND status IN ('draft', 'proposed')",
                    params![quest_id],
                    |r| r.get(0),
                )?;
                if pending_proposals > 0 {
                    anyhow::bail!(
                        "Cannot start or resume quest '{quest_id}': a pending replacement plan awaits approval"
                    );
                }
            }
            let now = Utc::now();
            quest.status = next_status;
            quest.updated_at = now;
            tx.execute(
                "UPDATE quests SET status = ?2, updated_at = ?3 WHERE id = ?1",
                params![quest.id, quest.status.as_str(), now.to_rfc3339()],
            )?;
            Ok(quest)
        })
    }

    fn propose_quest_plan(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        summary: String,
        party_members: Vec<PlannedPartyMember>,
        tasks: Vec<PlannedTask>,
    ) -> Result<QuestPlan> {
        validate_quest_plan(&party_members, &tasks)?;
        self.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Deferred)?;
            let quest = get_quest_tx(&tx, quest_id)?
                .ok_or_else(|| anyhow::anyhow!("Quest '{quest_id}' not found"))?;
            if quest.project_id != expected_project_id {
                anyhow::bail!("Quest '{quest_id}' does not belong to the active project");
            }
            if let Some(sid) = acting_leader_session_id {
                if quest.leader_session_id.as_deref() != Some(sid) {
                    anyhow::bail!(
                        "Session '{sid}' is not the authorized Party Leader for quest '{quest_id}'"
                    );
                }
            }
            validate_quest_status_transition(quest.status, QuestStatus::AwaitingApproval)?;

            let max_rev: i64 = tx.query_row(
                "SELECT COALESCE(MAX(revision), 0) FROM quest_plans WHERE quest_id = ?1",
                params![quest_id],
                |r| r.get(0),
            )?;
            let now = Utc::now();
            // Supersede any earlier pending proposals (never mutating approved plans).
            tx.execute(
                "UPDATE quest_plans SET status = 'superseded', updated_at = ?2
             WHERE quest_id = ?1 AND status IN ('draft', 'proposed')",
                params![quest_id, now.to_rfc3339()],
            )?;

            let plan = QuestPlan {
                id: Uuid::new_v4().to_string(),
                quest_id: quest_id.to_string(),
                revision: max_rev + 1,
                status: QuestPlanStatus::Proposed,
                summary: summary.trim().to_string(),
                party_members,
                tasks,
                created_by_session_id: acting_leader_session_id.map(str::to_string),
                approved_at: None,
                created_at: now,
                updated_at: now,
            };
            tx.execute(
                "INSERT INTO quest_plans (
                id, quest_id, revision, status, summary,
                party_members_json, tasks_json, created_by_session_id,
                approved_at, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    plan.id,
                    plan.quest_id,
                    plan.revision,
                    plan.status.as_str(),
                    plan.summary,
                    serde_json::to_string(&plan.party_members)?,
                    serde_json::to_string(&plan.tasks)?,
                    plan.created_by_session_id,
                    plan.approved_at.map(|t| t.to_rfc3339()),
                    plan.created_at.to_rfc3339(),
                    plan.updated_at.to_rfc3339(),
                ],
            )?;
            tx.execute(
                "UPDATE quests SET status = 'awaiting_approval', updated_at = ?2 WHERE id = ?1",
                params![quest_id, now.to_rfc3339()],
            )?;
            tx.commit()?;
            Ok(plan)
        })
    }

    fn propose_party_member_change(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        mut member: PlannedPartyMember,
        rationale: &str,
    ) -> Result<PartyMemberProposalResult> {
        use same_core::context::ContextManager;

        let raw_id = member.id.trim().to_string();
        if raw_id.is_empty() || raw_id != member.id {
            anyhow::bail!(
                "Invalid party member ID '{}': must be non-empty without surrounding whitespace",
                member.id
            );
        }
        member.id = raw_id;
        member.name = ContextManager::sanitize_text(member.name.trim());
        member.role = ContextManager::sanitize_text(member.role.trim());
        member.description = ContextManager::sanitize_text(member.description.trim());
        member.provider_id = member
            .provider_id
            .as_deref()
            .map(|s| ContextManager::sanitize_text(s.trim()))
            .filter(|s| !s.is_empty());
        member.model = member
            .model
            .as_deref()
            .map(|s| ContextManager::sanitize_text(s.trim()))
            .filter(|s| !s.is_empty());
        member.skills = member
            .skills
            .iter()
            .map(|s| ContextManager::sanitize_text(s.trim()))
            .filter(|s| !s.is_empty())
            .take(32)
            .collect();
        member.constraints = member
            .constraints
            .iter()
            .map(|s| ContextManager::sanitize_text(s.trim()))
            .filter(|s| !s.is_empty())
            .take(32)
            .collect();

        if member.name.is_empty() {
            anyhow::bail!("Party member '{}' must have a non-empty name", member.id);
        }
        if member.role.is_empty() {
            anyhow::bail!("Party member '{}' must have a non-empty role", member.id);
        }
        let clean_rationale = ContextManager::sanitize_text(rationale.trim());

        self.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;

            let mut quest = get_quest_tx(&tx, quest_id)?
                .ok_or_else(|| anyhow::anyhow!("Quest '{quest_id}' not found"))?;
            if quest.project_id != expected_project_id {
                anyhow::bail!("Quest '{quest_id}' does not belong to the active project");
            }
            if let Some(sid) = acting_leader_session_id {
                if quest.leader_session_id.as_deref() != Some(sid) {
                    anyhow::bail!(
                        "Session '{sid}' is not the authorized Party Leader for quest '{quest_id}'"
                    );
                }
            }
            if matches!(quest.status, QuestStatus::Completed | QuestStatus::Archived) {
                anyhow::bail!(
                    "Cannot propose party member changes for quest '{quest_id}' in terminal status '{}'",
                    quest.status.as_str()
                );
            }

            // Locate the base plan: prefer a currently pending proposal so sequential proposals
            // accumulate cleanly; otherwise fall back to the active approved plan or latest draft.
            let base_plan: Option<QuestPlan> = tx
                .query_row(
                    "SELECT id, quest_id, revision, status, summary,
                            party_members_json, tasks_json, created_by_session_id,
                            approved_at, created_at, updated_at
                     FROM quest_plans
                     WHERE quest_id = ?1 AND status = 'proposed'
                     ORDER BY revision DESC LIMIT 1",
                    params![quest_id],
                    row_to_quest_plan,
                )
                .optional()?;
            let base_plan = match base_plan {
                Some(p) => Some(p),
                None => match quest.approved_plan_id.as_deref() {
                    Some(apid) => tx
                        .query_row(
                            "SELECT id, quest_id, revision, status, summary,
                                    party_members_json, tasks_json, created_by_session_id,
                                    approved_at, created_at, updated_at
                             FROM quest_plans
                             WHERE id = ?1 AND quest_id = ?2",
                            params![apid, quest_id],
                            row_to_quest_plan,
                        )
                        .optional()?,
                    None => tx
                        .query_row(
                            "SELECT id, quest_id, revision, status, summary,
                                    party_members_json, tasks_json, created_by_session_id,
                                    approved_at, created_at, updated_at
                             FROM quest_plans
                             WHERE quest_id = ?1 AND status IN ('approved', 'draft')
                             ORDER BY revision DESC LIMIT 1",
                            params![quest_id],
                            row_to_quest_plan,
                        )
                        .optional()?,
                },
            };
            let base_plan = base_plan.ok_or_else(|| {
                anyhow::anyhow!(
                    "Cannot propose a party member change before an initial plan exists; use quest_propose_plan first"
                )
        })?;

        let mut candidate_members = base_plan.party_members.clone();
        let (proposal_kind, previous_member) =
            if let Some(slot) = candidate_members.iter_mut().find(|m| m.id == member.id) {
                if *slot == member {
                    anyhow::bail!(
                        "Proposed member '{}' has no changes compared to plan v{}",
                        member.id,
                        base_plan.revision
                    );
                }
                let prev = slot.clone();
                *slot = member.clone();
                (PartyMemberProposalKind::UpdateMember, Some(prev))
            } else {
                candidate_members.push(member.clone());
                (PartyMemberProposalKind::AddMember, None)
            };

        validate_quest_plan(&candidate_members, &base_plan.tasks)?;

        let max_rev: i64 = tx.query_row(
            "SELECT COALESCE(MAX(revision), 0) FROM quest_plans WHERE quest_id = ?1",
            params![quest_id],
            |r| r.get(0),
        )?;
        let now = Utc::now();
        let now_str = now.to_rfc3339();

        // Supersede any earlier pending proposals (never mutating approved plans).
        tx.execute(
            "UPDATE quest_plans SET status = 'superseded', updated_at = ?2
             WHERE quest_id = ?1 AND status IN ('draft', 'proposed')",
            params![quest_id, now_str],
        )?;

        let mode_note = member
            .approval_mode
            .map(|m| format!(", mode={}", m.as_str()))
            .unwrap_or_default();
        let action_desc = match proposal_kind {
            PartyMemberProposalKind::AddMember => format!(
                "Add party member '{}' ({}, role={}{})",
                member.id, member.name, member.role, mode_note
            ),
            PartyMemberProposalKind::UpdateMember => format!(
                "Update party member '{}' ({}, role={}{})",
                member.id, member.name, member.role, mode_note
            ),
        };
        let summary = if clean_rationale.is_empty() {
            format!(
                "[Member Proposal] {action_desc} (based on v{})",
                base_plan.revision
            )
        } else {
            format!(
                "[Member Proposal] {action_desc} — {clean_rationale} (based on v{})",
                base_plan.revision
            )
        };

        let plan = QuestPlan {
            id: Uuid::new_v4().to_string(),
            quest_id: quest_id.to_string(),
            revision: max_rev + 1,
            status: QuestPlanStatus::Proposed,
            summary,
            party_members: candidate_members,
            tasks: base_plan.tasks.clone(),
            created_by_session_id: acting_leader_session_id.map(str::to_string),
            approved_at: None,
            created_at: now,
            updated_at: now,
        };
        tx.execute(
            "INSERT INTO quest_plans (
                id, quest_id, revision, status, summary,
                party_members_json, tasks_json, created_by_session_id,
                approved_at, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                plan.id,
                plan.quest_id,
                plan.revision,
                plan.status.as_str(),
                plan.summary,
                serde_json::to_string(&plan.party_members)?,
                serde_json::to_string(&plan.tasks)?,
                plan.created_by_session_id,
                Option::<String>::None,
                now_str,
                now_str,
            ],
        )?;

        let approval_question_id = if matches!(
            quest.status,
            QuestStatus::Running | QuestStatus::AwaitingCompletion
        ) {
            let question_text = if clean_rationale.is_empty() {
                format!(
                    "[Approval Required] {action_desc}. Proposed plan revision v{} is awaiting your approval before any roster or permission change takes effect.",
                    plan.revision
                )
            } else {
                format!(
                    "[Approval Required] {action_desc}. Rationale: {clean_rationale} (Proposed plan revision v{} is awaiting your approval before any roster or permission change takes effect.)",
                    plan.revision
                )
            };
            let q = QuestQuestion::new_open(
                quest_id.to_string(),
                question_text,
                vec![
                    format!("Pause & approve plan v{}", plan.revision),
                    "Reject proposal and keep current approved party".to_string(),
                ],
                acting_leader_session_id.map(str::to_string),
            );
            tx.execute(
                "INSERT INTO quest_questions (
                    id, quest_id, question, options_json, answer, status,
                    asked_by_session_id, created_at, answered_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    q.id,
                    q.quest_id,
                    q.question,
                    serde_json::to_string(&q.options)?,
                    q.answer,
                    q.status.as_str(),
                    q.asked_by_session_id,
                    q.created_at.to_rfc3339(),
                    q.answered_at.map(|t| t.to_rfc3339()),
                ],
            )?;
            Some(q.id)
        } else {
            validate_quest_status_transition(quest.status, QuestStatus::AwaitingApproval)?;
            quest.status = QuestStatus::AwaitingApproval;
            tx.execute(
                "UPDATE quests SET status = 'awaiting_approval', updated_at = ?2 WHERE id = ?1",
                params![quest_id, now_str],
            )?;
            None
        };

        tx.commit()?;
        Ok(PartyMemberProposalResult {
            proposal_kind,
            plan,
            quest_status: quest.status,
            proposed_member: member,
            previous_member,
            approval_question_id,
        })
        })
    }

    fn list_quest_plans(
        &self,
        quest_id: &str,
        expected_project_id: &str,
    ) -> Result<Vec<QuestPlan>> {
        let Some(_) = self.get_quest_scoped(quest_id, expected_project_id)? else {
            return Ok(Vec::new());
        };
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, quest_id, revision, status, summary,
                    party_members_json, tasks_json, created_by_session_id,
                    approved_at, created_at, updated_at
             FROM quest_plans WHERE quest_id = ?1
             ORDER BY revision DESC",
            )?;
            let rows = stmt.query_map(params![quest_id], row_to_quest_plan)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        })
    }

    fn get_latest_quest_plan(
        &self,
        quest_id: &str,
        expected_project_id: &str,
    ) -> Result<Option<QuestPlan>> {
        let Some(_) = self.get_quest_scoped(quest_id, expected_project_id)? else {
            return Ok(None);
        };
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT id, quest_id, revision, status, summary,
                    party_members_json, tasks_json, created_by_session_id,
                    approved_at, created_at, updated_at
             FROM quest_plans WHERE quest_id = ?1
             ORDER BY revision DESC LIMIT 1",
                params![quest_id],
                row_to_quest_plan,
            )
            .optional()
            .map_err(Into::into)
        })
    }

    fn approve_quest_plan(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        plan_id: &str,
        expected_revision: i64,
        customized_members: Option<Vec<PlannedPartyMember>>,
    ) -> Result<(Quest, QuestPlan)> {
        self.with_tx(TransactionBehavior::Deferred, |tx| {
            let mut quest = get_quest_tx(tx, quest_id)?
                .ok_or_else(|| anyhow::anyhow!("Quest '{quest_id}' not found"))?;
            if quest.project_id != expected_project_id {
                anyhow::bail!("Quest '{quest_id}' does not belong to the active project");
            }
            validate_quest_status_transition(quest.status, QuestStatus::Approved)?;

            let mut plan: QuestPlan = tx
                .query_row(
                    "SELECT id, quest_id, revision, status, summary,
                            party_members_json, tasks_json, created_by_session_id,
                            approved_at, created_at, updated_at
                     FROM quest_plans WHERE id = ?1",
                    params![plan_id],
                    row_to_quest_plan,
                )
                .optional()?
                .ok_or_else(|| anyhow::anyhow!("Quest plan '{plan_id}' not found"))?;

            if plan.quest_id != quest_id {
                anyhow::bail!("Quest plan '{plan_id}' does not belong to quest '{quest_id}'");
            }
            if plan.status != QuestPlanStatus::Proposed {
                anyhow::bail!(
                    "Quest plan '{}' cannot be approved (status='{}'; approved plans are immutable)",
                    plan.id,
                    plan.status.as_str()
                );
            }
            if plan.revision != expected_revision {
                anyhow::bail!(
                    "Revision conflict: quest plan '{}' is at revision {}, expected {}",
                    plan.id,
                    plan.revision,
                    expected_revision
                );
            }

            if let Some(members) = customized_members {
                validate_quest_plan(&members, &plan.tasks)?;
                plan.party_members = members;
            } else {
                validate_quest_plan(&plan.party_members, &plan.tasks)?;
            }

            let now = Utc::now();
            // Supersede any older approved plan without mutating its content, and retire any
            // old paused or awaiting-completion run tied to a previous plan revision so the
            // replacement plan can start cleanly.
            tx.execute(
                "UPDATE quest_plans SET status = 'superseded', updated_at = ?2
                 WHERE quest_id = ?1 AND status = 'approved' AND id != ?3",
                params![quest_id, now.to_rfc3339(), plan.id],
            )?;
            tx.execute(
                "UPDATE quest_runs
                 SET status = 'cancelled', finished_at = COALESCE(finished_at, ?2), updated_at = ?2
                 WHERE quest_id = ?1 AND status IN ('paused', 'awaiting_completion') AND plan_id != ?3",
                params![quest_id, now.to_rfc3339(), plan.id],
            )?;

            plan.status = QuestPlanStatus::Approved;
            plan.approved_at = Some(now);
            plan.updated_at = now;
            tx.execute(
                "UPDATE quest_plans
                 SET status = 'approved', party_members_json = ?2, approved_at = ?3, updated_at = ?4
                 WHERE id = ?1",
                params![
                    plan.id,
                    serde_json::to_string(&plan.party_members)?,
                    now.to_rfc3339(),
                    now.to_rfc3339(),
                ],
            )?;

            quest.approved_plan_id = Some(plan.id.clone());
            quest.status = QuestStatus::Approved;
            quest.updated_at = now;
            tx.execute(
                "UPDATE quests SET approved_plan_id = ?2, status = 'approved', updated_at = ?3 WHERE id = ?1",
                params![quest.id, quest.approved_plan_id, now.to_rfc3339()],
            )?;
            Ok((quest, plan))
        })
    }

    fn reject_quest_plan(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        plan_id: &str,
    ) -> Result<(Quest, QuestPlan)> {
        self.with_tx(TransactionBehavior::Deferred, |tx| {
            let mut quest = get_quest_tx(tx, quest_id)?
                .ok_or_else(|| anyhow::anyhow!("Quest '{quest_id}' not found"))?;
            if quest.project_id != expected_project_id {
                anyhow::bail!("Quest '{quest_id}' does not belong to the active project");
            }

            let mut plan: QuestPlan = tx
                .query_row(
                    "SELECT id, quest_id, revision, status, summary,
                            party_members_json, tasks_json, created_by_session_id,
                            approved_at, created_at, updated_at
                     FROM quest_plans WHERE id = ?1",
                    params![plan_id],
                    row_to_quest_plan,
                )
                .optional()?
                .ok_or_else(|| anyhow::anyhow!("Quest plan '{plan_id}' not found"))?;
            if plan.quest_id != quest_id {
                anyhow::bail!("Quest plan '{plan_id}' does not belong to quest '{quest_id}'");
            }
            if plan.status != QuestPlanStatus::Proposed {
                anyhow::bail!(
                    "Quest plan '{}' cannot be rejected (status='{}'; only proposed plans can be rejected)",
                    plan.id,
                    plan.status.as_str()
                );
            }

            let now = Utc::now();
            let now_str = now.to_rfc3339();
            plan.status = QuestPlanStatus::Rejected;
            plan.updated_at = now;
            tx.execute(
                "UPDATE quest_plans SET status = 'rejected', updated_at = ?2 WHERE id = ?1",
                params![plan.id, now_str],
            )?;

            if quest.status == QuestStatus::AwaitingApproval {
                let next_status = if quest.approved_plan_id.is_some() {
                    let has_paused_run: i64 = tx.query_row(
                        "SELECT COUNT(*) FROM quest_runs WHERE quest_id = ?1 AND status = 'paused'",
                        params![quest.id],
                        |r| r.get(0),
                    )?;
                    if has_paused_run > 0 {
                        QuestStatus::Paused
                    } else {
                        QuestStatus::Approved
                    }
                } else {
                    QuestStatus::Planning
                };
                validate_quest_status_transition(quest.status, next_status)?;
                quest.status = next_status;
                quest.updated_at = now;
                tx.execute(
                    "UPDATE quests SET status = ?2, updated_at = ?3 WHERE id = ?1",
                    params![quest.id, next_status.as_str(), now_str],
                )?;
            }

            Ok((quest, plan))
        })
    }

    fn update_quest_plan_summary(
        &self,
        plan_id: &str,
        expected_project_id: &str,
        summary: &str,
    ) -> Result<()> {
        self.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Deferred)?;
            let plan: QuestPlan = tx
                .query_row(
                    "SELECT id, quest_id, revision, status, summary,
                        party_members_json, tasks_json, created_by_session_id,
                        approved_at, created_at, updated_at
                 FROM quest_plans WHERE id = ?1",
                    params![plan_id],
                    row_to_quest_plan,
                )
                .optional()?
                .ok_or_else(|| anyhow::anyhow!("Quest plan '{plan_id}' not found"))?;
            let quest = get_quest_tx(&tx, &plan.quest_id)?
                .ok_or_else(|| anyhow::anyhow!("Quest '{}' not found", plan.quest_id))?;
            if quest.project_id != expected_project_id {
                anyhow::bail!("Quest plan '{plan_id}' does not belong to the active project");
            }
            if plan.status != QuestPlanStatus::Draft {
                anyhow::bail!(
                "Quest plan '{plan_id}' is immutable (status='{}'); propose a new revision instead",
                plan.status.as_str()
            );
            }
            tx.execute(
                "UPDATE quest_plans SET summary = ?2, updated_at = ?3 WHERE id = ?1",
                params![plan_id, summary.trim(), Utc::now().to_rfc3339()],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    fn add_quest_question(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        question: String,
        options: Vec<String>,
    ) -> Result<QuestQuestion> {
        self.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Deferred)?;
            let quest = get_quest_tx(&tx, quest_id)?
                .ok_or_else(|| anyhow::anyhow!("Quest '{quest_id}' not found"))?;
            if quest.project_id != expected_project_id {
                anyhow::bail!("Quest '{quest_id}' does not belong to the active project");
            }
            if let Some(sid) = acting_leader_session_id {
                if quest.leader_session_id.as_deref() != Some(sid) {
                    anyhow::bail!(
                        "Session '{sid}' is not the authorized Party Leader for quest '{quest_id}'"
                    );
                }
            }
            let q = QuestQuestion::new_open(
                quest_id.to_string(),
                question,
                options,
                acting_leader_session_id.map(str::to_string),
            );
            if q.question.is_empty() {
                anyhow::bail!("Question text must be non-empty");
            }
            tx.execute(
                "INSERT INTO quest_questions (
                id, quest_id, question, options_json, answer, status,
                asked_by_session_id, created_at, answered_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    q.id,
                    q.quest_id,
                    q.question,
                    serde_json::to_string(&q.options)?,
                    q.answer,
                    q.status.as_str(),
                    q.asked_by_session_id,
                    q.created_at.to_rfc3339(),
                    q.answered_at.map(|t| t.to_rfc3339()),
                ],
            )?;
            tx.commit()?;
            Ok(q)
        })
    }

    fn answer_quest_question(
        &self,
        question_id: &str,
        expected_project_id: &str,
        answer: &str,
    ) -> Result<QuestQuestion> {
        let trimmed = answer.trim();
        if trimmed.is_empty() {
            anyhow::bail!("Answer must be non-empty");
        }
        self.with_tx(TransactionBehavior::Deferred, |tx| {
            let mut q: QuestQuestion = tx
                .query_row(
                    "SELECT id, quest_id, question, options_json, answer, status,
                            asked_by_session_id, created_at, answered_at
                     FROM quest_questions WHERE id = ?1",
                    params![question_id],
                    row_to_quest_question,
                )
                .optional()?
                .ok_or_else(|| anyhow::anyhow!("Quest question '{question_id}' not found"))?;
            let quest = get_quest_tx(tx, &q.quest_id)?
                .ok_or_else(|| anyhow::anyhow!("Quest '{}' not found", q.quest_id))?;
            if quest.project_id != expected_project_id {
                anyhow::bail!("Quest question '{question_id}' does not belong to the active project");
            }
            let now = Utc::now();
            q.answer = Some(trimmed.to_string());
            q.status = QuestQuestionStatus::Answered;
            q.answered_at = Some(now);
            tx.execute(
                "UPDATE quest_questions SET answer = ?2, status = 'answered', answered_at = ?3 WHERE id = ?1",
                params![q.id, q.answer, now.to_rfc3339()],
            )?;
            Ok(q)
        })
    }

    fn dismiss_quest_question(&self, question_id: &str, expected_project_id: &str) -> Result<()> {
        self.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Deferred)?;
            let q: QuestQuestion = tx
                .query_row(
                    "SELECT id, quest_id, question, options_json, answer, status,
                        asked_by_session_id, created_at, answered_at
                 FROM quest_questions WHERE id = ?1",
                    params![question_id],
                    row_to_quest_question,
                )
                .optional()?
                .ok_or_else(|| anyhow::anyhow!("Quest question '{question_id}' not found"))?;
            let quest = get_quest_tx(&tx, &q.quest_id)?
                .ok_or_else(|| anyhow::anyhow!("Quest '{}' not found", q.quest_id))?;
            if quest.project_id != expected_project_id {
                anyhow::bail!(
                    "Quest question '{question_id}' does not belong to the active project"
                );
            }
            tx.execute(
                "UPDATE quest_questions SET status = 'dismissed', answered_at = ?2 WHERE id = ?1",
                params![question_id, Utc::now().to_rfc3339()],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    fn list_quest_questions(
        &self,
        quest_id: &str,
        expected_project_id: &str,
    ) -> Result<Vec<QuestQuestion>> {
        let Some(_) = self.get_quest_scoped(quest_id, expected_project_id)? else {
            return Ok(Vec::new());
        };
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, quest_id, question, options_json, answer, status,
                    asked_by_session_id, created_at, answered_at
             FROM quest_questions WHERE quest_id = ?1
             ORDER BY created_at ASC",
            )?;
            let rows = stmt.query_map(params![quest_id], row_to_quest_question)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        })
    }
}
fn row_to_quest(r: &rusqlite::Row<'_>) -> rusqlite::Result<Quest> {
    let sc_json: String = r.get(7)?;
    let cs_json: String = r.get(8)?;
    let src_json: String = r.get(10)?;
    let inherited_json: String = r.get(14)?;
    Ok(Quest {
        id: r.get(0)?,
        project_id: r.get(1)?,
        title: r.get(2)?,
        goal: r.get(3)?,
        instructions: r.get(4)?,
        initial_request: r.get(5)?,
        background: r.get(6)?,
        success_criteria: serde_json::from_str(&sc_json).unwrap_or_default(),
        constraints: serde_json::from_str(&cs_json).unwrap_or_default(),
        context_summary: r.get(9)?,
        context_sources: serde_json::from_str(&src_json).unwrap_or_default(),
        leader_session_id: r.get(11)?,
        approved_plan_id: r.get(12)?,
        parent_quest_id: r.get(13)?,
        inherited_fields: serde_json::from_str(&inherited_json).unwrap_or_default(),
        status: QuestStatus::from_str(&r.get::<_, String>(15)?),
        pinned: r.get::<_, i64>(16)? != 0,
        created_at: parse_dt(r.get::<_, String>(17)?),
        updated_at: parse_dt(r.get::<_, String>(18)?),
    })
}

fn row_to_quest_plan(r: &rusqlite::Row<'_>) -> rusqlite::Result<QuestPlan> {
    let members_json: String = r.get(5)?;
    let tasks_json: String = r.get(6)?;
    let approved_at_raw: Option<String> = r.get(8)?;
    Ok(QuestPlan {
        id: r.get(0)?,
        quest_id: r.get(1)?,
        revision: r.get(2)?,
        status: QuestPlanStatus::from_str(&r.get::<_, String>(3)?),
        summary: r.get(4)?,
        party_members: serde_json::from_str(&members_json).unwrap_or_default(),
        tasks: serde_json::from_str(&tasks_json).unwrap_or_default(),
        created_by_session_id: r.get(7)?,
        approved_at: approved_at_raw.map(parse_dt),
        created_at: parse_dt(r.get::<_, String>(9)?),
        updated_at: parse_dt(r.get::<_, String>(10)?),
    })
}

fn row_to_quest_question(r: &rusqlite::Row<'_>) -> rusqlite::Result<QuestQuestion> {
    let opts_json: String = r.get(3)?;
    let answered_at_raw: Option<String> = r.get(8)?;
    Ok(QuestQuestion {
        id: r.get(0)?,
        quest_id: r.get(1)?,
        question: r.get(2)?,
        options: serde_json::from_str(&opts_json).unwrap_or_default(),
        answer: r.get(4)?,
        status: QuestQuestionStatus::from_str(&r.get::<_, String>(5)?),
        asked_by_session_id: r.get(6)?,
        created_at: parse_dt(r.get::<_, String>(7)?),
        answered_at: answered_at_raw.map(parse_dt),
    })
}

fn parse_dt(s: String) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(&s)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

fn get_quest_tx(tx: &rusqlite::Transaction<'_>, quest_id: &str) -> Result<Option<Quest>> {
    tx.query_row(
        "SELECT id, project_id, title, goal, instructions,
                initial_request, background, success_criteria_json, constraints_json,
                context_summary, context_sources_json, leader_session_id, approved_plan_id,
                parent_quest_id, inherited_fields_json,
                status, pinned, created_at, updated_at
         FROM quests WHERE id = ?1",
        params![quest_id],
        row_to_quest,
    )
    .optional()
    .map_err(Into::into)
}

fn insert_quest_record_conn(conn: &Connection, quest: &Quest) -> Result<()> {
    conn.execute(
        "INSERT INTO quests (
            id, project_id, title, goal, instructions,
            initial_request, background, success_criteria_json, constraints_json,
            context_summary, context_sources_json, leader_session_id, approved_plan_id,
            parent_quest_id, inherited_fields_json,
            status, pinned, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5,
            ?6, ?7, ?8, ?9,
            ?10, ?11, ?12, ?13,
            ?14, ?15,
            ?16, ?17, ?18, ?19
         )",
        params![
            quest.id,
            quest.project_id,
            quest.title,
            quest.goal,
            quest.instructions,
            quest.initial_request,
            quest.background,
            serde_json::to_string(&quest.success_criteria)?,
            serde_json::to_string(&quest.constraints)?,
            quest.context_summary,
            serde_json::to_string(&quest.context_sources)?,
            quest.leader_session_id,
            quest.approved_plan_id,
            quest.parent_quest_id,
            serde_json::to_string(&quest.inherited_fields)?,
            quest.status.as_str(),
            quest.pinned as i64,
            quest.created_at.to_rfc3339(),
            quest.updated_at.to_rfc3339(),
        ],
    )?;
    Ok(())
}

fn insert_quest_record(storage: &Storage, quest: &Quest) -> Result<()> {
    storage.with_conn(|conn| insert_quest_record_conn(conn, quest))
}
