use anyhow::Result;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Transaction};
use same_core::retention::{
    collect_ids, placeholders, protected_params, read_archived_items, ACTIVE_SESSION_STATES,
};
use same_core::{
    paths, scratch, ExtensionMigration, ExtensionSchema, SessionGroupHooks, StorageExtensions,
};
use same_core::{ArchivedItem, ArchivedKind, RetentionReport};
use std::path::Path;
use std::sync::Arc;

pub fn storage_extensions() -> StorageExtensions<'static> {
    StorageExtensions {
        schemas: &[ExtensionSchema {
            extension_id: crate::QUEST_EXTENSION_ID,
            default_enabled: true,
            migrations: &[
                ExtensionMigration {
                    version: 1,
                    description: "Quest storage baseline",
                    apply: migrate_baseline,
                },
                ExtensionMigration {
                    version: 2,
                    description: "Ensure Quest archive columns and delete-detach trigger",
                    apply: migrate_v2_archive_columns_and_detach_trigger,
                },
            ],
        }],
        group_hooks: vec![Arc::new(QuestStorageHooks)],
    }
}

fn migrate_baseline(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "
            CREATE TABLE IF NOT EXISTS quests (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                title TEXT NOT NULL,
                goal TEXT NOT NULL DEFAULT '',
                instructions TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'active',
                pinned INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                initial_request TEXT NOT NULL DEFAULT '',
                background TEXT NOT NULL DEFAULT '',
                success_criteria_json TEXT NOT NULL DEFAULT '[]',
                constraints_json TEXT NOT NULL DEFAULT '[]',
                context_summary TEXT NOT NULL DEFAULT '',
                context_sources_json TEXT NOT NULL DEFAULT '[]',
                leader_session_id TEXT REFERENCES sessions(id) ON DELETE SET NULL,
                approved_plan_id TEXT,
                parent_quest_id TEXT REFERENCES quests(id) ON DELETE SET NULL,
                inherited_fields_json TEXT NOT NULL DEFAULT '[]',
                archived INTEGER NOT NULL DEFAULT 0,
                archived_at TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_quests_project ON quests(project_id);
        ",
    )?;
    for (col, def) in [
        ("initial_request", "TEXT NOT NULL DEFAULT ''"),
        ("background", "TEXT NOT NULL DEFAULT ''"),
        ("success_criteria_json", "TEXT NOT NULL DEFAULT '[]'"),
        ("constraints_json", "TEXT NOT NULL DEFAULT '[]'"),
        ("context_summary", "TEXT NOT NULL DEFAULT ''"),
        ("context_sources_json", "TEXT NOT NULL DEFAULT '[]'"),
        (
            "leader_session_id",
            "TEXT REFERENCES sessions(id) ON DELETE SET NULL",
        ),
        ("approved_plan_id", "TEXT"),
        (
            "parent_quest_id",
            "TEXT REFERENCES quests(id) ON DELETE SET NULL",
        ),
        ("inherited_fields_json", "TEXT NOT NULL DEFAULT '[]'"),
        ("archived", "INTEGER NOT NULL DEFAULT 0"),
        ("archived_at", "TEXT"),
    ] {
        let exists = tx
            .prepare(&format!(
                "SELECT 1 FROM pragma_table_info('quests') WHERE name = '{col}'"
            ))?
            .exists([])?;
        if !exists {
            tx.execute_batch(&format!("ALTER TABLE quests ADD COLUMN {col} {def};"))?;
        }
    }
    tx.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS quest_plans (
            id TEXT PRIMARY KEY,
            quest_id TEXT NOT NULL REFERENCES quests(id) ON DELETE CASCADE,
            revision INTEGER NOT NULL,
            status TEXT NOT NULL DEFAULT 'draft',
            summary TEXT NOT NULL DEFAULT '',
            party_members_json TEXT NOT NULL DEFAULT '[]',
            tasks_json TEXT NOT NULL DEFAULT '[]',
            created_by_session_id TEXT,
            approved_at TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            UNIQUE(quest_id, revision)
        );

        CREATE INDEX IF NOT EXISTS idx_quest_plans_quest_rev
            ON quest_plans(quest_id, revision DESC);

        CREATE TABLE IF NOT EXISTS quest_questions (
            id TEXT PRIMARY KEY,
            quest_id TEXT NOT NULL REFERENCES quests(id) ON DELETE CASCADE,
            question TEXT NOT NULL,
            options_json TEXT NOT NULL DEFAULT '[]',
            answer TEXT,
            status TEXT NOT NULL DEFAULT 'open',
            asked_by_session_id TEXT,
            created_at TEXT NOT NULL,
            answered_at TEXT
        );

        CREATE INDEX IF NOT EXISTS idx_quest_questions_quest
            ON quest_questions(quest_id, created_at ASC);

        ",
    )?;
    tx.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS quest_runs (
            id TEXT PRIMARY KEY,
            quest_id TEXT NOT NULL REFERENCES quests(id) ON DELETE CASCADE,
            plan_id TEXT NOT NULL REFERENCES quest_plans(id) ON DELETE RESTRICT,
            plan_revision INTEGER NOT NULL,
            status TEXT NOT NULL DEFAULT 'running',
            base_commit TEXT,
            max_concurrency INTEGER NOT NULL DEFAULT 3,
            max_retries INTEGER NOT NULL DEFAULT 2,
            leader_summary TEXT,
            started_at TEXT NOT NULL,
            finished_at TEXT,
            updated_at TEXT NOT NULL,
            completion_report_json TEXT,
            failure_reason TEXT
        );

        CREATE INDEX IF NOT EXISTS idx_quest_runs_quest_started
            ON quest_runs(quest_id, started_at DESC);

        CREATE TABLE IF NOT EXISTS party_members (
            id TEXT PRIMARY KEY,
            run_id TEXT NOT NULL REFERENCES quest_runs(id) ON DELETE CASCADE,
            quest_id TEXT NOT NULL REFERENCES quests(id) ON DELETE CASCADE,
            planned_member_id TEXT NOT NULL,
            name TEXT NOT NULL,
            role TEXT NOT NULL,
            description TEXT NOT NULL DEFAULT '',
            provider_id TEXT,
            model TEXT,
            skills_json TEXT NOT NULL DEFAULT '[]',
            approval_mode TEXT,
            constraints_json TEXT NOT NULL DEFAULT '[]',
            session_id TEXT REFERENCES sessions(id) ON DELETE SET NULL,
            workdir_path TEXT,
            branch_name TEXT,
            is_worktree INTEGER NOT NULL DEFAULT 0,
            current_task_id TEXT,
            current_attempt_id TEXT,
            status TEXT NOT NULL DEFAULT 'idle',
            updated_at TEXT NOT NULL,
            UNIQUE(run_id, planned_member_id)
        );

        CREATE INDEX IF NOT EXISTS idx_party_members_run
            ON party_members(run_id);

        CREATE INDEX IF NOT EXISTS idx_party_members_session
            ON party_members(session_id);

        CREATE TABLE IF NOT EXISTS quest_tasks (
            id TEXT PRIMARY KEY,
            run_id TEXT NOT NULL REFERENCES quest_runs(id) ON DELETE CASCADE,
            quest_id TEXT NOT NULL REFERENCES quests(id) ON DELETE CASCADE,
            planned_task_id TEXT NOT NULL,
            title TEXT NOT NULL,
            description TEXT NOT NULL DEFAULT '',
            assigned_party_member_id TEXT NOT NULL REFERENCES party_members(id) ON DELETE CASCADE,
            depends_on_json TEXT NOT NULL DEFAULT '[]',
            can_run_parallel INTEGER NOT NULL DEFAULT 0,
            acceptance_criteria_json TEXT NOT NULL DEFAULT '[]',
            status TEXT NOT NULL DEFAULT 'pending',
            active_attempt_id TEXT,
            attempt_count INTEGER NOT NULL DEFAULT 0,
            max_retries INTEGER NOT NULL DEFAULT 2,
            result_summary TEXT,
            artifacts_json TEXT NOT NULL DEFAULT '[]',
            progress_notes_json TEXT NOT NULL DEFAULT '[]',
            blocker_reason TEXT,
            failure_kind TEXT,
            error TEXT,
            started_at TEXT,
            finished_at TEXT,
            updated_at TEXT NOT NULL,
            UNIQUE(run_id, planned_task_id)
        );

        CREATE INDEX IF NOT EXISTS idx_quest_tasks_run
            ON quest_tasks(run_id);

        CREATE TABLE IF NOT EXISTS task_attempts (
            id TEXT PRIMARY KEY,
            task_id TEXT NOT NULL REFERENCES quest_tasks(id) ON DELETE CASCADE,
            run_id TEXT NOT NULL REFERENCES quest_runs(id) ON DELETE CASCADE,
            party_member_id TEXT NOT NULL REFERENCES party_members(id) ON DELETE CASCADE,
            session_id TEXT NOT NULL,
            attempt_number INTEGER NOT NULL,
            status TEXT NOT NULL DEFAULT 'running',
            workdir_path TEXT,
            branch_name TEXT,
            commit_sha TEXT,
            result_summary TEXT,
            error TEXT,
            failure_kind TEXT,
            started_at TEXT NOT NULL,
            finished_at TEXT,
            UNIQUE(task_id, attempt_number)
        );

        CREATE INDEX IF NOT EXISTS idx_task_attempts_task
            ON task_attempts(task_id, attempt_number ASC);

        CREATE INDEX IF NOT EXISTS idx_task_attempts_session
            ON task_attempts(session_id, status);

        CREATE TABLE IF NOT EXISTS quest_leader_events (
            id TEXT PRIMARY KEY,
            run_id TEXT NOT NULL REFERENCES quest_runs(id) ON DELETE CASCADE,
            quest_id TEXT NOT NULL REFERENCES quests(id) ON DELETE CASCADE,
            kind TEXT NOT NULL,
            task_id TEXT,
            summary TEXT NOT NULL,
            delivered INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            delivered_at TEXT
        );

        CREATE INDEX IF NOT EXISTS idx_quest_leader_events_run_pending
            ON quest_leader_events(run_id, delivered, created_at ASC);

        ",
    )?;
    for (col, def) in [
        ("completion_report_json", "TEXT"),
        ("failure_reason", "TEXT"),
    ] {
        let exists = tx
            .prepare(&format!(
                "SELECT 1 FROM pragma_table_info('quest_runs') WHERE name = '{col}'"
            ))?
            .exists([])?;
        if !exists {
            tx.execute_batch(&format!("ALTER TABLE quest_runs ADD COLUMN {col} {def};"))?;
        }
    }
    tx.execute_batch(
        "
        CREATE INDEX IF NOT EXISTS idx_quests_parent
            ON quests(parent_quest_id);

        CREATE TABLE IF NOT EXISTS quest_member_instructions (
            id TEXT PRIMARY KEY,
            run_id TEXT NOT NULL REFERENCES quest_runs(id) ON DELETE CASCADE,
            quest_id TEXT NOT NULL REFERENCES quests(id) ON DELETE CASCADE,
            party_member_id TEXT NOT NULL REFERENCES party_members(id) ON DELETE CASCADE,
            task_id TEXT REFERENCES quest_tasks(id) ON DELETE SET NULL,
            sender TEXT NOT NULL DEFAULT 'user',
            content TEXT NOT NULL,
            delivered INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            delivered_at TEXT
        );

        CREATE INDEX IF NOT EXISTS idx_quest_member_instructions_pending
            ON quest_member_instructions(run_id, party_member_id, delivered, created_at ASC);

        ",
    )?;

    Ok(())
}

fn migrate_v2_archive_columns_and_detach_trigger(tx: &Transaction<'_>) -> Result<()> {
    for (col, def) in [
        ("archived", "INTEGER NOT NULL DEFAULT 0"),
        ("archived_at", "TEXT"),
    ] {
        let exists = tx
            .prepare(&format!(
                "SELECT 1 FROM pragma_table_info('quests') WHERE name = '{col}'"
            ))?
            .exists([])?;
        if !exists {
            tx.execute_batch(&format!("ALTER TABLE quests ADD COLUMN {col} {def};"))?;
        }
    }
    // Preserve ON DELETE SET NULL and referential integrity for sessions.quest_id
    // via extension-owned triggers so both Phase 2 and rolled-back v0.19 clients
    // detach sessions on Quest delete and reject links to missing Quests.
    tx.execute_batch(
        "
        CREATE TRIGGER IF NOT EXISTS trg_quests_after_delete_detach_sessions
        AFTER DELETE ON quests
        BEGIN
            UPDATE sessions SET quest_id = NULL WHERE quest_id = OLD.id;
        END;

        CREATE TRIGGER IF NOT EXISTS trg_sessions_before_insert_check_quest
        BEFORE INSERT ON sessions
        WHEN NEW.quest_id IS NOT NULL
          AND NOT EXISTS (SELECT 1 FROM quests WHERE id = NEW.quest_id)
        BEGIN
            SELECT RAISE(ABORT, 'FOREIGN KEY constraint failed');
        END;

        CREATE TRIGGER IF NOT EXISTS trg_sessions_before_update_check_quest
        BEFORE UPDATE OF quest_id ON sessions
        WHEN NEW.quest_id IS NOT NULL
          AND NOT EXISTS (SELECT 1 FROM quests WHERE id = NEW.quest_id)
        BEGIN
            SELECT RAISE(ABORT, 'FOREIGN KEY constraint failed');
        END;
        ",
    )?;
    Ok(())
}

struct QuestStorageHooks;

impl SessionGroupHooks for QuestStorageHooks {
    fn clear_missing_session_groups(&self, tx: &Transaction<'_>) -> Result<()> {
        tx.execute(
            "UPDATE sessions SET quest_id = NULL
             WHERE quest_id IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM quests WHERE id = sessions.quest_id)",
            [],
        )?;
        Ok(())
    }

    fn rebase_scratch_paths(
        &self,
        tx: &Transaction<'_>,
        project_id: &str,
        old_root: &str,
        new_root: &str,
    ) -> Result<()> {
        let new_root_path = Path::new(new_root);
        // Party Members remember their folder too (direct follow-ups use it).
        let members: Vec<(String, String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT m.id, m.workdir_path, m.quest_id
                 FROM party_members m JOIN quests q ON q.id = m.quest_id
                 WHERE q.project_id = ?1 AND m.is_worktree = 0 AND m.workdir_path IS NOT NULL",
            )?;
            let rows = stmt.query_map(params![project_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (member_id, path, quest_id) in members {
            let path = paths::simplify_path(&path);
            let rebased = if old_root != new_root {
                scratch::rebase_scratch_path(&path, old_root, new_root)
                    .unwrap_or_else(|| path.clone())
            } else {
                path.clone()
            };
            let fixed = if Path::new(&rebased) == new_root_path {
                let dir = scratch::scratch_group_dir(new_root_path, &quest_id);
                paths::simplify_path(&dir.to_string_lossy())
            } else {
                rebased
            };
            if fixed != path {
                tx.execute(
                    "UPDATE party_members SET workdir_path = ?2 WHERE id = ?1",
                    params![member_id, fixed],
                )?;
            }
        }
        Ok(())
    }

    fn on_group_sessions_unarchived(&self, tx: &Transaction<'_>, group_id: &str) -> Result<()> {
        tx.execute(
            "UPDATE quests SET archived = 0, archived_at = NULL WHERE id = ?1",
            params![group_id],
        )?;
        Ok(())
    }
    fn archive_groups(
        &self,
        tx: &Transaction<'_>,
        cutoff: &str,
        now_s: &str,
        protected: &[String],
        report: &mut RetentionReport,
    ) -> Result<()> {
        let prot = protected_params(protected);
        let prot_in = placeholders(prot.len());
        tx.execute(
            "UPDATE quests SET archived_at = ?1 WHERE archived = 1 AND archived_at IS NULL",
            params![now_s],
        )?;

        let quests = collect_ids(
            tx,
            &format!(
                "SELECT q.id FROM quests q
                         WHERE q.archived = 0 AND q.pinned = 0
                           AND q.status IN ({FINISHED_QUEST_STATES})
                           AND q.updated_at < ?
                           AND NOT {QUEST_EXECUTING}
                           AND NOT EXISTS (
                             SELECT 1 FROM sessions s WHERE s.quest_id = q.id
                               AND (s.updated_at >= ? OR s.pinned = 1 OR s.id IN ({prot_in})
                                    OR s.status IN ({ACTIVE_SESSION_STATES})))"
            ),
            params_from_iter(
                [cutoff.to_owned(), cutoff.to_owned()]
                    .into_iter()
                    .chain(prot.iter().cloned()),
            ),
        )?;
        for id in &quests {
            report.newly_archived_session_ids.extend(collect_ids(
                tx,
                "SELECT id FROM sessions WHERE quest_id = ?1 AND archived = 0",
                params![id],
            )?);
            tx.execute(
                "UPDATE quests SET archived = 1, archived_at = ?2 WHERE id = ?1",
                params![id, now_s],
            )?;
            tx.execute(
                "UPDATE sessions SET archived = 1, archived_at = ?2
                         WHERE quest_id = ?1 AND archived = 0",
                params![id, now_s],
            )?;
        }
        report.archived_groups += quests.len();

        Ok(())
    }

    fn list_archived_groups(&self, conn: &Connection) -> Result<Vec<ArchivedItem>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT q.id, q.project_id, p.name, q.title, q.archived_at,
                    {QUEST_HAS_WORKTREE},
                    p.scratch != 0
             FROM quests q JOIN projects p ON p.id = q.project_id
             WHERE q.archived = 1 AND q.archived_at IS NOT NULL"
        ))?;
        read_archived_items(&mut stmt, ArchivedKind::Group)
    }

    fn is_group_archived(&self, conn: &Connection, group_id: &str) -> Result<bool> {
        let archived: Option<i64> = conn
            .query_row(
                "SELECT archived FROM quests WHERE id = ?1",
                params![group_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(archived == Some(1))
    }
}
/// Quest states after which the Quest no longer changes on its own.
const FINISHED_QUEST_STATES: &str = "'completed', 'archived'";

/// The Quest `q` has Party Execution in progress (the same check as
/// `Storage::delete_quest`).
const QUEST_EXECUTING: &str = "(EXISTS (SELECT 1 FROM quest_runs r
       WHERE r.quest_id = q.id AND r.status IN ('running', 'pausing'))
     OR EXISTS (SELECT 1 FROM quest_tasks t
       WHERE t.quest_id = q.id AND t.active_attempt_id IS NOT NULL))";

/// One of the sessions of Quest `q` has its own git worktree.
const QUEST_HAS_WORKTREE: &str = "EXISTS (SELECT 1 FROM sessions s
       JOIN session_workdirs w ON w.session_id = s.id
       WHERE s.quest_id = q.id AND w.is_worktree = 1)";
