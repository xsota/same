use crate::consolidation::{ConsolidationRunRecord, QuestConsolidationInput};
use crate::mcp::{
    McpAuthType, McpCallLog, McpExecMode, McpPermissionMode, McpProfile, McpScope,
    McpServerAssignment, McpServerConfig, McpToolRule, McpTransportKind,
};
use crate::memory::{
    build_memory_snippet, escape_like_pattern, sanitize_fts5_query, MemoryApprovalStatus,
    MemoryCategory, MemoryItem, MemoryScope, MemorySearchHit, MemorySearchQuery, MemorySourceKind,
    MemoryStatus,
};
use crate::models::{
    AgentRun, AgentRunStatus, ApprovalMode, ContextCheckpoint, HandoffMode, Message, MessageRole,
    Project, ProviderSession, ProviderSessionStatus, Quest, QuestStatus, Session, SessionStatus,
    SessionWorkdir, StructuredContext, ToolCallRecord, WorkdirMode, Workspace,
};
use crate::quest::{
    build_inherited_quest_fields, validate_quest_plan, validate_quest_status_transition,
    PartyMemberProposalKind, PartyMemberProposalResult, PlannedPartyMember, PlannedTask,
    QuestDefinitionUpdate, QuestInheritableSnapshot, QuestInheritanceRequest, QuestPlan,
    QuestPlanStatus, QuestQuestion, QuestQuestionStatus,
};
use crate::runtime::{QuestTaskStatus, TaskArtifact};
use crate::skills::{
    Skill, SkillAssignment, SkillDeployment, SkillDeploymentMethod, SkillDeploymentStatus,
    SkillScope, SkillSourceType,
};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::Mutex;
use uuid::Uuid;

pub struct Storage {
    pub(crate) conn: Mutex<Connection>,
}

impl Storage {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)
            .with_context(|| format!("Failed to open SQLite DB at {}", path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA temp_store = MEMORY;
             PRAGMA cache_size = -16000;
             PRAGMA foreign_keys = ON;",
        )?;
        let storage = Self {
            conn: Mutex::new(conn),
        };
        storage.migrate()?;
        Ok(storage)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        let storage = Self {
            conn: Mutex::new(conn),
        };
        storage.migrate()?;
        Ok(storage)
    }

    fn migrate(&self) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS workspaces (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS projects (
                id TEXT PRIMARY KEY,
                workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
                name TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                workdir TEXT NOT NULL,
                instructions TEXT NOT NULL DEFAULT '',
                pinned INTEGER NOT NULL DEFAULT 0,
                archived INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS quests (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                title TEXT NOT NULL,
                goal TEXT NOT NULL DEFAULT '',
                instructions TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'active',
                pinned INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                quest_id TEXT REFERENCES quests(id) ON DELETE SET NULL,
                title TEXT NOT NULL,
                provider_id TEXT NOT NULL,
                model TEXT,
                external_session_id TEXT,
                status TEXT NOT NULL DEFAULT 'idle',
                pinned INTEGER NOT NULL DEFAULT 0,
                archived INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS messages (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                thinking TEXT,
                tool_calls_json TEXT NOT NULL DEFAULT '[]',
                provider_id TEXT,
                model TEXT,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_projects_workspace ON projects(workspace_id);
            CREATE INDEX IF NOT EXISTS idx_quests_project ON quests(project_id);
            CREATE INDEX IF NOT EXISTS idx_sessions_project ON sessions(project_id);
            CREATE INDEX IF NOT EXISTS idx_messages_session ON messages(session_id, created_at);

            CREATE TABLE IF NOT EXISTS skills (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                scope TEXT NOT NULL,
                project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
                path TEXT NOT NULL,
                source_type TEXT NOT NULL DEFAULT 'manual',
                source_uri TEXT,
                source_ref TEXT,
                source_revision TEXT,
                enabled INTEGER NOT NULL DEFAULT 1,
                content_hash TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS skill_assignments (
                skill_id TEXT NOT NULL REFERENCES skills(id) ON DELETE CASCADE,
                project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                enabled INTEGER NOT NULL,
                PRIMARY KEY (skill_id, project_id)
            );

            CREATE TABLE IF NOT EXISTS skill_deployments (
                skill_id TEXT NOT NULL REFERENCES skills(id) ON DELETE CASCADE,
                provider_id TEXT NOT NULL,
                project_id TEXT NOT NULL DEFAULT '',
                execution_target TEXT NOT NULL,
                deployment_path TEXT NOT NULL DEFAULT '',
                deployment_method TEXT NOT NULL,
                deployed_hash TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL,
                last_error TEXT,
                last_synced_at TEXT,
                PRIMARY KEY (skill_id, provider_id, project_id, execution_target)
            );

            CREATE INDEX IF NOT EXISTS idx_skills_scope_project ON skills(scope, project_id);
            CREATE INDEX IF NOT EXISTS idx_skill_assignments_project ON skill_assignments(project_id);
            CREATE INDEX IF NOT EXISTS idx_skill_deployments_provider ON skill_deployments(provider_id, project_id);
            ",
        )?;
        // Columns added after the first release.
        let has_effort = conn
            .prepare("SELECT 1 FROM pragma_table_info('sessions') WHERE name = 'effort'")?
            .exists([])?;
        if !has_effort {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN effort TEXT;")?;
        }
        let has_mode = conn
            .prepare("SELECT 1 FROM pragma_table_info('sessions') WHERE name = 'approval_mode'")?
            .exists([])?;
        if !has_mode {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN approval_mode TEXT;")?;
        }
        let has_handoff = conn
            .prepare("SELECT 1 FROM pragma_table_info('sessions') WHERE name = 'handoff_mode'")?
            .exists([])?;
        if !has_handoff {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN handoff_mode TEXT;")?;
        }
        let has_cutoff = conn
            .prepare(
                "SELECT 1 FROM pragma_table_info('sessions') WHERE name = 'handoff_cutoff_message_id'",
            )?
            .exists([])?;
        if !has_cutoff {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN handoff_cutoff_message_id TEXT;")?;
        }

        // Parallel Sessions, Provider Sessions, Context Checkpoints, and Session Workdirs.
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS provider_sessions (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                provider_id TEXT NOT NULL,
                external_session_id TEXT NOT NULL,
                model TEXT,
                exec_mode TEXT NOT NULL DEFAULT 'auto',
                workdir TEXT NOT NULL DEFAULT '',
                last_synced_message_id TEXT,
                status TEXT NOT NULL DEFAULT 'active',
                created_at TEXT NOT NULL,
                last_used_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_provider_sessions_lookup
                ON provider_sessions(session_id, provider_id, status);

            CREATE TABLE IF NOT EXISTS agent_runs (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                provider_session_id TEXT REFERENCES provider_sessions(id) ON DELETE SET NULL,
                provider_id TEXT NOT NULL,
                model TEXT,
                status TEXT NOT NULL DEFAULT 'running',
                started_at TEXT NOT NULL,
                finished_at TEXT,
                error TEXT
            );

            CREATE INDEX IF NOT EXISTS idx_agent_runs_session
                ON agent_runs(session_id, started_at);

            CREATE TABLE IF NOT EXISTS context_checkpoints (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                summary_json TEXT NOT NULL,
                covered_until_message_id TEXT,
                token_estimate INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_context_checkpoints_session
                ON context_checkpoints(session_id, created_at);

            CREATE TABLE IF NOT EXISTS session_workdirs (
                session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
                mode TEXT NOT NULL DEFAULT 'shared',
                path TEXT NOT NULL,
                base_branch TEXT,
                branch_name TEXT,
                is_worktree INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_sessions_active
                ON sessions(archived, status, updated_at);
            CREATE INDEX IF NOT EXISTS idx_sessions_project_list
                ON sessions(project_id, archived, pinned DESC, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_session_workdirs_path
                ON session_workdirs(path);
            CREATE INDEX IF NOT EXISTS idx_skill_deployments_target
                ON skill_deployments(provider_id, project_id, execution_target);

            CREATE TABLE IF NOT EXISTS mcp_servers (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL UNIQUE,
                description TEXT NOT NULL DEFAULT '',
                transport TEXT NOT NULL DEFAULT 'stdio',
                command TEXT NOT NULL DEFAULT '',
                args_json TEXT NOT NULL DEFAULT '[]',
                env_json TEXT NOT NULL DEFAULT '{}',
                url TEXT NOT NULL DEFAULT '',
                headers_json TEXT NOT NULL DEFAULT '{}',
                auth_type TEXT NOT NULL DEFAULT 'none',
                auth_header TEXT,
                credential_ref TEXT,
                exec_mode TEXT NOT NULL DEFAULT 'auto',
                scope TEXT NOT NULL DEFAULT 'global',
                scope_id TEXT,
                timeout_secs INTEGER NOT NULL DEFAULT 30,
                enabled INTEGER NOT NULL DEFAULT 1,
                default_permission TEXT NOT NULL DEFAULT 'allow',
                read_only_allowed INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_mcp_servers_scope
                ON mcp_servers(scope, scope_id);

            CREATE TABLE IF NOT EXISTS mcp_server_assignments (
                server_id TEXT NOT NULL REFERENCES mcp_servers(id) ON DELETE CASCADE,
                scope TEXT NOT NULL,
                scope_id TEXT NOT NULL,
                enabled INTEGER,
                permission_override TEXT,
                PRIMARY KEY (server_id, scope, scope_id)
            );

            CREATE INDEX IF NOT EXISTS idx_mcp_assignments_scope
                ON mcp_server_assignments(scope, scope_id);

            CREATE TABLE IF NOT EXISTS mcp_tool_rules (
                server_id TEXT NOT NULL REFERENCES mcp_servers(id) ON DELETE CASCADE,
                tool_name TEXT NOT NULL,
                permission TEXT NOT NULL DEFAULT 'allow',
                read_only_safe INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (server_id, tool_name)
            );

            CREATE TABLE IF NOT EXISTS mcp_profiles (
                id TEXT PRIMARY KEY,
                project_id TEXT,
                session_id TEXT,
                workdir TEXT NOT NULL DEFAULT '',
                read_only INTEGER NOT NULL DEFAULT 0,
                policy_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS mcp_pending_secret_deletes (
                credential_ref TEXT PRIMARY KEY,
                created_at TEXT NOT NULL,
                ready_at TEXT NOT NULL DEFAULT '',
                state TEXT NOT NULL DEFAULT 'deleting'
            );

            CREATE TABLE IF NOT EXISTS mcp_call_logs (
                id TEXT PRIMARY KEY,
                session_id TEXT,
                server_id TEXT NOT NULL,
                server_name TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                status TEXT NOT NULL,
                duration_ms INTEGER NOT NULL DEFAULT 0,
                error TEXT,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_mcp_call_logs_server
                ON mcp_call_logs(server_id, created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_mcp_call_logs_session
                ON mcp_call_logs(session_id, created_at DESC);
            ",
        )?;

        let user_version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if user_version < 2 {
            // Backfill legacy single `sessions.external_session_id` rows into `provider_sessions`.
            let mut stmt = conn.prepare(
                "SELECT s.id, s.provider_id, s.external_session_id, s.model, p.workdir, s.created_at, s.updated_at,
                        (SELECT m.id FROM messages m WHERE m.session_id = s.id ORDER BY m.created_at DESC LIMIT 1)
                 FROM sessions s
                 JOIN projects p ON p.id = s.project_id
                 WHERE s.external_session_id IS NOT NULL AND s.external_session_id != ''",
            )?;
            let legacy_rows: Vec<(
                String,
                String,
                String,
                Option<String>,
                String,
                String,
                String,
                Option<String>,
            )> = stmt
                .query_map([], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);

            for (sid, pid, ext_id, model, workdir, created_at, updated_at, last_msg_id) in
                legacy_rows
            {
                let exists = conn
                    .prepare(
                        "SELECT 1 FROM provider_sessions
                         WHERE session_id = ?1 AND provider_id = ?2 AND external_session_id = ?3",
                    )?
                    .exists(params![sid, pid, ext_id])?;
                if !exists {
                    conn.execute(
                        "INSERT INTO provider_sessions
                         (id, session_id, provider_id, external_session_id, model, exec_mode, workdir, last_synced_message_id, status, created_at, last_used_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, '', ?6, ?7, 'active', ?8, ?9)",
                        params![
                            Uuid::new_v4().to_string(),
                            sid,
                            pid,
                            ext_id,
                            model,
                            crate::paths::simplify_path(&workdir),
                            last_msg_id,
                            created_at,
                            updated_at,
                        ],
                    )?;
                }
            }
            conn.execute_batch("PRAGMA user_version = 2;")?;
        }
        if user_version < 3 {
            conn.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS memories (
                    id TEXT PRIMARY KEY,
                    scope TEXT NOT NULL DEFAULT 'project',
                    project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
                    category TEXT NOT NULL DEFAULT 'other',
                    title TEXT NOT NULL,
                    content TEXT NOT NULL,
                    tags_json TEXT NOT NULL DEFAULT '[]',
                    source_kind TEXT NOT NULL DEFAULT 'user_explicit',
                    source_ref TEXT,
                    approval_status TEXT NOT NULL DEFAULT 'approved',
                    approved_at TEXT,
                    status TEXT NOT NULL DEFAULT 'active',
                    revision INTEGER NOT NULL DEFAULT 1,
                    supersedes_id TEXT REFERENCES memories(id) ON DELETE SET NULL,
                    base_revision INTEGER,
                    pinned INTEGER NOT NULL DEFAULT 0,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );

                CREATE INDEX IF NOT EXISTS idx_memories_scope_project_status
                    ON memories(scope, project_id, status, pinned DESC, updated_at DESC);
                CREATE INDEX IF NOT EXISTS idx_memories_supersedes
                    ON memories(supersedes_id);

                CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
                    memory_id UNINDEXED,
                    title,
                    content,
                    tags_text
                );

                PRAGMA user_version = 3;
                ",
            )?;
        }
        // Ensure cascading deletes (e.g. deleting a project) also clean up `memories_fts`.
        conn.execute_batch(
            "CREATE TRIGGER IF NOT EXISTS trg_memories_after_delete
             AFTER DELETE ON memories
             BEGIN
                 DELETE FROM memories_fts WHERE memory_id = OLD.id;
             END;",
        )?;
        if user_version < 4 {
            conn.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS memory_consolidation_runs (
                    id TEXT PRIMARY KEY,
                    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                    session_id TEXT REFERENCES sessions(id) ON DELETE SET NULL,
                    provider_id TEXT NOT NULL,
                    model TEXT,
                    last_message_id TEXT,
                    proposals_created INTEGER NOT NULL DEFAULT 0,
                    summary TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT 'ok',
                    error TEXT,
                    created_at TEXT NOT NULL
                );

                CREATE INDEX IF NOT EXISTS idx_mem_consolidation_runs_lookup
                    ON memory_consolidation_runs(project_id, session_id, created_at DESC);

                PRAGMA user_version = 4;
                ",
            )?;
        }
        if user_version < 5 {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let current_ver: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if current_ver < 5 {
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

                    PRAGMA user_version = 5;
                    ",
                )?;
            }
            tx.commit()?;
        }
        if user_version < 6 {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let current_ver: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if current_ver < 6 {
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
                        updated_at TEXT NOT NULL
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

                    PRAGMA user_version = 6;
                    ",
                )?;
            }
            tx.commit()?;
        }
        if user_version < 7 {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let current_ver: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if current_ver < 7 {
                for (col, def) in [
                    (
                        "parent_quest_id",
                        "TEXT REFERENCES quests(id) ON DELETE SET NULL",
                    ),
                    ("inherited_fields_json", "TEXT NOT NULL DEFAULT '[]'"),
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
                        tx.execute_batch(&format!(
                            "ALTER TABLE quest_runs ADD COLUMN {col} {def};"
                        ))?;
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

                    PRAGMA user_version = 7;
                    ",
                )?;
            }
            tx.commit()?;
        }
        if user_version < 8 {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let current_ver: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if current_ver < 8 {
                let now_str = Utc::now().to_rfc3339();
                tx.execute_batch(
                    "
                    CREATE TABLE IF NOT EXISTS extensions (
                        id TEXT PRIMARY KEY,
                        enabled INTEGER NOT NULL DEFAULT 1,
                        updated_at TEXT NOT NULL
                    );

                    CREATE TABLE IF NOT EXISTS extension_migrations (
                        extension_id TEXT NOT NULL,
                        version INTEGER NOT NULL,
                        applied_at TEXT NOT NULL,
                        PRIMARY KEY (extension_id, version)
                    );
                    ",
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO extensions (id, enabled, updated_at) VALUES (?1, 1, ?2)",
                    params![crate::extensions::QUEST_EXTENSION_ID, now_str],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO extension_migrations (extension_id, version, applied_at) VALUES (?1, 1, ?2)",
                    params![crate::extensions::QUEST_EXTENSION_ID, now_str],
                )?;
                tx.execute_batch("PRAGMA user_version = 8;")?;
            }
            tx.commit()?;
        }
        if user_version < 9 {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let current_ver: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if current_ver < 9 {
                // Legacy `WorkdirMode::ReadOnly` sessions previously overrode their stored
                // approval mode to Plan (and were only creatable on Plan-capable providers).
                // When migrating them to `shared`, migrate both `sessions` and `party_members`
                // to `plan` so upgrading never silently enables writes (including on Codex,
                // where `ask` uses `workspaceWrite`).
                tx.execute_batch(
                    "
                    UPDATE sessions
                    SET approval_mode = 'plan'
                    WHERE id IN (SELECT session_id FROM session_workdirs WHERE mode = 'read_only')
                      AND (approval_mode IS NULL OR approval_mode != 'plan');

                    UPDATE party_members
                    SET approval_mode = 'plan'
                    WHERE session_id IN (SELECT session_id FROM session_workdirs WHERE mode = 'read_only')
                      AND (approval_mode IS NULL OR approval_mode != 'plan');

                    UPDATE session_workdirs
                    SET mode = 'shared'
                    WHERE mode = 'read_only';

                    PRAGMA user_version = 9;
                    ",
                )?;
            }
            tx.commit()?;
        }
        // Retention: when a session or Quest was archived (sessions already
        // had an `archived` flag; Quests get one).
        for (table, col, def) in [
            ("sessions", "archived_at", "TEXT"),
            ("quests", "archived", "INTEGER NOT NULL DEFAULT 0"),
            ("quests", "archived_at", "TEXT"),
            // The built-in "No project" row (see `ensure_scratch_project`).
            ("projects", "scratch", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            let exists = conn
                .prepare(&format!(
                    "SELECT 1 FROM pragma_table_info('{table}') WHERE name = '{col}'"
                ))?
                .exists([])?;
            if !exists {
                conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {def};"))?;
            }
        }
        Ok(())
    }

    pub fn ensure_default_workspace(&self) -> Result<Workspace> {
        let workspaces = self.list_workspaces()?;
        if let Some(ws) = workspaces.into_iter().next() {
            return Ok(ws);
        }
        self.create_workspace("Default Workspace")
    }

    pub fn create_workspace(&self, name: &str) -> Result<Workspace> {
        let now = Utc::now();
        let ws = Workspace {
            id: Uuid::new_v4().to_string(),
            name: name.to_string(),
            created_at: now,
            updated_at: now,
        };
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO workspaces (id, name, created_at, updated_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                ws.id,
                ws.name,
                ws.created_at.to_rfc3339(),
                ws.updated_at.to_rfc3339()
            ],
        )?;
        Ok(ws)
    }

    pub fn list_workspaces(&self) -> Result<Vec<Workspace>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, created_at, updated_at FROM workspaces ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Workspace {
                id: r.get(0)?,
                name: r.get(1)?,
                created_at: parse_dt(r.get::<_, String>(2)?),
                updated_at: parse_dt(r.get::<_, String>(3)?),
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn create_project(
        &self,
        workspace_id: &str,
        name: &str,
        workdir: &str,
        description: &str,
    ) -> Result<Project> {
        let now = Utc::now();
        let project = Project {
            id: Uuid::new_v4().to_string(),
            workspace_id: workspace_id.to_string(),
            name: name.to_string(),
            description: description.to_string(),
            workdir: workdir.to_string(),
            instructions: String::new(),
            pinned: false,
            archived: false,
            created_at: now,
            updated_at: now,
            scratch: false,
        };
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO projects (id, workspace_id, name, description, workdir, instructions, pinned, archived, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                project.id,
                project.workspace_id,
                project.name,
                project.description,
                project.workdir,
                project.instructions,
                project.pinned as i64,
                project.archived as i64,
                project.created_at.to_rfc3339(),
                project.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(project)
    }

    pub fn ensure_project_for_path(&self, workspace_id: &str, workdir: &Path) -> Result<Project> {
        let canon = workdir
            .canonicalize()
            .unwrap_or_else(|_| workdir.to_path_buf());
        let workdir_str = crate::paths::simplify_path(&canon.to_string_lossy());
        let projects = self.list_projects(workspace_id)?;
        if let Some(existing) = projects
            .into_iter()
            .find(|p| !p.scratch && p.workdir == workdir_str)
        {
            return Ok(existing);
        }
        let name = Path::new(&workdir_str)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "Project".to_string());
        self.create_project(workspace_id, &name, &workdir_str, "")
    }

    /// The built-in "No project" project, for sessions that are not about any
    /// folder. It is created on first use with `workdir` as its working
    /// directory (a SAME-managed folder) and found by its marker afterwards,
    /// so renaming or moving it never makes a second one. Its workdir is
    /// refreshed if the data directory moved.
    pub fn ensure_scratch_project(&self, workspace_id: &str, workdir: &Path) -> Result<Project> {
        let workdir_str = crate::paths::simplify_path(&workdir.to_string_lossy());
        let id = {
            let mut conn = self.conn.lock().unwrap();
            // IMMEDIATE takes the write lock before the lookup, so two SAME
            // instances starting together cannot both create one.
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let existing: Option<(String, String)> = tx
                .query_row(
                    "SELECT id, workdir FROM projects WHERE workspace_id = ?1 AND scratch = 1
                     ORDER BY created_at ASC LIMIT 1",
                    params![workspace_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let id = match existing {
                Some((id, old_root)) => {
                    tx.execute(
                        "UPDATE projects SET workdir = ?2, archived = 0 WHERE id = ?1",
                        params![id, workdir_str],
                    )?;
                    Self::rebase_scratch_workdirs(&tx, &id, &old_root, &workdir_str)?;
                    id
                }
                None => {
                    let id = Uuid::new_v4().to_string();
                    let now = Utc::now().to_rfc3339();
                    tx.execute(
                        "INSERT INTO projects (id, workspace_id, name, description, workdir,
                             instructions, pinned, archived, created_at, updated_at, scratch)
                         VALUES (?1, ?2, 'No project', '', ?3, '', 0, 0, ?4, ?4, 1)",
                        params![id, workspace_id, workdir_str, now],
                    )?;
                    id
                }
            };
            tx.commit()?;
            id
        };
        self.get_project(&id)?
            .context("built-in No project row vanished")
    }

    /// Keeps the recorded folders of the scratch project's sessions valid:
    /// paths under the old root (the data directory moved) are moved under
    /// the new one, and a bare root (recorded before each session and Quest
    /// got its own folder) becomes the session's or Quest's own folder.
    fn rebase_scratch_workdirs(
        conn: &Connection,
        project_id: &str,
        old_root: &str,
        new_root: &str,
    ) -> Result<()> {
        let rows: Vec<(String, String, Option<String>)> = {
            let mut stmt = conn.prepare(
                "SELECT w.session_id, w.path, s.quest_id
                 FROM session_workdirs w JOIN sessions s ON s.id = w.session_id
                 WHERE s.project_id = ?1 AND w.is_worktree = 0",
            )?;
            let rows = stmt.query_map(params![project_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let new_root_path = Path::new(new_root);
        for (sid, path, quest_id) in rows {
            let path = crate::paths::simplify_path(&path);
            let rebased = if old_root != new_root {
                crate::scratch::rebase_scratch_path(&path, old_root, new_root)
                    .unwrap_or_else(|| path.clone())
            } else {
                path.clone()
            };
            let fixed = if Path::new(&rebased) == new_root_path {
                let dir = crate::scratch::scratch_workdir(new_root_path, &sid, quest_id.as_deref());
                crate::paths::simplify_path(&dir.to_string_lossy())
            } else {
                rebased
            };
            if fixed != path {
                conn.execute(
                    "UPDATE session_workdirs SET path = ?2 WHERE session_id = ?1",
                    params![sid, fixed],
                )?;
            }
        }
        // Party Members remember their folder too (direct follow-ups use it).
        let members: Vec<(String, String, String)> = {
            let mut stmt = conn.prepare(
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
            let path = crate::paths::simplify_path(&path);
            let rebased = if old_root != new_root {
                crate::scratch::rebase_scratch_path(&path, old_root, new_root)
                    .unwrap_or_else(|| path.clone())
            } else {
                path.clone()
            };
            let fixed = if Path::new(&rebased) == new_root_path {
                let dir = crate::scratch::scratch_quest_dir(new_root_path, &quest_id);
                crate::paths::simplify_path(&dir.to_string_lossy())
            } else {
                rebased
            };
            if fixed != path {
                conn.execute(
                    "UPDATE party_members SET workdir_path = ?2 WHERE id = ?1",
                    params![member_id, fixed],
                )?;
            }
        }
        Ok(())
    }

    /// Projects of a workspace: the built-in "No project" first, then pinned
    /// ones, then the most recently used.
    pub fn list_projects(&self, workspace_id: &str) -> Result<Vec<Project>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, workspace_id, name, description, workdir, instructions, pinned, archived, created_at, updated_at, scratch
             FROM projects WHERE workspace_id = ?1 AND archived = 0
             ORDER BY scratch DESC, pinned DESC, updated_at DESC",
        )?;
        let rows = stmt.query_map(params![workspace_id], |r| {
            Ok(Project {
                id: r.get(0)?,
                workspace_id: r.get(1)?,
                name: r.get(2)?,
                description: r.get(3)?,
                // Older rows may hold a Windows verbatim path (`\\?\...`).
                workdir: crate::paths::simplify_path(&r.get::<_, String>(4)?),
                instructions: r.get(5)?,
                pinned: r.get::<_, i64>(6)? != 0,
                archived: r.get::<_, i64>(7)? != 0,
                created_at: parse_dt(r.get::<_, String>(8)?),
                updated_at: parse_dt(r.get::<_, String>(9)?),
                scratch: r.get::<_, i64>(10)? != 0,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn delete_project(&self, project_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        // The built-in "No project" row is never deleted: that would cascade
        // away every session in it.
        conn.execute(
            "DELETE FROM projects WHERE id = ?1 AND scratch = 0",
            params![project_id],
        )?;
        Ok(())
    }

    pub fn get_project(&self, project_id: &str) -> Result<Option<Project>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, workspace_id, name, description, workdir, instructions, pinned, archived, created_at, updated_at, scratch
             FROM projects WHERE id = ?1",
            params![project_id],
            |r| {
                Ok(Project {
                    id: r.get(0)?,
                    workspace_id: r.get(1)?,
                    name: r.get(2)?,
                    description: r.get(3)?,
                    workdir: crate::paths::simplify_path(&r.get::<_, String>(4)?),
                    instructions: r.get(5)?,
                    pinned: r.get::<_, i64>(6)? != 0,
                    archived: r.get::<_, i64>(7)? != 0,
                    created_at: parse_dt(r.get::<_, String>(8)?),
                    updated_at: parse_dt(r.get::<_, String>(9)?),
                    scratch: r.get::<_, i64>(10)? != 0,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn create_quest(&self, project_id: &str, title: &str, goal: &str) -> Result<Quest> {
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
        self.insert_quest_record(&quest)?;
        Ok(quest)
    }

    /// Creates a Phase 3 Quest starting in [`QuestStatus::Clarifying`] from a
    /// natural-language user request (and optional inherited context summary).
    pub fn create_quest_clarifying(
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
        self.insert_quest_record(&quest)?;
        Ok(quest)
    }

    fn insert_quest_record(&self, quest: &Quest) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        Self::insert_quest_record_conn(&conn, quest)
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

    pub fn list_quests(&self, project_id: &str) -> Result<Vec<Quest>> {
        let conn = self.conn.lock().unwrap();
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
    }

    pub fn list_child_quests(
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
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, project_id, title, goal, instructions,
                    initial_request, background, success_criteria_json, constraints_json,
                    context_summary, context_sources_json, leader_session_id, approved_plan_id,
                    parent_quest_id, inherited_fields_json,
                    status, pinned, created_at, updated_at
             FROM quests WHERE parent_quest_id = ?1 AND project_id = ?2
             ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map(params![parent_quest_id, expected_project_id], row_to_quest)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Extracts a sanitized preview of inheritable fields (background, context, artifacts,
    /// decisions, unresolved items, constraints) from an existing Quest and its latest Run.
    /// Enforces strict project isolation.
    pub fn extract_quest_inheritable_snapshot(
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
                let item = crate::context::ContextManager::sanitize_text(&format!(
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
            parent_quest_title: crate::context::ContextManager::sanitize_text(&parent.title),
            background: crate::context::ContextManager::sanitize_text(&parent.background),
            context_summary: crate::context::ContextManager::sanitize_text(&parent.context_summary),
            context_sources: parent
                .context_sources
                .iter()
                .map(|s| crate::context::ContextManager::sanitize_text(s.trim()))
                .filter(|s| !s.is_empty())
                .collect(),
            constraints: parent
                .constraints
                .iter()
                .map(|c| crate::context::ContextManager::sanitize_text(c.trim()))
                .filter(|c| !c.is_empty())
                .collect(),
            artifacts,
            decisions,
            unresolved_items,
        })
    }

    /// Creates a new child [`Quest`] in [`QuestStatus::Clarifying`] by selectively inheriting
    /// ONLY the categories opted into via `request.selection` from `request.parent_quest_id`.
    /// Enforces strict project isolation and never copies plan approvals or leader bindings.
    pub fn create_inherited_quest(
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
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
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
        Self::insert_quest_record_conn(&tx, &child)?;
        tx.commit()?;
        Ok(child)
    }

    /// Loads the project-scoped [`QuestConsolidationInput`] (Quest metadata, latest Run,
    /// tasks, and answered clarifying questions) used to construct a `QuestExtracted`
    /// Project Memory consolidation prompt.
    pub fn load_quest_consolidation_input(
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

    pub fn get_quest(&self, quest_id: &str) -> Result<Option<Quest>> {
        let conn = self.conn.lock().unwrap();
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
    }

    pub fn get_quest_scoped(
        &self,
        quest_id: &str,
        expected_project_id: &str,
    ) -> Result<Option<Quest>> {
        let Some(q) = self.get_quest(quest_id)? else {
            return Ok(None);
        };
        if q.project_id != expected_project_id {
            return Ok(None);
        }
        Ok(Some(q))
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

    /// Assigns (or hands over) the authorized Party Leader session for `quest_id`.
    /// Old leader sessions immediately lose write authorization in Core/Gateway.
    pub fn set_quest_leader_session(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        leader_session_id: &str,
    ) -> Result<Quest> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut quest = Self::get_quest_tx(&tx, quest_id)?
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
        tx.commit()?;
        quest.leader_session_id = Some(leader_session_id.to_string());
        quest.updated_at = now;
        Ok(quest)
    }

    /// Updates a Quest's structured definition (objective, background, success criteria,
    /// constraints, collected context/sources).
    /// - Enforces project boundary and (when `acting_leader_session_id` is `Some`) current leader ownership.
    /// - Automatically invalidates any existing approved plan if `goal`, `success_criteria`,
    ///   or `constraints` changed materially, returning `(quest, true)`.
    pub fn update_quest_definition(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        update: QuestDefinitionUpdate,
    ) -> Result<(Quest, bool)> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut quest = Self::get_quest_tx(&tx, quest_id)?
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
        tx.commit()?;
        Ok((quest, invalidated))
    }

    pub fn transition_quest_status(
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
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut quest = Self::get_quest_tx(&tx, quest_id)?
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
        tx.commit()?;
        Ok(quest)
    }

    /// Creates a new revisioned `Proposed` execution plan for `quest_id` and transitions
    /// the quest to [`QuestStatus::AwaitingApproval`]. Never mutates previously approved plans.
    pub fn propose_quest_plan(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        summary: String,
        party_members: Vec<PlannedPartyMember>,
        tasks: Vec<PlannedTask>,
    ) -> Result<QuestPlan> {
        validate_quest_plan(&party_members, &tasks)?;
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let quest = Self::get_quest_tx(&tx, quest_id)?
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
    }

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
    pub fn propose_party_member_change(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        mut member: PlannedPartyMember,
        rationale: &str,
    ) -> Result<PartyMemberProposalResult> {
        use crate::context::ContextManager;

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

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        let mut quest = Self::get_quest_tx(&tx, quest_id)?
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
    }

    pub fn list_quest_plans(
        &self,
        quest_id: &str,
        expected_project_id: &str,
    ) -> Result<Vec<QuestPlan>> {
        let Some(_) = self.get_quest_scoped(quest_id, expected_project_id)? else {
            return Ok(Vec::new());
        };
        let conn = self.conn.lock().unwrap();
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
    }

    pub fn get_latest_quest_plan(
        &self,
        quest_id: &str,
        expected_project_id: &str,
    ) -> Result<Option<QuestPlan>> {
        let Some(_) = self.get_quest_scoped(quest_id, expected_project_id)? else {
            return Ok(None);
        };
        let conn = self.conn.lock().unwrap();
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
    }

    /// Explicitly approves a `Proposed` quest plan revision, freezing any user-customized
    /// party member provider/model/skills/permissions into the immutable approved plan
    /// and transitioning the quest to [`QuestStatus::Approved`].
    pub fn approve_quest_plan(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        plan_id: &str,
        expected_revision: i64,
        customized_members: Option<Vec<PlannedPartyMember>>,
    ) -> Result<(Quest, QuestPlan)> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut quest = Self::get_quest_tx(&tx, quest_id)?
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
        tx.commit()?;
        Ok((quest, plan))
    }

    /// Explicitly rejects a pending `Proposed` plan revision (including mid-run member addition
    /// or permission change proposals). Never mutates an already-approved plan or active runtime
    /// party members.
    pub fn reject_quest_plan(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        plan_id: &str,
    ) -> Result<(Quest, QuestPlan)> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut quest = Self::get_quest_tx(&tx, quest_id)?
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

        tx.commit()?;
        Ok((quest, plan))
    }

    /// Attempts to mutate a plan in place — always rejected for approved plans to enforce immutability.
    pub fn update_quest_plan_summary(
        &self,
        plan_id: &str,
        expected_project_id: &str,
        summary: &str,
    ) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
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
        let quest = Self::get_quest_tx(&tx, &plan.quest_id)?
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
    }

    pub fn add_quest_question(
        &self,
        quest_id: &str,
        expected_project_id: &str,
        acting_leader_session_id: Option<&str>,
        question: String,
        options: Vec<String>,
    ) -> Result<QuestQuestion> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let quest = Self::get_quest_tx(&tx, quest_id)?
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
    }

    pub fn answer_quest_question(
        &self,
        question_id: &str,
        expected_project_id: &str,
        answer: &str,
    ) -> Result<QuestQuestion> {
        let trimmed = answer.trim();
        if trimmed.is_empty() {
            anyhow::bail!("Answer must be non-empty");
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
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
        let quest = Self::get_quest_tx(&tx, &q.quest_id)?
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
        tx.commit()?;
        Ok(q)
    }

    pub fn dismiss_quest_question(
        &self,
        question_id: &str,
        expected_project_id: &str,
    ) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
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
        let quest = Self::get_quest_tx(&tx, &q.quest_id)?
            .ok_or_else(|| anyhow::anyhow!("Quest '{}' not found", q.quest_id))?;
        if quest.project_id != expected_project_id {
            anyhow::bail!("Quest question '{question_id}' does not belong to the active project");
        }
        tx.execute(
            "UPDATE quest_questions SET status = 'dismissed', answered_at = ?2 WHERE id = ?1",
            params![question_id, Utc::now().to_rfc3339()],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn list_quest_questions(
        &self,
        quest_id: &str,
        expected_project_id: &str,
    ) -> Result<Vec<QuestQuestion>> {
        let Some(_) = self.get_quest_scoped(quest_id, expected_project_id)? else {
            return Ok(Vec::new());
        };
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, quest_id, question, options_json, answer, status,
                    asked_by_session_id, created_at, answered_at
             FROM quest_questions WHERE quest_id = ?1
             ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![quest_id], row_to_quest_question)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn create_session(
        &self,
        project_id: &str,
        quest_id: Option<&str>,
        title: &str,
        provider_id: &str,
        model: Option<&str>,
    ) -> Result<Session> {
        let now = Utc::now();
        let session = Session {
            id: Uuid::new_v4().to_string(),
            project_id: project_id.to_string(),
            quest_id: quest_id.map(str::to_string),
            title: title.to_string(),
            provider_id: provider_id.to_string(),
            model: model.map(str::to_string),
            effort: None,
            approval_mode: None,
            handoff_mode: None,
            handoff_cutoff_message_id: None,
            external_session_id: None,
            status: SessionStatus::Idle,
            pinned: false,
            archived: false,
            created_at: now,
            updated_at: now,
        };
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO sessions (id, project_id, quest_id, title, provider_id, model, external_session_id, status, pinned, archived, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                session.id,
                session.project_id,
                session.quest_id,
                session.title,
                session.provider_id,
                session.model,
                session.external_session_id,
                session.status.as_str(),
                session.pinned as i64,
                session.archived as i64,
                session.created_at.to_rfc3339(),
                session.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(session)
    }

    pub fn list_sessions(&self, project_id: &str) -> Result<Vec<Session>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, project_id, quest_id, title, provider_id, model, external_session_id, status, pinned, archived, created_at, updated_at, effort, approval_mode, handoff_mode, handoff_cutoff_message_id
             FROM sessions WHERE project_id = ?1 AND archived = 0
             ORDER BY pinned DESC, updated_at DESC",
        )?;
        let rows = stmt.query_map(params![project_id], |r| {
            Ok(Session {
                id: r.get(0)?,
                project_id: r.get(1)?,
                quest_id: r.get(2)?,
                title: r.get(3)?,
                provider_id: r.get(4)?,
                model: r.get(5)?,
                external_session_id: r.get(6)?,
                status: SessionStatus::from_str(&r.get::<_, String>(7)?),
                pinned: r.get::<_, i64>(8)? != 0,
                archived: r.get::<_, i64>(9)? != 0,
                created_at: parse_dt(r.get::<_, String>(10)?),
                updated_at: parse_dt(r.get::<_, String>(11)?),
                effort: r.get(12)?,
                approval_mode: r
                    .get::<_, Option<String>>(13)?
                    .and_then(|m| ApprovalMode::parse(&m)),
                handoff_mode: r
                    .get::<_, Option<String>>(14)?
                    .and_then(|m| HandoffMode::parse(&m)),
                handoff_cutoff_message_id: r.get(15)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn get_session(&self, session_id: &str) -> Result<Option<Session>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, project_id, quest_id, title, provider_id, model, external_session_id, status, pinned, archived, created_at, updated_at, effort, approval_mode, handoff_mode, handoff_cutoff_message_id
             FROM sessions WHERE id = ?1",
            params![session_id],
            |r| {
                Ok(Session {
                    id: r.get(0)?,
                    project_id: r.get(1)?,
                    quest_id: r.get(2)?,
                    title: r.get(3)?,
                    provider_id: r.get(4)?,
                    model: r.get(5)?,
                    external_session_id: r.get(6)?,
                    status: SessionStatus::from_str(&r.get::<_, String>(7)?),
                    pinned: r.get::<_, i64>(8)? != 0,
                    archived: r.get::<_, i64>(9)? != 0,
                    created_at: parse_dt(r.get::<_, String>(10)?),
                    updated_at: parse_dt(r.get::<_, String>(11)?),
                    effort: r.get(12)?,
                    approval_mode: r
                        .get::<_, Option<String>>(13)?
                        .and_then(|m| ApprovalMode::parse(&m)),
                    handoff_mode: r
                        .get::<_, Option<String>>(14)?
                        .and_then(|m| HandoffMode::parse(&m)),
                    handoff_cutoff_message_id: r.get(15)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn set_session_handoff_mode(
        &self,
        session_id: &str,
        mode: Option<HandoffMode>,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sessions SET handoff_mode = ?1, updated_at = ?2 WHERE id = ?3",
            params![
                mode.map(|m| m.as_str()),
                Utc::now().to_rfc3339(),
                session_id
            ],
        )?;
        Ok(())
    }

    pub fn set_session_handoff_cutoff(
        &self,
        session_id: &str,
        cutoff_message_id: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sessions SET handoff_cutoff_message_id = ?1, updated_at = ?2 WHERE id = ?3",
            params![cutoff_message_id, Utc::now().to_rfc3339(), session_id],
        )?;
        Ok(())
    }

    pub fn set_session_approval_mode(
        &self,
        session_id: &str,
        mode: Option<ApprovalMode>,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sessions SET approval_mode = ?1, updated_at = ?2 WHERE id = ?3",
            params![
                mode.map(|m| m.as_str()),
                Utc::now().to_rfc3339(),
                session_id
            ],
        )?;
        Ok(())
    }

    pub fn set_session_effort(&self, session_id: &str, effort: Option<&str>) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sessions SET effort = ?1, updated_at = ?2 WHERE id = ?3",
            params![effort, Utc::now().to_rfc3339(), session_id],
        )?;
        Ok(())
    }

    pub fn update_session_meta(
        &self,
        session_id: &str,
        title: Option<&str>,
        provider_id: Option<&str>,
        model: Option<Option<&str>>,
        external_session_id: Option<Option<&str>>,
        status: Option<SessionStatus>,
    ) -> Result<()> {
        if title.is_none()
            && provider_id.is_none()
            && model.is_none()
            && external_session_id.is_none()
            && status.is_none()
        {
            return Ok(());
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let now = Utc::now().to_rfc3339();
        if let Some(t) = title {
            tx.execute(
                "UPDATE sessions SET title = ?1, updated_at = ?2 WHERE id = ?3",
                params![t, now, session_id],
            )?;
        }
        if let Some(p) = provider_id {
            tx.execute(
                "UPDATE sessions SET provider_id = ?1, updated_at = ?2 WHERE id = ?3",
                params![p, now, session_id],
            )?;
        }
        if let Some(m) = model {
            tx.execute(
                "UPDATE sessions SET model = ?1, updated_at = ?2 WHERE id = ?3",
                params![m, now, session_id],
            )?;
        }
        if let Some(ext) = external_session_id {
            tx.execute(
                "UPDATE sessions SET external_session_id = ?1, updated_at = ?2 WHERE id = ?3",
                params![ext, now, session_id],
            )?;
        }
        if let Some(st) = status {
            tx.execute(
                "UPDATE sessions SET status = ?1, updated_at = ?2 WHERE id = ?3",
                params![st.as_str(), now, session_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_session(&self, session_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM sessions WHERE id = ?1", params![session_id])?;
        Ok(())
    }

    /// Marks sessions left in an active state (e.g. by a crash or quitting
    /// mid-run) as interrupted. No agent process survives an app restart, so
    /// those sessions can never complete on their own. Returns rows changed.
    pub fn reset_active_sessions(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "UPDATE sessions SET status = 'interrupted'
             WHERE status IN ('running', 'waiting_for_approval', 'waiting_for_user_input', 'waiting_for_subagent')",
            [],
        )?;
        Ok(n)
    }

    /// Lists all active (running or waiting) sessions across all projects.
    pub fn list_active_sessions(&self) -> Result<Vec<Session>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, project_id, quest_id, title, provider_id, model, external_session_id, status, pinned, archived, created_at, updated_at, effort, approval_mode, handoff_mode, handoff_cutoff_message_id
             FROM sessions
             WHERE archived = 0
               AND status IN ('running', 'waiting_for_approval', 'waiting_for_user_input', 'waiting_for_subagent')
             ORDER BY updated_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Session {
                id: r.get(0)?,
                project_id: r.get(1)?,
                quest_id: r.get(2)?,
                title: r.get(3)?,
                provider_id: r.get(4)?,
                model: r.get(5)?,
                external_session_id: r.get(6)?,
                status: SessionStatus::from_str(&r.get::<_, String>(7)?),
                pinned: r.get::<_, i64>(8)? != 0,
                archived: r.get::<_, i64>(9)? != 0,
                created_at: parse_dt(r.get::<_, String>(10)?),
                updated_at: parse_dt(r.get::<_, String>(11)?),
                effort: r.get(12)?,
                approval_mode: r
                    .get::<_, Option<String>>(13)?
                    .and_then(|m| ApprovalMode::parse(&m)),
                handoff_mode: r
                    .get::<_, Option<String>>(14)?
                    .and_then(|m| HandoffMode::parse(&m)),
                handoff_cutoff_message_id: r.get(15)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    // ---- ProviderSession persistence ----

    pub fn upsert_provider_session(&self, ps: &ProviderSession) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO provider_sessions
             (id, session_id, provider_id, external_session_id, model, exec_mode, workdir, last_synced_message_id, status, created_at, last_used_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(id) DO UPDATE SET
               external_session_id = excluded.external_session_id,
               model = excluded.model,
               exec_mode = excluded.exec_mode,
               workdir = excluded.workdir,
               last_synced_message_id = excluded.last_synced_message_id,
               status = excluded.status,
               last_used_at = excluded.last_used_at",
            params![
                ps.id,
                ps.session_id,
                ps.provider_id,
                ps.external_session_id,
                ps.model,
                ps.exec_mode,
                crate::paths::simplify_path(&ps.workdir),
                ps.last_synced_message_id,
                ps.status.as_str(),
                ps.created_at.to_rfc3339(),
                ps.last_used_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    /// Finds the most recently used active provider session compatible with the
    /// given provider, execution environment, and working directory.
    /// Legacy backfilled rows (`exec_mode = ''`) match any execution mode until
    /// rebound under an explicit scope.
    pub fn get_active_provider_session(
        &self,
        session_id: &str,
        provider_id: &str,
        exec_mode: &str,
        workdir: &str,
    ) -> Result<Option<ProviderSession>> {
        let conn = self.conn.lock().unwrap();
        let norm_workdir = crate::paths::simplify_path(workdir);
        conn.query_row(
            "SELECT id, session_id, provider_id, external_session_id, model, exec_mode, workdir, last_synced_message_id, status, created_at, last_used_at
             FROM provider_sessions
             WHERE session_id = ?1
               AND provider_id = ?2
               AND (exec_mode = ?3 OR exec_mode = '')
               AND workdir = ?4
               AND status = 'active'
             ORDER BY (exec_mode = ?3) DESC, last_used_at DESC
             LIMIT 1",
            params![session_id, provider_id, exec_mode, norm_workdir],
            row_to_provider_session,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_provider_sessions(&self, session_id: &str) -> Result<Vec<ProviderSession>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, provider_id, external_session_id, model, exec_mode, workdir, last_synced_message_id, status, created_at, last_used_at
             FROM provider_sessions
             WHERE session_id = ?1
             ORDER BY last_used_at DESC",
        )?;
        let rows = stmt.query_map(params![session_id], row_to_provider_session)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn mark_provider_session_synced(
        &self,
        provider_session_id: &str,
        last_synced_message_id: &str,
        model: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        if let Some(m) = model {
            conn.execute(
                "UPDATE provider_sessions
                 SET last_synced_message_id = ?1, model = ?2, last_used_at = ?3
                 WHERE id = ?4",
                params![last_synced_message_id, m, now, provider_session_id],
            )?;
        } else {
            conn.execute(
                "UPDATE provider_sessions
                 SET last_synced_message_id = ?1, last_used_at = ?2
                 WHERE id = ?3",
                params![last_synced_message_id, now, provider_session_id],
            )?;
        }
        Ok(())
    }

    pub fn invalidate_provider_session(&self, provider_session_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE provider_sessions SET status = 'invalidated', last_used_at = ?1 WHERE id = ?2",
            params![Utc::now().to_rfc3339(), provider_session_id],
        )?;
        Ok(())
    }

    /// Invalidates all active native sessions for `(session_id, provider_id)`
    /// across all working directories and execution modes (used on Fresh handoff).
    pub fn invalidate_provider_sessions_for_provider(
        &self,
        session_id: &str,
        provider_id: &str,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE provider_sessions SET status = 'invalidated', last_used_at = ?1
             WHERE session_id = ?2 AND provider_id = ?3 AND status = 'active'",
            params![Utc::now().to_rfc3339(), session_id, provider_id],
        )?;
        Ok(())
    }

    /// Invalidates unscoped legacy backfilled provider sessions (`exec_mode = ''`)
    /// for all sessions in `project_id` when the user explicitly changes execution mode.
    pub fn invalidate_legacy_provider_sessions_for_project(&self, project_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE provider_sessions SET status = 'invalidated', last_used_at = ?1
             WHERE exec_mode = '' AND status = 'active'
               AND session_id IN (SELECT id FROM sessions WHERE project_id = ?2)",
            params![Utc::now().to_rfc3339(), project_id],
        )?;
        Ok(())
    }

    // ---- AgentRun persistence ----

    pub fn insert_agent_run(&self, run: &AgentRun) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO agent_runs
             (id, session_id, provider_session_id, provider_id, model, status, started_at, finished_at, error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                run.id,
                run.session_id,
                run.provider_session_id,
                run.provider_id,
                run.model,
                run.status.as_str(),
                run.started_at.to_rfc3339(),
                run.finished_at.map(|d| d.to_rfc3339()),
                run.error,
            ],
        )?;
        Ok(())
    }

    pub fn finish_agent_run(
        &self,
        run_id: &str,
        status: AgentRunStatus,
        error: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE agent_runs SET status = ?1, finished_at = ?2, error = ?3 WHERE id = ?4",
            params![status.as_str(), Utc::now().to_rfc3339(), error, run_id],
        )?;
        Ok(())
    }

    pub fn set_agent_run_provider_session(
        &self,
        run_id: &str,
        provider_session_id: &str,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE agent_runs SET provider_session_id = ?1 WHERE id = ?2",
            params![provider_session_id, run_id],
        )?;
        Ok(())
    }

    pub fn list_agent_runs(&self, session_id: &str) -> Result<Vec<AgentRun>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, provider_session_id, provider_id, model, status, started_at, finished_at, error
             FROM agent_runs
             WHERE session_id = ?1
             ORDER BY started_at DESC",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            Ok(AgentRun {
                id: r.get(0)?,
                session_id: r.get(1)?,
                provider_session_id: r.get(2)?,
                provider_id: r.get(3)?,
                model: r.get(4)?,
                status: AgentRunStatus::from_str(&r.get::<_, String>(5)?),
                started_at: parse_dt(r.get::<_, String>(6)?),
                finished_at: r.get::<_, Option<String>>(7)?.map(parse_dt),
                error: r.get(8)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    // ---- ContextCheckpoint persistence ----

    pub fn insert_context_checkpoint(&self, cp: &ContextCheckpoint) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let summary_json = serde_json::to_string(&cp.summary)?;
        conn.execute(
            "INSERT INTO context_checkpoints
             (id, session_id, summary_json, covered_until_message_id, token_estimate, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                cp.id,
                cp.session_id,
                summary_json,
                cp.covered_until_message_id,
                cp.token_estimate as i64,
                cp.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn get_latest_context_checkpoint(
        &self,
        session_id: &str,
    ) -> Result<Option<ContextCheckpoint>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, session_id, summary_json, covered_until_message_id, token_estimate, created_at
             FROM context_checkpoints
             WHERE session_id = ?1
             ORDER BY created_at DESC
             LIMIT 1",
            params![session_id],
            |r| {
                let json_str: String = r.get(2)?;
                let summary: StructuredContext =
                    serde_json::from_str(&json_str).unwrap_or_default();
                Ok(ContextCheckpoint {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    summary,
                    covered_until_message_id: r.get(3)?,
                    token_estimate: r.get::<_, i64>(4)?.max(0) as usize,
                    created_at: parse_dt(r.get::<_, String>(5)?),
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    // ---- SessionWorkdir persistence ----

    pub fn upsert_session_workdir(&self, sw: &SessionWorkdir) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO session_workdirs
             (session_id, mode, path, base_branch, branch_name, is_worktree, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(session_id) DO UPDATE SET
               mode = excluded.mode,
               path = excluded.path,
               base_branch = excluded.base_branch,
               branch_name = excluded.branch_name,
               is_worktree = excluded.is_worktree",
            params![
                sw.session_id,
                sw.mode.as_str(),
                crate::paths::simplify_path(&sw.path),
                sw.base_branch,
                sw.branch_name,
                sw.is_worktree as i64,
                sw.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn get_session_workdir(&self, session_id: &str) -> Result<Option<SessionWorkdir>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT session_id, mode, path, base_branch, branch_name, is_worktree, created_at
             FROM session_workdirs
             WHERE session_id = ?1",
            params![session_id],
            |r| {
                Ok(SessionWorkdir {
                    session_id: r.get(0)?,
                    mode: WorkdirMode::parse(&r.get::<_, String>(1)?).unwrap_or_default(),
                    path: crate::paths::simplify_path(&r.get::<_, String>(2)?),
                    base_branch: r.get(3)?,
                    branch_name: r.get(4)?,
                    is_worktree: r.get::<_, i64>(5)? != 0,
                    created_at: parse_dt(r.get::<_, String>(6)?),
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_session_workdirs_for_project(
        &self,
        project_id: &str,
    ) -> Result<Vec<SessionWorkdir>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare_cached(
            "SELECT w.session_id, w.mode, w.path, w.base_branch, w.branch_name, w.is_worktree, w.created_at
             FROM session_workdirs w
             JOIN sessions s ON s.id = w.session_id
             WHERE s.project_id = ?1",
        )?;
        let rows = stmt.query_map(params![project_id], |r| {
            Ok(SessionWorkdir {
                session_id: r.get(0)?,
                mode: WorkdirMode::parse(&r.get::<_, String>(1)?).unwrap_or_default(),
                path: crate::paths::simplify_path(&r.get::<_, String>(2)?),
                base_branch: r.get(3)?,
                branch_name: r.get(4)?,
                is_worktree: r.get::<_, i64>(5)? != 0,
                created_at: parse_dt(r.get::<_, String>(6)?),
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn delete_session_workdir(&self, session_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM session_workdirs WHERE session_id = ?1",
            params![session_id],
        )?;
        Ok(())
    }

    /// Returns all session IDs currently bound to the given working directory path.
    pub fn list_sessions_using_workdir(&self, path: &str) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let norm = crate::paths::simplify_path(path);
        let mut stmt = conn.prepare("SELECT session_id FROM session_workdirs WHERE path = ?1")?;
        let rows = stmt.query_map(params![norm], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn delete_quest(&self, quest_id: &str) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let active_runs: i64 = tx.query_row(
            "SELECT COUNT(*) FROM quest_runs WHERE quest_id = ?1 AND status IN ('running', 'pausing')",
            params![quest_id],
            |r| r.get(0),
        )?;
        let active_tasks: i64 = tx.query_row(
            "SELECT COUNT(*) FROM quest_tasks WHERE quest_id = ?1 AND active_attempt_id IS NOT NULL",
            params![quest_id],
            |r| r.get(0),
        )?;
        if active_runs > 0 || active_tasks > 0 {
            anyhow::bail!(
                "Cannot delete Quest while Party Execution is active; pause and stop all running tasks first"
            );
        }
        tx.execute("DELETE FROM quests WHERE id = ?1", params![quest_id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn append_message(&self, msg: &Message) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tools_json = serde_json::to_string(&msg.tool_calls)?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO messages (id, session_id, role, content, thinking, tool_calls_json, provider_id, model, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                msg.id,
                msg.session_id,
                msg.role.as_str(),
                msg.content,
                msg.thinking,
                tools_json,
                msg.provider_id,
                msg.model,
                msg.created_at.to_rfc3339(),
            ],
        )?;
        tx.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![Utc::now().to_rfc3339(), msg.session_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn list_messages(&self, session_id: &str) -> Result<Vec<Message>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, role, content, thinking, tool_calls_json, provider_id, model, created_at
             FROM messages WHERE session_id = ?1 ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            let tools_str: String = r.get(5)?;
            let tool_calls: Vec<ToolCallRecord> =
                serde_json::from_str(&tools_str).unwrap_or_default();
            Ok(Message {
                id: r.get(0)?,
                session_id: r.get(1)?,
                role: MessageRole::from_str(&r.get::<_, String>(2)?),
                content: r.get(3)?,
                thinking: r.get(4)?,
                tool_calls,
                provider_id: r.get(6)?,
                model: r.get(7)?,
                created_at: parse_dt(r.get::<_, String>(8)?),
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    // ---- Skills persistence ----

    pub fn insert_skill(&self, skill: &Skill) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO skills (
                id, name, description, scope, project_id, path,
                source_type, source_uri, source_ref, source_revision,
                enabled, content_hash, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                skill.id,
                skill.name,
                skill.description,
                skill.scope.as_str(),
                skill.project_id,
                skill.path,
                skill.source_type.as_str(),
                skill.source_uri,
                skill.source_ref,
                skill.source_revision,
                skill.enabled as i64,
                skill.content_hash,
                skill.created_at.to_rfc3339(),
                skill.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn update_skill(&self, skill: &Skill) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE skills SET
                name = ?2,
                description = ?3,
                scope = ?4,
                project_id = ?5,
                path = ?6,
                source_type = ?7,
                source_uri = ?8,
                source_ref = ?9,
                source_revision = ?10,
                enabled = ?11,
                content_hash = ?12,
                updated_at = ?13
             WHERE id = ?1",
            params![
                skill.id,
                skill.name,
                skill.description,
                skill.scope.as_str(),
                skill.project_id,
                skill.path,
                skill.source_type.as_str(),
                skill.source_uri,
                skill.source_ref,
                skill.source_revision,
                skill.enabled as i64,
                skill.content_hash,
                skill.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn delete_skill(&self, skill_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM skills WHERE id = ?1", params![skill_id])?;
        Ok(())
    }

    pub fn get_skill(&self, skill_id: &str) -> Result<Option<Skill>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, name, description, scope, project_id, path,
                    source_type, source_uri, source_ref, source_revision,
                    enabled, content_hash, created_at, updated_at
             FROM skills WHERE id = ?1",
            params![skill_id],
            row_to_skill,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_skills(&self) -> Result<Vec<Skill>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, description, scope, project_id, path,
                    source_type, source_uri, source_ref, source_revision,
                    enabled, content_hash, created_at, updated_at
             FROM skills
             ORDER BY scope ASC, name ASC",
        )?;
        let rows = stmt.query_map([], row_to_skill)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn upsert_skill_assignment(&self, assignment: &SkillAssignment) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO skill_assignments (skill_id, project_id, enabled)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(skill_id, project_id) DO UPDATE SET enabled = excluded.enabled",
            params![
                assignment.skill_id,
                assignment.project_id,
                assignment.enabled as i64,
            ],
        )?;
        Ok(())
    }

    pub fn delete_skill_assignment(&self, skill_id: &str, project_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM skill_assignments WHERE skill_id = ?1 AND project_id = ?2",
            params![skill_id, project_id],
        )?;
        Ok(())
    }

    pub fn list_skill_assignments(&self, project_id: &str) -> Result<Vec<SkillAssignment>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT skill_id, project_id, enabled
             FROM skill_assignments WHERE project_id = ?1",
        )?;
        let rows = stmt.query_map(params![project_id], |r| {
            Ok(SkillAssignment {
                skill_id: r.get(0)?,
                project_id: r.get(1)?,
                enabled: r.get::<_, i64>(2)? != 0,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn list_all_skill_assignments(&self) -> Result<Vec<SkillAssignment>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt =
            conn.prepare("SELECT skill_id, project_id, enabled FROM skill_assignments")?;
        let rows = stmt.query_map([], |r| {
            Ok(SkillAssignment {
                skill_id: r.get(0)?,
                project_id: r.get(1)?,
                enabled: r.get::<_, i64>(2)? != 0,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn upsert_skill_deployment(&self, dep: &SkillDeployment) -> Result<()> {
        self.upsert_skill_deployments_batch(std::slice::from_ref(dep))
    }

    pub fn upsert_skill_deployments_batch(&self, deps: &[SkillDeployment]) -> Result<()> {
        if deps.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO skill_deployments (
                    skill_id, provider_id, project_id, execution_target,
                    deployment_path, deployment_method, deployed_hash,
                    status, last_error, last_synced_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(skill_id, provider_id, project_id, execution_target) DO UPDATE SET
                    deployment_path = excluded.deployment_path,
                    deployment_method = excluded.deployment_method,
                    deployed_hash = excluded.deployed_hash,
                    status = excluded.status,
                    last_error = excluded.last_error,
                    last_synced_at = excluded.last_synced_at",
            )?;
            for dep in deps {
                stmt.execute(params![
                    dep.skill_id,
                    dep.provider_id,
                    dep.project_id,
                    dep.execution_target,
                    dep.deployment_path,
                    dep.deployment_method.as_str(),
                    dep.deployed_hash,
                    dep.status.as_str(),
                    dep.last_error,
                    dep.last_synced_at.map(|d| d.to_rfc3339()),
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_skill_deployments(&self, skill_id: Option<&str>) -> Result<Vec<SkillDeployment>> {
        let conn = self.conn.lock().unwrap();
        let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<SkillDeployment> {
            Ok(SkillDeployment {
                skill_id: r.get(0)?,
                provider_id: r.get(1)?,
                project_id: r.get(2)?,
                execution_target: r.get(3)?,
                deployment_path: r.get(4)?,
                deployment_method: SkillDeploymentMethod::from_str(&r.get::<_, String>(5)?),
                deployed_hash: r.get(6)?,
                status: SkillDeploymentStatus::from_str(&r.get::<_, String>(7)?),
                last_error: r.get(8)?,
                last_synced_at: r.get::<_, Option<String>>(9)?.map(parse_dt),
            })
        };
        if let Some(sid) = skill_id {
            let mut stmt = conn.prepare(
                "SELECT skill_id, provider_id, project_id, execution_target,
                        deployment_path, deployment_method, deployed_hash,
                        status, last_error, last_synced_at
                 FROM skill_deployments WHERE skill_id = ?1
                 ORDER BY provider_id ASC, execution_target ASC",
            )?;
            let rows = stmt.query_map(params![sid], map_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        } else {
            let mut stmt = conn.prepare(
                "SELECT skill_id, provider_id, project_id, execution_target,
                        deployment_path, deployment_method, deployed_hash,
                        status, last_error, last_synced_at
                 FROM skill_deployments
                 ORDER BY provider_id ASC, execution_target ASC",
            )?;
            let rows = stmt.query_map([], map_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        }
    }

    pub fn delete_skill_deployments_for_provider(
        &self,
        provider_id: &str,
        project_id: &str,
        execution_target: &str,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM skill_deployments WHERE provider_id = ?1 AND project_id = ?2 AND execution_target = ?3",
            params![provider_id, project_id, execution_target],
        )?;
        Ok(())
    }

    // ---- MCP servers, assignments, tool rules, profiles & logs ----

    pub fn upsert_mcp_server(&self, server: &McpServerConfig) -> Result<()> {
        self.upsert_mcp_server_and_clear_rules(server, false, None, None, None)
    }

    /// Atomically upserts `server`, optionally verifies `expected_prev_credential_ref`
    /// on existing rows (optimistic concurrency guard), optionally clears all
    /// per-tool rules for `server.id`, promotes `staged_credential_ref` (failing
    /// if cleanup has already transitioned it to `'deleting'`), and optionally
    /// records a superseded OS credential key for persistent cleanup retry
    /// within a single SQLite transaction.
    pub fn upsert_mcp_server_and_clear_rules(
        &self,
        server: &McpServerConfig,
        clear_tool_rules: bool,
        expected_prev_credential_ref: Option<Option<&str>>,
        staged_credential_ref: Option<&str>,
        superseded_credential_ref: Option<&str>,
    ) -> Result<()> {
        server.validate()?;
        let args_json = serde_json::to_string(&server.args)?;
        let env_json = serde_json::to_string(&server.env)?;
        let headers_json = serde_json::to_string(&server.headers)?;
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        if let Some(expected) = expected_prev_credential_ref {
            let current: Option<Option<String>> = tx
                .query_row(
                    "SELECT credential_ref FROM mcp_servers WHERE id = ?1",
                    params![server.id],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()?;
            if current.as_ref().and_then(|c| c.as_deref()) != expected {
                return Err(anyhow::anyhow!(
                    "MCP server credentials were modified concurrently; please reload and retry"
                ));
            }
        }
        tx.execute(
            "INSERT INTO mcp_servers (
                id, name, description, transport, command, args_json, env_json,
                url, headers_json, auth_type, auth_header, credential_ref,
                exec_mode, scope, scope_id, timeout_secs, enabled,
                default_permission, read_only_allowed, created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11, ?12,
                ?13, ?14, ?15, ?16, ?17,
                ?18, ?19, ?20, ?21
             )
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                description = excluded.description,
                transport = excluded.transport,
                command = excluded.command,
                args_json = excluded.args_json,
                env_json = excluded.env_json,
                url = excluded.url,
                headers_json = excluded.headers_json,
                auth_type = excluded.auth_type,
                auth_header = excluded.auth_header,
                credential_ref = excluded.credential_ref,
                exec_mode = excluded.exec_mode,
                scope = excluded.scope,
                scope_id = excluded.scope_id,
                timeout_secs = excluded.timeout_secs,
                enabled = excluded.enabled,
                default_permission = excluded.default_permission,
                read_only_allowed = excluded.read_only_allowed,
                updated_at = excluded.updated_at",
            params![
                server.id,
                server.name.trim(),
                server.description,
                server.transport.as_str(),
                server.command,
                args_json,
                env_json,
                server.url,
                headers_json,
                server.auth_type.as_str(),
                server.auth_header,
                server.credential_ref,
                server.exec_mode.encode(),
                server.scope.as_str(),
                server.scope_id,
                server.timeout_secs as i64,
                server.enabled as i64,
                server.default_permission.as_str(),
                server.read_only_allowed as i64,
                server.created_at.to_rfc3339(),
                server.updated_at.to_rfc3339(),
            ],
        )?;
        if clear_tool_rules {
            tx.execute(
                "DELETE FROM mcp_tool_rules WHERE server_id = ?1",
                params![server.id],
            )?;
        }
        // Promote the newly staged credential_ref out of the pending-delete
        // outbox atomically with the server commit. If cleanup already
        // transitioned it to `'deleting'`, abort the commit so we never point
        // SQLite at a partially or fully deleted credential.
        if let Some(staged_ref) = staged_credential_ref {
            let promoted = tx.execute(
                "DELETE FROM mcp_pending_secret_deletes
                 WHERE credential_ref = ?1 AND state = 'staging'",
                params![staged_ref],
            )?;
            if promoted == 0 {
                return Err(anyhow::anyhow!(
                    "Staged MCP credential was claimed by background cleanup before commit; please retry saving"
                ));
            }
        }
        if let Some(old_ref) = superseded_credential_ref {
            let now = Utc::now().to_rfc3339();
            tx.execute(
                "INSERT INTO mcp_pending_secret_deletes (credential_ref, created_at, ready_at, state)
                 VALUES (?1, ?2, ?2, 'deleting')
                 ON CONFLICT(credential_ref) DO UPDATE SET ready_at = excluded.ready_at, state = 'deleting'",
                params![old_ref, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Atomically applies a batch of MCP server upserts, optional tool-rule
    /// clears, optional positive-assignment clears, optional optimistic
    /// concurrency checks on existing `credential_ref` values, staged
    /// credential promotions, and superseded credential cleanup records in a
    /// single SQLite transaction.
    pub fn apply_mcp_server_batch(
        &self,
        ops: &[(McpServerConfig, bool, bool, Option<Option<String>>)],
        staged_credential_refs: &[String],
        superseded_credential_refs: &[String],
    ) -> Result<()> {
        for (server, _, _, _) in ops {
            server.validate()?;
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        for (server, clear_tool_rules, clear_enabled_assignments, expected_prev_cred) in ops {
            if let Some(expected) = expected_prev_cred.as_ref() {
                let current: Option<Option<String>> = tx
                    .query_row(
                        "SELECT credential_ref FROM mcp_servers WHERE id = ?1",
                        params![server.id],
                        |row| row.get::<_, Option<String>>(0),
                    )
                    .optional()?;
                if current.as_ref().and_then(|c| c.as_deref()) != expected.as_deref() {
                    return Err(anyhow::anyhow!(
                        "MCP server '{}' credentials were modified concurrently; please retry importing",
                        server.name
                    ));
                }
            }
            let args_json = serde_json::to_string(&server.args)?;
            let env_json = serde_json::to_string(&server.env)?;
            let headers_json = serde_json::to_string(&server.headers)?;
            tx.execute(
                "INSERT INTO mcp_servers (
                    id, name, description, transport, command, args_json, env_json,
                    url, headers_json, auth_type, auth_header, credential_ref,
                    exec_mode, scope, scope_id, timeout_secs, enabled,
                    default_permission, read_only_allowed, created_at, updated_at
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                    ?8, ?9, ?10, ?11, ?12,
                    ?13, ?14, ?15, ?16, ?17,
                    ?18, ?19, ?20, ?21
                 )
                 ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    description = excluded.description,
                    transport = excluded.transport,
                    command = excluded.command,
                    args_json = excluded.args_json,
                    env_json = excluded.env_json,
                    url = excluded.url,
                    headers_json = excluded.headers_json,
                    auth_type = excluded.auth_type,
                    auth_header = excluded.auth_header,
                    credential_ref = excluded.credential_ref,
                    exec_mode = excluded.exec_mode,
                    scope = excluded.scope,
                    scope_id = excluded.scope_id,
                    timeout_secs = excluded.timeout_secs,
                    enabled = excluded.enabled,
                    default_permission = excluded.default_permission,
                    read_only_allowed = excluded.read_only_allowed,
                    updated_at = excluded.updated_at",
                params![
                    server.id,
                    server.name.trim(),
                    server.description,
                    server.transport.as_str(),
                    server.command,
                    args_json,
                    env_json,
                    server.url,
                    headers_json,
                    server.auth_type.as_str(),
                    server.auth_header,
                    server.credential_ref,
                    server.exec_mode.encode(),
                    server.scope.as_str(),
                    server.scope_id,
                    server.timeout_secs as i64,
                    server.enabled as i64,
                    server.default_permission.as_str(),
                    server.read_only_allowed as i64,
                    server.created_at.to_rfc3339(),
                    server.updated_at.to_rfc3339(),
                ],
            )?;
            if *clear_tool_rules {
                tx.execute(
                    "DELETE FROM mcp_tool_rules WHERE server_id = ?1",
                    params![server.id],
                )?;
            }
            if *clear_enabled_assignments {
                tx.execute(
                    "UPDATE mcp_server_assignments SET enabled = NULL WHERE server_id = ?1 AND enabled = 1",
                    params![server.id],
                )?;
                tx.execute(
                    "DELETE FROM mcp_server_assignments WHERE server_id = ?1 AND enabled IS NULL AND permission_override IS NULL",
                    params![server.id],
                )?;
            }
        }
        for staged_ref in staged_credential_refs {
            let promoted = tx.execute(
                "DELETE FROM mcp_pending_secret_deletes
                 WHERE credential_ref = ?1 AND state = 'staging'",
                params![staged_ref],
            )?;
            if promoted == 0 {
                return Err(anyhow::anyhow!(
                    "Staged MCP credential was claimed by background cleanup before commit; please retry importing"
                ));
            }
        }
        let now = Utc::now().to_rfc3339();
        for old_ref in superseded_credential_refs {
            tx.execute(
                "INSERT INTO mcp_pending_secret_deletes (credential_ref, created_at, ready_at, state)
                 VALUES (?1, ?2, ?2, 'deleting')
                 ON CONFLICT(credential_ref) DO UPDATE SET ready_at = excluded.ready_at, state = 'deleting'",
                params![old_ref, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Reads MCP servers, assignments, and tool rules from a single consistent
    /// SQLite transaction snapshot.
    pub fn snapshot_mcp_policy_inputs(
        &self,
    ) -> Result<(
        Vec<McpServerConfig>,
        Vec<McpServerAssignment>,
        Vec<McpToolRule>,
    )> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let servers = {
            let mut stmt = tx.prepare(
                "SELECT id, name, description, transport, command, args_json, env_json,
                        url, headers_json, auth_type, auth_header, credential_ref,
                        exec_mode, scope, scope_id, timeout_secs, enabled,
                        default_permission, read_only_allowed, created_at, updated_at
                 FROM mcp_servers ORDER BY name ASC",
            )?;
            let rows = stmt.query_map([], row_to_mcp_server)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let assignments = {
            let mut stmt = tx.prepare(
                "SELECT server_id, scope, scope_id, enabled, permission_override
                 FROM mcp_server_assignments",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(McpServerAssignment {
                    server_id: r.get(0)?,
                    scope: McpScope::from_str(&r.get::<_, String>(1)?),
                    scope_id: r.get(2)?,
                    enabled: r.get::<_, Option<i64>>(3)?.map(|v| v != 0),
                    permission_override: r
                        .get::<_, Option<String>>(4)?
                        .map(|s| McpPermissionMode::from_str(&s)),
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let rules = {
            let mut stmt = tx.prepare(
                "SELECT server_id, tool_name, permission, read_only_safe
                 FROM mcp_tool_rules ORDER BY server_id ASC, tool_name ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(McpToolRule {
                    server_id: r.get(0)?,
                    tool_name: r.get(1)?,
                    permission: McpPermissionMode::from_str(&r.get::<_, String>(2)?),
                    read_only_safe: r.get::<_, i64>(3)? != 0,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        tx.commit()?;
        Ok((servers, assignments, rules))
    }

    pub fn get_mcp_server(&self, id: &str) -> Result<Option<McpServerConfig>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, name, description, transport, command, args_json, env_json,
                    url, headers_json, auth_type, auth_header, credential_ref,
                    exec_mode, scope, scope_id, timeout_secs, enabled,
                    default_permission, read_only_allowed, created_at, updated_at
             FROM mcp_servers WHERE id = ?1",
            params![id],
            row_to_mcp_server,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn get_mcp_server_by_name(&self, name: &str) -> Result<Option<McpServerConfig>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, name, description, transport, command, args_json, env_json,
                    url, headers_json, auth_type, auth_header, credential_ref,
                    exec_mode, scope, scope_id, timeout_secs, enabled,
                    default_permission, read_only_allowed, created_at, updated_at
             FROM mcp_servers WHERE name = ?1",
            params![name.trim()],
            row_to_mcp_server,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_mcp_servers(&self) -> Result<Vec<McpServerConfig>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, description, transport, command, args_json, env_json,
                    url, headers_json, auth_type, auth_header, credential_ref,
                    exec_mode, scope, scope_id, timeout_secs, enabled,
                    default_permission, read_only_allowed, created_at, updated_at
             FROM mcp_servers ORDER BY name ASC",
        )?;
        let rows = stmt.query_map([], row_to_mcp_server)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn delete_mcp_server(&self, id: &str) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let cred_ref: Option<String> = tx
            .query_row(
                "SELECT credential_ref FROM mcp_servers WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        tx.execute("DELETE FROM mcp_servers WHERE id = ?1", params![id])?;
        if let Some(old_ref) = cred_ref {
            let now = Utc::now().to_rfc3339();
            tx.execute(
                "INSERT INTO mcp_pending_secret_deletes (credential_ref, created_at, ready_at, state)
                 VALUES (?1, ?2, ?2, 'deleting')
                 ON CONFLICT(credential_ref) DO UPDATE SET ready_at = excluded.ready_at, state = 'deleting'",
                params![old_ref, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Records a staged credential key in the cleanup outbox with a future
    /// lease (`lease_secs`) so another app instance sharing the DB will not
    /// delete it while staging is still in progress. On commit the row is
    /// removed atomically; on failure the caller marks it ready immediately.
    pub fn add_staged_mcp_secret_delete(
        &self,
        credential_ref: &str,
        lease_secs: i64,
    ) -> Result<()> {
        let now = Utc::now();
        let ready_at = now + chrono::Duration::seconds(lease_secs.max(0));
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO mcp_pending_secret_deletes (credential_ref, created_at, ready_at, state)
             VALUES (?1, ?2, ?3, 'staging')
             ON CONFLICT(credential_ref) DO UPDATE SET ready_at = excluded.ready_at, state = 'staging'",
            params![credential_ref, now.to_rfc3339(), ready_at.to_rfc3339()],
        )?;
        Ok(())
    }

    /// Marks a previously staged credential key as immediately eligible for
    /// cleanup (e.g. after staging or DB commit failed) and transitions it to
    /// `'deleting'` so it can never be promoted.
    pub fn mark_pending_mcp_secret_delete_ready(&self, credential_ref: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE mcp_pending_secret_deletes
             SET ready_at = ?2, state = 'deleting'
             WHERE credential_ref = ?1",
            params![credential_ref, now],
        )?;
        Ok(())
    }

    pub fn list_pending_mcp_secret_deletes(&self) -> Result<Vec<String>> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT credential_ref FROM mcp_pending_secret_deletes
             WHERE ready_at <= ?1
             ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![now], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Atomically transitions a ready outbox entry to `'deleting'` and leases
    /// it for `lease_secs` so concurrent drains do not duplicate work, a
    /// concurrent writer cannot promote it, and a crashed deleter is
    /// automatically recovered once the lease expires.
    pub fn claim_pending_mcp_secret_delete(
        &self,
        credential_ref: &str,
        lease_secs: i64,
    ) -> Result<bool> {
        let now = Utc::now();
        let next_ready = now + chrono::Duration::seconds(lease_secs.max(1));
        let conn = self.conn.lock().unwrap();
        let updated = conn.execute(
            "UPDATE mcp_pending_secret_deletes
             SET state = 'deleting', ready_at = ?3
             WHERE credential_ref = ?1 AND ready_at <= ?2",
            params![credential_ref, now.to_rfc3339(), next_ready.to_rfc3339()],
        )?;
        Ok(updated == 1)
    }

    /// Makes a `'deleting'` entry immediately retryable if OS keyring deletion
    /// failed, while keeping `state = 'deleting'` so it remains ineligible for
    /// promotion.
    pub fn release_pending_mcp_secret_delete(&self, credential_ref: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE mcp_pending_secret_deletes
             SET ready_at = ?2, state = 'deleting'
             WHERE credential_ref = ?1",
            params![credential_ref, now],
        )?;
        Ok(())
    }

    /// Returns the earliest `ready_at` timestamp among pending deletions that
    /// are not yet ready, if any.
    pub fn next_pending_mcp_secret_delete_ready_at(&self) -> Result<Option<DateTime<Utc>>> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let raw: Option<String> = conn
            .query_row(
                "SELECT MIN(ready_at) FROM mcp_pending_secret_deletes
                 WHERE ready_at > ?1",
                params![now],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        Ok(raw.and_then(|s| {
            DateTime::parse_from_rfc3339(&s)
                .ok()
                .map(|dt| dt.with_timezone(&Utc))
        }))
    }

    pub fn remove_pending_mcp_secret_delete(&self, credential_ref: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM mcp_pending_secret_deletes WHERE credential_ref = ?1",
            params![credential_ref],
        )?;
        Ok(())
    }

    pub fn set_mcp_server_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE mcp_servers SET enabled = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, enabled as i64, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn upsert_mcp_assignment(&self, assignment: &McpServerAssignment) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO mcp_server_assignments (server_id, scope, scope_id, enabled, permission_override)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(server_id, scope, scope_id) DO UPDATE SET
                enabled = excluded.enabled,
                permission_override = excluded.permission_override",
            params![
                assignment.server_id,
                assignment.scope.as_str(),
                assignment.scope_id,
                assignment.enabled.map(|b| b as i64),
                assignment.permission_override.map(|p| p.as_str()),
            ],
        )?;
        Ok(())
    }

    pub fn delete_mcp_assignment(
        &self,
        server_id: &str,
        scope: McpScope,
        scope_id: &str,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM mcp_server_assignments WHERE server_id = ?1 AND scope = ?2 AND scope_id = ?3",
            params![server_id, scope.as_str(), scope_id],
        )?;
        Ok(())
    }

    /// Clears any positive `enabled = 1` scope overrides for `server_id` while
    /// preserving explicit `enabled = 0` disables and `permission_override`s.
    pub fn clear_enabled_mcp_assignments_for_server(&self, server_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE mcp_server_assignments SET enabled = NULL WHERE server_id = ?1 AND enabled = 1",
            params![server_id],
        )?;
        conn.execute(
            "DELETE FROM mcp_server_assignments WHERE server_id = ?1 AND enabled IS NULL AND permission_override IS NULL",
            params![server_id],
        )?;
        Ok(())
    }

    pub fn list_mcp_assignments(&self) -> Result<Vec<McpServerAssignment>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT server_id, scope, scope_id, enabled, permission_override
             FROM mcp_server_assignments",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(McpServerAssignment {
                server_id: r.get(0)?,
                scope: McpScope::from_str(&r.get::<_, String>(1)?),
                scope_id: r.get(2)?,
                enabled: r.get::<_, Option<i64>>(3)?.map(|v| v != 0),
                permission_override: r
                    .get::<_, Option<String>>(4)?
                    .map(|s| McpPermissionMode::from_str(&s)),
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn upsert_mcp_tool_rule(&self, rule: &McpToolRule) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO mcp_tool_rules (server_id, tool_name, permission, read_only_safe)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(server_id, tool_name) DO UPDATE SET
                permission = excluded.permission,
                read_only_safe = excluded.read_only_safe",
            params![
                rule.server_id,
                rule.tool_name,
                rule.permission.as_str(),
                rule.read_only_safe as i64,
            ],
        )?;
        Ok(())
    }

    pub fn delete_mcp_tool_rule(&self, server_id: &str, tool_name: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM mcp_tool_rules WHERE server_id = ?1 AND tool_name = ?2",
            params![server_id, tool_name],
        )?;
        Ok(())
    }

    pub fn delete_mcp_tool_rules_for_server(&self, server_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM mcp_tool_rules WHERE server_id = ?1",
            params![server_id],
        )?;
        Ok(())
    }

    pub fn list_mcp_tool_rules(&self, server_id: Option<&str>) -> Result<Vec<McpToolRule>> {
        let conn = self.conn.lock().unwrap();
        let mut out = Vec::new();
        if let Some(sid) = server_id {
            let mut stmt = conn.prepare(
                "SELECT server_id, tool_name, permission, read_only_safe
                 FROM mcp_tool_rules WHERE server_id = ?1 ORDER BY tool_name ASC",
            )?;
            let rows = stmt.query_map(params![sid], |r| {
                Ok(McpToolRule {
                    server_id: r.get(0)?,
                    tool_name: r.get(1)?,
                    permission: McpPermissionMode::from_str(&r.get::<_, String>(2)?),
                    read_only_safe: r.get::<_, i64>(3)? != 0,
                })
            })?;
            for row in rows {
                out.push(row?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT server_id, tool_name, permission, read_only_safe
                 FROM mcp_tool_rules ORDER BY server_id ASC, tool_name ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(McpToolRule {
                    server_id: r.get(0)?,
                    tool_name: r.get(1)?,
                    permission: McpPermissionMode::from_str(&r.get::<_, String>(2)?),
                    read_only_safe: r.get::<_, i64>(3)? != 0,
                })
            })?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    pub fn insert_mcp_profile(&self, profile: &McpProfile) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO mcp_profiles
                (id, project_id, session_id, workdir, read_only, policy_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                profile.id,
                profile.project_id,
                profile.session_id,
                profile.workdir,
                profile.read_only as i64,
                profile.policy_json,
                profile.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn get_mcp_profile(&self, id: &str) -> Result<Option<McpProfile>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, project_id, session_id, workdir, read_only, policy_json, created_at
             FROM mcp_profiles WHERE id = ?1",
            params![id],
            |r| {
                Ok(McpProfile {
                    id: r.get(0)?,
                    project_id: r.get(1)?,
                    session_id: r.get(2)?,
                    workdir: r.get(3)?,
                    read_only: r.get::<_, i64>(4)? != 0,
                    policy_json: r.get(5)?,
                    created_at: parse_dt(r.get::<_, String>(6)?),
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn delete_mcp_profile(&self, id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM mcp_profiles WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn prune_old_mcp_profiles(&self, keep_latest: usize) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM mcp_profiles WHERE id NOT IN (
                SELECT id FROM mcp_profiles ORDER BY created_at DESC LIMIT ?1
             )",
            params![keep_latest as i64],
        )?;
        Ok(())
    }

    pub fn insert_mcp_call_log(&self, log: &McpCallLog) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO mcp_call_logs
                (id, session_id, server_id, server_name, tool_name, status, duration_ms, error, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                log.id,
                log.session_id,
                log.server_id,
                log.server_name,
                log.tool_name,
                log.status,
                log.duration_ms,
                log.error,
                log.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn list_mcp_call_logs(
        &self,
        server_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<McpCallLog>> {
        let conn = self.conn.lock().unwrap();
        let mut out = Vec::new();
        if let Some(sid) = server_id {
            let mut stmt = conn.prepare(
                "SELECT id, session_id, server_id, server_name, tool_name, status, duration_ms, error, created_at
                 FROM mcp_call_logs WHERE server_id = ?1 ORDER BY created_at DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![sid, limit as i64], row_to_mcp_call_log)?;
            for row in rows {
                out.push(row?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, session_id, server_id, server_name, tool_name, status, duration_ms, error, created_at
                 FROM mcp_call_logs ORDER BY created_at DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], row_to_mcp_call_log)?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }
}

fn row_to_mcp_server(r: &rusqlite::Row<'_>) -> rusqlite::Result<McpServerConfig> {
    let args_json: String = r.get(5)?;
    let env_json: String = r.get(6)?;
    let headers_json: String = r.get(8)?;
    Ok(McpServerConfig {
        id: r.get(0)?,
        name: r.get(1)?,
        description: r.get(2)?,
        transport: McpTransportKind::from_str(&r.get::<_, String>(3)?),
        command: r.get(4)?,
        args: serde_json::from_str(&args_json).unwrap_or_default(),
        env: serde_json::from_str(&env_json).unwrap_or_default(),
        url: r.get(7)?,
        headers: serde_json::from_str(&headers_json).unwrap_or_default(),
        auth_type: McpAuthType::from_str(&r.get::<_, String>(9)?),
        auth_header: r.get(10)?,
        credential_ref: r.get(11)?,
        exec_mode: McpExecMode::decode(&r.get::<_, String>(12)?),
        scope: McpScope::from_str(&r.get::<_, String>(13)?),
        scope_id: r.get(14)?,
        timeout_secs: r.get::<_, i64>(15)?.max(1) as u64,
        enabled: r.get::<_, i64>(16)? != 0,
        default_permission: McpPermissionMode::from_str(&r.get::<_, String>(17)?),
        read_only_allowed: r.get::<_, i64>(18)? != 0,
        created_at: parse_dt(r.get::<_, String>(19)?),
        updated_at: parse_dt(r.get::<_, String>(20)?),
    })
}

fn row_to_mcp_call_log(r: &rusqlite::Row<'_>) -> rusqlite::Result<McpCallLog> {
    Ok(McpCallLog {
        id: r.get(0)?,
        session_id: r.get(1)?,
        server_id: r.get(2)?,
        server_name: r.get(3)?,
        tool_name: r.get(4)?,
        status: r.get(5)?,
        duration_ms: r.get(6)?,
        error: r.get(7)?,
        created_at: parse_dt(r.get::<_, String>(8)?),
    })
}

fn row_to_provider_session(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProviderSession> {
    Ok(ProviderSession {
        id: r.get(0)?,
        session_id: r.get(1)?,
        provider_id: r.get(2)?,
        external_session_id: r.get(3)?,
        model: r.get(4)?,
        exec_mode: r.get(5)?,
        workdir: crate::paths::simplify_path(&r.get::<_, String>(6)?),
        last_synced_message_id: r.get(7)?,
        status: ProviderSessionStatus::from_str(&r.get::<_, String>(8)?),
        created_at: parse_dt(r.get::<_, String>(9)?),
        last_used_at: parse_dt(r.get::<_, String>(10)?),
    })
}

fn row_to_skill(r: &rusqlite::Row<'_>) -> rusqlite::Result<Skill> {
    Ok(Skill {
        id: r.get(0)?,
        name: r.get(1)?,
        description: r.get(2)?,
        scope: SkillScope::from_str(&r.get::<_, String>(3)?),
        project_id: r.get(4)?,
        path: r.get(5)?,
        source_type: SkillSourceType::from_str(&r.get::<_, String>(6)?),
        source_uri: r.get(7)?,
        source_ref: r.get(8)?,
        source_revision: r.get(9)?,
        enabled: r.get::<_, i64>(10)? != 0,
        content_hash: r.get(11)?,
        created_at: parse_dt(r.get::<_, String>(12)?),
        updated_at: parse_dt(r.get::<_, String>(13)?),
    })
}

impl Storage {
    fn sync_memory_fts(tx: &rusqlite::Transaction<'_>, item: &MemoryItem) -> Result<()> {
        tx.execute(
            "DELETE FROM memories_fts WHERE memory_id = ?1",
            params![item.id],
        )?;
        // Index redacted text so secrets stored in a memory cannot be probed via FTS5.
        let clean = item.sanitized();
        let tags_text = clean.tags.join(" ");
        tx.execute(
            "INSERT INTO memories_fts (memory_id, title, content, tags_text) VALUES (?1, ?2, ?3, ?4)",
            params![clean.id, clean.title, clean.content, tags_text],
        )?;
        Ok(())
    }

    fn verify_memory_boundary(
        item: &MemoryItem,
        expected_project_id: Option<&str>,
        allow_personal: bool,
    ) -> Result<()> {
        match item.scope {
            MemoryScope::Project => {
                if expected_project_id.is_none()
                    || item.project_id.as_deref() != expected_project_id
                {
                    anyhow::bail!(
                        "Memory '{}' does not belong to the active project scope",
                        item.id
                    );
                }
            }
            MemoryScope::Personal => {
                if !allow_personal {
                    anyhow::bail!(
                        "Personal memory '{}' is not accessible in this scope",
                        item.id
                    );
                }
            }
        }
        Ok(())
    }

    fn insert_memory_tx(tx: &rusqlite::Transaction<'_>, item: &MemoryItem) -> Result<()> {
        match item.scope {
            MemoryScope::Project => {
                if item
                    .project_id
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty()
                {
                    anyhow::bail!("Project memory requires a non-empty project_id");
                }
            }
            MemoryScope::Personal => {
                if item.project_id.is_some() {
                    anyhow::bail!("Personal memory must not have a project_id");
                }
            }
        }
        let tags_json = serde_json::to_string(&item.tags)?;
        tx.execute(
            "INSERT INTO memories (
                id, scope, project_id, category, title, content, tags_json,
                source_kind, source_ref, approval_status, approved_at, status,
                revision, supersedes_id, base_revision, pinned, created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11, ?12,
                ?13, ?14, ?15, ?16, ?17, ?18
             )",
            params![
                item.id,
                item.scope.as_str(),
                item.project_id,
                item.category.as_str(),
                item.title,
                item.content,
                tags_json,
                item.source_kind.as_str(),
                item.source_ref,
                item.approval_status.as_str(),
                item.approved_at.map(|t| t.to_rfc3339()),
                item.status.as_str(),
                item.revision,
                item.supersedes_id,
                item.base_revision,
                if item.pinned { 1 } else { 0 },
                item.created_at.to_rfc3339(),
                item.updated_at.to_rfc3339(),
            ],
        )?;
        Self::sync_memory_fts(tx, item)?;
        Ok(())
    }

    fn get_memory_tx(tx: &rusqlite::Transaction<'_>, id: &str) -> Result<Option<MemoryItem>> {
        tx.query_row(
            "SELECT id, scope, project_id, category, title, content, tags_json,
                    source_kind, source_ref, approval_status, approved_at, status,
                    revision, supersedes_id, base_revision, pinned, created_at, updated_at
             FROM memories WHERE id = ?1",
            params![id],
            row_to_memory,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn insert_memory(&self, item: &MemoryItem) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        Self::insert_memory_tx(&tx, item)?;
        tx.commit()?;
        Ok(())
    }

    pub fn get_memory(&self, id: &str) -> Result<Option<MemoryItem>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, scope, project_id, category, title, content, tags_json,
                    source_kind, source_ref, approval_status, approved_at, status,
                    revision, supersedes_id, base_revision, pinned, created_at, updated_at
             FROM memories WHERE id = ?1",
            params![id],
            row_to_memory,
        )
        .optional()
        .map_err(Into::into)
    }

    /// Fetches a memory by ID only if it belongs to the active project (or personal scope if permitted).
    pub fn get_memory_scoped(
        &self,
        id: &str,
        expected_project_id: Option<&str>,
        allow_personal: bool,
    ) -> Result<Option<MemoryItem>> {
        let Some(item) = self.get_memory(id)? else {
            return Ok(None);
        };
        if Self::verify_memory_boundary(&item, expected_project_id, allow_personal).is_err() {
            return Ok(None);
        }
        Ok(Some(item))
    }

    pub fn list_memories(
        &self,
        scope: MemoryScope,
        project_id: Option<&str>,
        status: Option<MemoryStatus>,
        category: Option<MemoryCategory>,
        pinned_only: bool,
        limit: usize,
    ) -> Result<Vec<MemoryItem>> {
        if scope == MemoryScope::Project && project_id.is_none() {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().unwrap();
        let mut sql = String::from(
            "SELECT id, scope, project_id, category, title, content, tags_json,
                    source_kind, source_ref, approval_status, approved_at, status,
                    revision, supersedes_id, base_revision, pinned, created_at, updated_at
             FROM memories WHERE scope = ?1",
        );
        let mut bound: Vec<rusqlite::types::Value> = vec![scope.as_str().to_string().into()];
        match scope {
            MemoryScope::Project => {
                sql.push_str(" AND project_id = ?");
                bound.push(project_id.unwrap().to_string().into());
            }
            MemoryScope::Personal => {
                sql.push_str(" AND project_id IS NULL");
            }
        }
        if let Some(st) = status {
            sql.push_str(" AND status = ?");
            bound.push(st.as_str().to_string().into());
        }
        if let Some(cat) = category {
            sql.push_str(" AND category = ?");
            bound.push(cat.as_str().to_string().into());
        }
        if pinned_only {
            sql.push_str(" AND pinned = 1");
        }
        sql.push_str(" ORDER BY pinned DESC, updated_at DESC LIMIT ?");
        bound.push((limit.clamp(1, 500) as i64).into());

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(bound.iter()), row_to_memory)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Lists active, approved memories ordered by injection priority (`pinned DESC`,
    /// category priority `ASC`, `updated_at DESC`) before applying `LIMIT` so high-priority
    /// entries are never displaced by newer lower-priority entries.
    pub fn list_memories_for_injection(
        &self,
        scope: MemoryScope,
        project_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MemoryItem>> {
        if scope == MemoryScope::Project && project_id.is_none() {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().unwrap();
        let scope_cond = match scope {
            MemoryScope::Project => "scope = 'project' AND project_id = ?1",
            MemoryScope::Personal => "scope = 'personal' AND project_id IS NULL",
        };
        let sql = format!(
            "SELECT id, scope, project_id, category, title, content, tags_json,
                    source_kind, source_ref, approval_status, approved_at, status,
                    revision, supersedes_id, base_revision, pinned, created_at, updated_at
             FROM memories
             WHERE {scope_cond}
               AND status = 'active'
               AND approval_status = 'approved'
             ORDER BY pinned DESC,
                      CASE category
                          WHEN 'purpose' THEN 0
                          WHEN 'rule' THEN 1
                          WHEN 'tech_stack' THEN 2
                          WHEN 'decision' THEN 3
                          WHEN 'status' THEN 4
                          WHEN 'goal' THEN 5
                          WHEN 'spec' THEN 6
                          WHEN 'preference' THEN 7
                          WHEN 'lesson' THEN 8
                          WHEN 'reference' THEN 9
                          ELSE 10
                      END ASC,
                      updated_at DESC
             LIMIT ?"
        );
        let mut stmt = conn.prepare(&sql)?;
        let lim = limit.clamp(1, 500) as i64;
        let rows = match scope {
            MemoryScope::Project => {
                stmt.query_map(params![project_id.unwrap(), lim], row_to_memory)?
            }
            MemoryScope::Personal => stmt.query_map(params![lim], row_to_memory)?,
        };
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_project_and_personal_memories(
        &self,
        project_id: Option<&str>,
        include_personal: bool,
        status: MemoryStatus,
        category: Option<MemoryCategory>,
        pinned_only: bool,
        limit: usize,
    ) -> Result<Vec<MemoryItem>> {
        if project_id.is_none() && !include_personal {
            return Ok(Vec::new());
        }
        let mut items = Vec::new();
        if let Some(pid) = project_id {
            items.extend(self.list_memories(
                MemoryScope::Project,
                Some(pid),
                Some(status),
                category,
                pinned_only,
                limit,
            )?);
        }
        if include_personal {
            items.extend(self.list_memories(
                MemoryScope::Personal,
                None,
                Some(status),
                category,
                pinned_only,
                limit,
            )?);
        }
        items.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.updated_at.cmp(&a.updated_at))
        });
        items.truncate(limit.clamp(1, 500));
        Ok(items)
    }

    pub fn count_pending_memory_proposals(&self, project_id: Option<&str>) -> Result<usize> {
        let Some(pid) = project_id else {
            return Ok(0);
        };
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM memories
             WHERE scope = 'project' AND project_id = ?1
               AND status = 'proposed' AND approval_status = 'pending'",
            params![pid],
            |r| r.get(0),
        )?;
        Ok(count.max(0) as usize)
    }

    /// Hybrid FTS5 + escaped LIKE search strictly bounded to the requested project
    /// (and optional Personal scope). Safe against FTS5 syntax errors and LIKE wildcards.
    pub fn search_memories(&self, query: &MemorySearchQuery) -> Result<Vec<MemorySearchHit>> {
        if query.project_id.is_none() && !query.include_personal {
            return Ok(Vec::new());
        }
        let trimmed = query.query.trim();
        let limit = query.limit.clamp(1, 100);
        if trimmed.is_empty() {
            let items = self.list_project_and_personal_memories(
                query.project_id.as_deref(),
                query.include_personal,
                query.status,
                query.category,
                false,
                limit,
            )?;
            return Ok(items
                .into_iter()
                .map(|item| {
                    let snippet = build_memory_snippet(&item.content, "", 200);
                    let score = if item.pinned { 1.5 } else { 1.0 };
                    MemorySearchHit {
                        item,
                        score,
                        snippet,
                    }
                })
                .collect());
        }

        let conn = self.conn.lock().unwrap();
        let mut scope_clause = String::new();
        let mut base_params: Vec<rusqlite::types::Value> = Vec::new();
        match (query.project_id.as_deref(), query.include_personal) {
            (Some(pid), true) => {
                scope_clause.push_str(
                    "((m.scope = 'project' AND m.project_id = ?) OR (m.scope = 'personal' AND m.project_id IS NULL))",
                );
                base_params.push(pid.to_string().into());
            }
            (Some(pid), false) => {
                scope_clause.push_str("(m.scope = 'project' AND m.project_id = ?)");
                base_params.push(pid.to_string().into());
            }
            (None, true) => {
                scope_clause.push_str("(m.scope = 'personal' AND m.project_id IS NULL)");
            }
            (None, false) => return Ok(Vec::new()),
        }
        scope_clause.push_str(" AND m.status = ?");
        base_params.push(query.status.as_str().to_string().into());
        if let Some(cat) = query.category {
            scope_clause.push_str(" AND m.category = ?");
            base_params.push(cat.as_str().to_string().into());
        }

        let mut scored: std::collections::HashMap<String, (MemoryItem, f64)> =
            std::collections::HashMap::new();

        // 1. FTS5 search (ranks tokenized / English / multi-term queries well).
        if let Some(fts_expr) = sanitize_fts5_query(trimmed) {
            let fts_sql = format!(
                "SELECT m.id, m.scope, m.project_id, m.category, m.title, m.content, m.tags_json,
                        m.source_kind, m.source_ref, m.approval_status, m.approved_at, m.status,
                        m.revision, m.supersedes_id, m.base_revision, m.pinned, m.created_at, m.updated_at,
                        bm25(memories_fts) AS rank
                 FROM memories_fts f
                 JOIN memories m ON m.id = f.memory_id
                 WHERE memories_fts MATCH ? AND {scope_clause}
                 ORDER BY rank ASC
                 LIMIT ?"
            );
            let mut fts_params: Vec<rusqlite::types::Value> =
                Vec::with_capacity(base_params.len() + 2);
            fts_params.push(fts_expr.into());
            fts_params.extend(base_params.iter().cloned());
            fts_params.push(((limit * 2) as i64).into());

            if let Ok(mut stmt) = conn.prepare(&fts_sql) {
                if let Ok(rows) =
                    stmt.query_map(rusqlite::params_from_iter(fts_params.iter()), |r| {
                        let item = row_to_memory(r)?;
                        let bm25: f64 = r.get(18).unwrap_or(0.0);
                        Ok((item, bm25))
                    })
                {
                    for row in rows.flatten() {
                        let (item, bm25) = row;
                        // SQLite bm25 is negative (more negative = better match).
                        let base_score = 10.0 + (-bm25).clamp(0.0, 20.0);
                        scored.insert(item.id.clone(), (item, base_score));
                    }
                }
            }
        }

        // 2. Escaped LIKE substring fallback (essential for Japanese / CJK and special-char substrings).
        // When `match_redacted_only` is true, match against `memories_fts` (which stores redacted text)
        // and compute score bonuses exclusively on redacted fields so hidden secrets cannot influence
        // either hit inclusion or ranking scores.
        let escaped = escape_like_pattern(trimmed);
        let pattern = format!("%{escaped}%");
        let like_sql = if query.match_redacted_only {
            format!(
                "SELECT m.id, m.scope, m.project_id, m.category, m.title, m.content, m.tags_json,
                        m.source_kind, m.source_ref, m.approval_status, m.approved_at, m.status,
                        m.revision, m.supersedes_id, m.base_revision, m.pinned, m.created_at, m.updated_at
                 FROM memories m
                 JOIN memories_fts f ON f.memory_id = m.id
                 WHERE {scope_clause}
                   AND (
                        f.title LIKE ? ESCAPE '\\'
                     OR f.content LIKE ? ESCAPE '\\'
                     OR f.tags_text LIKE ? ESCAPE '\\'
                   )
                 ORDER BY m.pinned DESC, m.updated_at DESC
                 LIMIT ?"
            )
        } else {
            format!(
                "SELECT m.id, m.scope, m.project_id, m.category, m.title, m.content, m.tags_json,
                        m.source_kind, m.source_ref, m.approval_status, m.approved_at, m.status,
                        m.revision, m.supersedes_id, m.base_revision, m.pinned, m.created_at, m.updated_at
                 FROM memories m
                 WHERE {scope_clause}
                   AND (
                        m.title LIKE ? ESCAPE '\\'
                     OR m.content LIKE ? ESCAPE '\\'
                     OR m.tags_json LIKE ? ESCAPE '\\'
                   )
                 ORDER BY m.pinned DESC, m.updated_at DESC
                 LIMIT ?"
            )
        };
        let mut like_params = base_params;
        like_params.push(pattern.clone().into());
        like_params.push(pattern.clone().into());
        like_params.push(pattern.into());
        like_params.push(((limit * 2) as i64).into());

        let mut stmt = conn.prepare(&like_sql)?;
        let rows = stmt.query_map(
            rusqlite::params_from_iter(like_params.iter()),
            row_to_memory,
        )?;
        let lower_q = trimmed.to_lowercase();
        for r in rows {
            let item = r?;
            let (title_for_score, tags_for_score) = if query.match_redacted_only {
                let clean = item.sanitized();
                (clean.title, clean.tags)
            } else {
                (item.title.clone(), item.tags.clone())
            };
            let mut bonus = 5.0;
            if title_for_score.to_lowercase().contains(&lower_q) {
                bonus += 8.0;
            }
            if tags_for_score
                .iter()
                .any(|t| t.to_lowercase().contains(&lower_q))
            {
                bonus += 4.0;
            }
            if item.pinned {
                bonus += 2.0;
            }
            scored
                .entry(item.id.clone())
                .and_modify(|(_, s)| *s += bonus)
                .or_insert((item, bonus));
        }

        let mut hits: Vec<MemorySearchHit> = scored
            .into_values()
            .map(|(item, mut score)| {
                if item.pinned {
                    score += 1.0;
                }
                let snippet = build_memory_snippet(&item.content, trimmed, 200);
                MemorySearchHit {
                    item,
                    score,
                    snippet,
                }
            })
            .collect();
        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.item.updated_at.cmp(&a.item.updated_at))
        });
        hits.truncate(limit);
        Ok(hits)
    }

    /// Creates an AI update proposal for an existing active project memory,
    /// enforcing project boundary and optimistic revision check (`expected_revision`).
    #[allow(clippy::too_many_arguments)]
    pub fn propose_memory_update(
        &self,
        project_id: &str,
        target_memory_id: &str,
        expected_revision: i64,
        category: MemoryCategory,
        title: String,
        content: String,
        tags: Vec<String>,
        source_ref: Option<String>,
        pinned: bool,
    ) -> Result<MemoryItem> {
        self.propose_memory_update_with_source(
            project_id,
            target_memory_id,
            expected_revision,
            category,
            title,
            content,
            tags,
            source_ref,
            pinned,
            MemorySourceKind::AiInferred,
        )
    }

    /// Creates an update proposal with an explicit [`MemorySourceKind`] (e.g.
    /// `SessionExtracted` during session consolidation).
    #[allow(clippy::too_many_arguments)]
    pub fn propose_memory_update_with_source(
        &self,
        project_id: &str,
        target_memory_id: &str,
        expected_revision: i64,
        category: MemoryCategory,
        title: String,
        content: String,
        tags: Vec<String>,
        source_ref: Option<String>,
        pinned: bool,
        source_kind: MemorySourceKind,
    ) -> Result<MemoryItem> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let target = Self::get_memory_tx(&tx, target_memory_id)?
            .ok_or_else(|| anyhow::anyhow!("Target memory '{target_memory_id}' not found"))?;
        Self::verify_memory_boundary(&target, Some(project_id), false)?;
        if target.status != MemoryStatus::Active {
            anyhow::bail!(
                "Target memory '{}' is not active (status={})",
                target.id,
                target.status.as_str()
            );
        }
        if target.revision != expected_revision {
            anyhow::bail!(
                "Revision conflict: target memory '{}' is at revision {}, expected {}",
                target.id,
                target.revision,
                expected_revision
            );
        }
        let mut proposal = MemoryItem::new_ai_update_proposal(
            project_id.to_string(),
            target.id,
            target.revision,
            category,
            title,
            content,
            tags,
            source_ref,
            pinned,
        );
        proposal.source_kind = source_kind;
        Self::insert_memory_tx(&tx, &proposal)?;
        tx.commit()?;
        Ok(proposal)
    }

    pub fn insert_consolidation_run(&self, run: &ConsolidationRunRecord) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO memory_consolidation_runs (
                id, project_id, session_id, provider_id, model, last_message_id,
                proposals_created, summary, status, error, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                run.id,
                run.project_id,
                run.session_id,
                run.provider_id,
                run.model,
                run.last_message_id,
                run.proposals_created as i64,
                run.summary,
                run.status,
                run.error,
                run.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    /// Returns the `last_message_id` from the most recent successful consolidation
    /// run for `(project_id, session_id)`, enabling incremental extraction.
    pub fn get_last_session_consolidation_cursor(
        &self,
        project_id: &str,
        session_id: &str,
    ) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT last_message_id FROM memory_consolidation_runs
             WHERE project_id = ?1 AND session_id = ?2 AND status = 'ok' AND last_message_id IS NOT NULL
             ORDER BY created_at DESC LIMIT 1",
            params![project_id, session_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_consolidation_runs(
        &self,
        project_id: &str,
        limit: usize,
    ) -> Result<Vec<ConsolidationRunRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, project_id, session_id, provider_id, model, last_message_id,
                    proposals_created, summary, status, error, created_at
             FROM memory_consolidation_runs
             WHERE project_id = ?1
             ORDER BY created_at DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![project_id, limit.clamp(1, 50) as i64], |r| {
            Ok(ConsolidationRunRecord {
                id: r.get(0)?,
                project_id: r.get(1)?,
                session_id: r.get(2)?,
                provider_id: r.get(3)?,
                model: r.get(4)?,
                last_message_id: r.get(5)?,
                proposals_created: r.get::<_, i64>(6)?.max(0) as usize,
                summary: r.get(7)?,
                status: r.get(8)?,
                error: r.get(9)?,
                created_at: parse_dt(r.get::<_, String>(10)?),
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Creates a new active revision for a user-edited memory and archives the previous revision
    /// so change history is never lost.
    #[allow(clippy::too_many_arguments)]
    pub fn revise_memory(
        &self,
        target_id: &str,
        expected_project_id: Option<&str>,
        allow_personal: bool,
        expected_revision: i64,
        category: MemoryCategory,
        title: String,
        content: String,
        tags: Vec<String>,
        source_ref: Option<String>,
        pinned: bool,
    ) -> Result<MemoryItem> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let target = Self::get_memory_tx(&tx, target_id)?
            .ok_or_else(|| anyhow::anyhow!("Memory '{target_id}' not found"))?;
        Self::verify_memory_boundary(&target, expected_project_id, allow_personal)?;
        if target.status != MemoryStatus::Active {
            anyhow::bail!("Only active memories can be revised");
        }
        if target.revision != expected_revision {
            anyhow::bail!(
                "Revision conflict: memory '{}' is at revision {}, expected {}",
                target.id,
                target.revision,
                expected_revision
            );
        }
        let now = Utc::now();
        tx.execute(
            "UPDATE memories SET status = 'archived', updated_at = ?2 WHERE id = ?1",
            params![target.id, now.to_rfc3339()],
        )?;
        let revised = MemoryItem {
            id: Uuid::new_v4().to_string(),
            scope: target.scope,
            project_id: target.project_id.clone(),
            category,
            title,
            content,
            tags,
            source_kind: MemorySourceKind::UserExplicit,
            source_ref,
            approval_status: MemoryApprovalStatus::Approved,
            approved_at: Some(now),
            status: MemoryStatus::Active,
            revision: target.revision + 1,
            supersedes_id: Some(target.id),
            base_revision: Some(target.revision),
            pinned,
            created_at: now,
            updated_at: now,
        };
        Self::insert_memory_tx(&tx, &revised)?;
        tx.commit()?;
        Ok(revised)
    }

    /// Approves a pending memory proposal (add or update).
    /// - Preserves original `source_kind` independently of `approval_status = Approved`.
    /// - Enforces project boundary.
    /// - For update proposals (`supersedes_id`), enforces `base_revision` concurrency check
    ///   and archives the superseded revision so history is preserved.
    pub fn approve_memory_proposal(
        &self,
        proposal_id: &str,
        expected_project_id: Option<&str>,
        allow_personal: bool,
        edited: Option<(MemoryCategory, String, String, Vec<String>, bool)>,
    ) -> Result<MemoryItem> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut proposal = Self::get_memory_tx(&tx, proposal_id)?
            .ok_or_else(|| anyhow::anyhow!("Memory proposal '{proposal_id}' not found"))?;
        Self::verify_memory_boundary(&proposal, expected_project_id, allow_personal)?;
        if proposal.status != MemoryStatus::Proposed
            || proposal.approval_status != MemoryApprovalStatus::Pending
        {
            anyhow::bail!("Memory '{}' is not a pending proposal", proposal.id);
        }

        let now = Utc::now();
        if proposal.supersedes_id.is_none() && proposal.base_revision.is_some() {
            anyhow::bail!(
                "Revision conflict: target memory for update proposal '{}' was deleted",
                proposal.id
            );
        }
        if let Some(target_id) = proposal.supersedes_id.clone() {
            let target = Self::get_memory_tx(&tx, &target_id)?.ok_or_else(|| {
                anyhow::anyhow!("Superseded target memory '{target_id}' not found")
            })?;
            Self::verify_memory_boundary(&target, expected_project_id, allow_personal)?;
            if target.project_id != proposal.project_id || target.scope != proposal.scope {
                anyhow::bail!("Cross-scope update proposal rejected");
            }
            if target.status != MemoryStatus::Active {
                anyhow::bail!(
                    "Revision conflict: target memory '{}' is no longer active (status={})",
                    target.id,
                    target.status.as_str()
                );
            }
            if let Some(base_rev) = proposal.base_revision {
                if target.revision != base_rev {
                    anyhow::bail!(
                        "Revision conflict: target memory '{}' changed from revision {} to {}",
                        target.id,
                        base_rev,
                        target.revision
                    );
                }
            }
            tx.execute(
                "UPDATE memories SET status = 'archived', updated_at = ?2 WHERE id = ?1",
                params![target.id, now.to_rfc3339()],
            )?;
            proposal.revision = target.revision + 1;
        }

        if let Some((cat, title, content, tags, pinned)) = edited {
            proposal.category = cat;
            proposal.title = title;
            proposal.content = content;
            proposal.tags = tags;
            proposal.pinned = pinned;
        }
        // IMPORTANT: Preserve `proposal.source_kind`! Only approval_status & status transition.
        proposal.approval_status = MemoryApprovalStatus::Approved;
        proposal.approved_at = Some(now);
        proposal.status = MemoryStatus::Active;
        proposal.updated_at = now;

        let tags_json = serde_json::to_string(&proposal.tags)?;
        tx.execute(
            "UPDATE memories
             SET category = ?2, title = ?3, content = ?4, tags_json = ?5,
                 approval_status = ?6, approved_at = ?7, status = ?8,
                 revision = ?9, pinned = ?10, updated_at = ?11
             WHERE id = ?1",
            params![
                proposal.id,
                proposal.category.as_str(),
                proposal.title,
                proposal.content,
                tags_json,
                proposal.approval_status.as_str(),
                proposal.approved_at.map(|t| t.to_rfc3339()),
                proposal.status.as_str(),
                proposal.revision,
                if proposal.pinned { 1 } else { 0 },
                proposal.updated_at.to_rfc3339(),
            ],
        )?;
        Self::sync_memory_fts(&tx, &proposal)?;
        tx.commit()?;
        Ok(proposal)
    }

    pub fn reject_memory_proposal(
        &self,
        proposal_id: &str,
        expected_project_id: Option<&str>,
        allow_personal: bool,
    ) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let proposal = Self::get_memory_tx(&tx, proposal_id)?
            .ok_or_else(|| anyhow::anyhow!("Memory proposal '{proposal_id}' not found"))?;
        Self::verify_memory_boundary(&proposal, expected_project_id, allow_personal)?;
        if proposal.status != MemoryStatus::Proposed {
            anyhow::bail!("Memory '{}' is not a proposal", proposal.id);
        }
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "UPDATE memories SET approval_status = 'rejected', status = 'archived', updated_at = ?2 WHERE id = ?1",
            params![proposal.id, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_memory_pinned(
        &self,
        id: &str,
        expected_project_id: Option<&str>,
        allow_personal: bool,
        pinned: bool,
    ) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let item = Self::get_memory_tx(&tx, id)?
            .ok_or_else(|| anyhow::anyhow!("Memory '{id}' not found"))?;
        Self::verify_memory_boundary(&item, expected_project_id, allow_personal)?;
        if item.pinned != pinned {
            // Bump revision so pending update proposals based on the old pin state
            // cannot silently revert the user's explicit pin change.
            tx.execute(
                "UPDATE memories SET pinned = ?2, revision = revision + 1, updated_at = ?3 WHERE id = ?1",
                params![id, if pinned { 1 } else { 0 }, Utc::now().to_rfc3339()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn archive_memory(
        &self,
        id: &str,
        expected_project_id: Option<&str>,
        allow_personal: bool,
    ) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let item = Self::get_memory_tx(&tx, id)?
            .ok_or_else(|| anyhow::anyhow!("Memory '{id}' not found"))?;
        Self::verify_memory_boundary(&item, expected_project_id, allow_personal)?;
        tx.execute(
            "UPDATE memories SET status = 'archived', updated_at = ?2 WHERE id = ?1",
            params![id, Utc::now().to_rfc3339()],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn delete_memory(
        &self,
        id: &str,
        expected_project_id: Option<&str>,
        allow_personal: bool,
    ) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let item = Self::get_memory_tx(&tx, id)?
            .ok_or_else(|| anyhow::anyhow!("Memory '{id}' not found"))?;
        Self::verify_memory_boundary(&item, expected_project_id, allow_personal)?;
        tx.execute("DELETE FROM memories_fts WHERE memory_id = ?1", params![id])?;
        tx.execute("DELETE FROM memories WHERE id = ?1", params![id])?;
        tx.commit()?;
        Ok(())
    }

    /// Walks the `supersedes_id` lineage from newest to oldest within the allowed scope.
    pub fn list_memory_history(
        &self,
        memory_id: &str,
        expected_project_id: Option<&str>,
        allow_personal: bool,
    ) -> Result<Vec<MemoryItem>> {
        let mut history = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut current_id = Some(memory_id.to_string());
        while let Some(id) = current_id {
            if !seen.insert(id.clone()) || history.len() >= 50 {
                break;
            }
            let Some(item) = self.get_memory_scoped(&id, expected_project_id, allow_personal)?
            else {
                break;
            };
            current_id = item.supersedes_id.clone();
            history.push(item);
        }
        Ok(history)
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

fn row_to_memory(r: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryItem> {
    let tags_json: String = r.get(6)?;
    let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
    let approved_at_raw: Option<String> = r.get(10)?;
    Ok(MemoryItem {
        id: r.get(0)?,
        scope: MemoryScope::from_str(&r.get::<_, String>(1)?),
        project_id: r.get(2)?,
        category: MemoryCategory::from_str(&r.get::<_, String>(3)?),
        title: r.get(4)?,
        content: r.get(5)?,
        tags,
        source_kind: MemorySourceKind::from_str(&r.get::<_, String>(7)?),
        source_ref: r.get(8)?,
        approval_status: MemoryApprovalStatus::from_str(&r.get::<_, String>(9)?),
        approved_at: approved_at_raw.map(parse_dt),
        status: MemoryStatus::from_str(&r.get::<_, String>(11)?),
        revision: r.get(12)?,
        supersedes_id: r.get(13)?,
        base_revision: r.get(14)?,
        pinned: r.get::<_, i64>(15)? != 0,
        created_at: parse_dt(r.get::<_, String>(16)?),
        updated_at: parse_dt(r.get::<_, String>(17)?),
    })
}

fn parse_dt(s: String) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(&s)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn scratch_project_is_single_undeletable_and_hosts_sessions() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let ws = storage.ensure_default_workspace()?;
        let a = storage.ensure_scratch_project(&ws.id, Path::new("/tmp/same-scratch-a"))?;
        assert!(a.scratch);
        // Found by marker, not path: a moved data dir updates the same row.
        let b = storage.ensure_scratch_project(&ws.id, Path::new("/tmp/same-scratch-b"))?;
        assert_eq!(a.id, b.id);
        assert_eq!(b.workdir, "/tmp/same-scratch-b");
        let listed = storage.list_projects(&ws.id)?;
        assert_eq!(listed.iter().filter(|p| p.scratch).count(), 1);
        // A real project at the same path is a separate, normal project.
        let real = storage.ensure_project_for_path(&ws.id, Path::new("/tmp/same-scratch-b"))?;
        assert_ne!(real.id, b.id);
        assert!(!real.scratch);
        let s = storage.create_session(&b.id, None, "t", "codex", None)?;
        storage.delete_project(&b.id)?;
        assert!(storage.get_project(&b.id)?.is_some());
        assert!(storage.get_session(&s.id)?.is_some());
        Ok(())
    }

    #[test]
    fn list_projects_puts_scratch_first_then_pinned_then_recent() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let ws = storage.ensure_default_workspace()?;
        let old = storage.create_project(&ws.id, "old", "/tmp/same-order-old", "")?;
        let scratch = storage.ensure_scratch_project(&ws.id, Path::new("/tmp/same-order-s"))?;
        let pinned = storage.create_project(&ws.id, "pinned", "/tmp/same-order-pin", "")?;
        let recent = storage.create_project(&ws.id, "recent", "/tmp/same-order-new", "")?;
        {
            let conn = storage.conn.lock().unwrap();
            conn.execute(
                "UPDATE projects SET updated_at = ?2 WHERE id = ?1",
                params![old.id, "2020-01-01T00:00:00+00:00"],
            )?;
            conn.execute(
                "UPDATE projects SET updated_at = ?2 WHERE id = ?1",
                params![scratch.id, "2019-01-01T00:00:00+00:00"],
            )?;
            conn.execute(
                "UPDATE projects SET pinned = 1, updated_at = ?2 WHERE id = ?1",
                params![pinned.id, "2021-01-01T00:00:00+00:00"],
            )?;
            conn.execute(
                "UPDATE projects SET updated_at = ?2 WHERE id = ?1",
                params![recent.id, "2025-01-01T00:00:00+00:00"],
            )?;
        }
        let ids: Vec<String> = storage
            .list_projects(&ws.id)?
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(ids, vec![scratch.id, pinned.id, recent.id, old.id]);
        Ok(())
    }

    #[test]
    fn scratch_workdirs_follow_a_moved_data_dir() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let ws = storage.ensure_default_workspace()?;
        let scratch = storage.ensure_scratch_project(&ws.id, Path::new("/old/scratch"))?;
        let quest = storage.create_quest(&scratch.id, "q", "goal")?;
        let member = storage.create_session(&scratch.id, Some(&quest.id), "m", "codex", None)?;
        let solo = storage.create_session(&scratch.id, None, "s", "codex", None)?;
        let legacy = storage.create_session(&scratch.id, None, "l", "codex", None)?;
        let record = |sid: &str, path: &str| SessionWorkdir {
            session_id: sid.to_string(),
            mode: WorkdirMode::Isolated,
            path: path.to_string(),
            base_branch: None,
            branch_name: None,
            is_worktree: false,
            created_at: Utc::now(),
        };
        storage.upsert_session_workdir(&record(
            &member.id,
            &format!("/old/scratch/quests/{}", quest.id),
        ))?;
        storage.upsert_session_workdir(&record(
            &solo.id,
            &format!("/old/scratch/sessions/{}", solo.id),
        ))?;
        // Recorded by an earlier build that shared one folder.
        storage.upsert_session_workdir(&record(&legacy.id, "/old/scratch"))?;
        // A Party Member row of the Quest (its run and plan are not needed
        // for the path, so foreign keys are relaxed for the fixture).
        {
            let conn = storage.conn.lock().unwrap();
            conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
            conn.execute(
                "INSERT INTO party_members (id, run_id, quest_id, planned_member_id, name, role,
                     workdir_path, updated_at)
                 VALUES ('pm1', 'run1', ?1, 'p1', 'm', 'member', ?2, ?3)",
                params![
                    quest.id,
                    format!("/old/scratch/quests/{}", quest.id),
                    Utc::now().to_rfc3339()
                ],
            )?;
            conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        }

        storage.ensure_scratch_project(&ws.id, Path::new("/new/scratch"))?;
        let path_of = |sid: &str| -> Result<PathBuf> {
            Ok(PathBuf::from(
                storage.get_session_workdir(sid)?.unwrap().path,
            ))
        };
        let new_root = Path::new("/new/scratch");
        let quest_dir = new_root.join("quests").join(&quest.id);
        assert_eq!(path_of(&member.id)?, quest_dir);
        assert_eq!(path_of(&solo.id)?, new_root.join("sessions").join(&solo.id));
        assert_eq!(
            path_of(&legacy.id)?,
            new_root.join("sessions").join(&legacy.id)
        );
        let member_path: String = storage.conn.lock().unwrap().query_row(
            "SELECT workdir_path FROM party_members WHERE id = 'pm1'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(PathBuf::from(member_path), quest_dir);
        Ok(())
    }

    #[test]
    fn session_effort_round_trips() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let ws = storage.ensure_default_workspace()?;
        let project = storage.ensure_project_for_path(&ws.id, &PathBuf::from("/tmp/same-e"))?;
        let s = storage.create_session(&project.id, None, "t", "codex", None)?;
        assert_eq!(s.effort, None);
        storage.set_session_effort(&s.id, Some("high"))?;
        assert_eq!(
            storage.get_session(&s.id)?.unwrap().effort.as_deref(),
            Some("high")
        );
        storage.set_session_effort(&s.id, None)?;
        assert_eq!(storage.list_sessions(&project.id)?[0].effort, None);
        // Re-running the migration on an up-to-date database is a no-op.
        storage.migrate()?;
        Ok(())
    }

    #[test]
    fn session_approval_mode_round_trips() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let ws = storage.ensure_default_workspace()?;
        let project = storage.ensure_project_for_path(&ws.id, &PathBuf::from("/tmp/same-m"))?;
        let s = storage.create_session(&project.id, None, "t", "claude", None)?;
        assert_eq!(s.approval_mode, None);
        storage.set_session_approval_mode(&s.id, Some(ApprovalMode::Plan))?;
        assert_eq!(
            storage.get_session(&s.id)?.unwrap().approval_mode,
            Some(ApprovalMode::Plan)
        );
        storage.set_session_approval_mode(&s.id, None)?;
        assert_eq!(storage.list_sessions(&project.id)?[0].approval_mode, None);
        Ok(())
    }

    #[test]
    fn test_storage_hierarchy_crud() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let ws = storage.ensure_default_workspace()?;
        let project = storage.ensure_project_for_path(&ws.id, &PathBuf::from("/tmp/same-test"))?;
        assert_eq!(project.name, "same-test");

        let quest = storage.create_quest(&project.id, "Build MVP", "Self-host SAME")?;
        let quests = storage.list_quests(&project.id)?;
        assert_eq!(quests.len(), 1);
        assert_eq!(quests[0].id, quest.id);

        let session = storage.create_session(
            &project.id,
            Some(&quest.id),
            "Initial session",
            "opencode",
            None,
        )?;
        let msg = Message {
            id: Uuid::new_v4().to_string(),
            session_id: session.id.clone(),
            role: MessageRole::User,
            content: "Hello SAME".to_string(),
            thinking: None,
            tool_calls: vec![],
            provider_id: Some("opencode".to_string()),
            model: None,
            created_at: Utc::now(),
        };
        storage.append_message(&msg)?;

        let loaded = storage.list_messages(&session.id)?;
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].content, "Hello SAME");
        Ok(())
    }

    #[test]
    fn test_reset_active_sessions_and_delete_quest() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let ws = storage.ensure_default_workspace()?;
        let project = storage.ensure_project_for_path(&ws.id, &PathBuf::from("/tmp/same-reset"))?;
        let quest = storage.create_quest(&project.id, "Q", "")?;
        let s1 = storage.create_session(&project.id, Some(&quest.id), "a", "opencode", None)?;
        let s2 = storage.create_session(&project.id, None, "b", "opencode", None)?;
        storage.update_session_meta(
            &s1.id,
            None,
            None,
            None,
            None,
            Some(SessionStatus::Running),
        )?;
        storage.update_session_meta(
            &s2.id,
            None,
            None,
            None,
            None,
            Some(SessionStatus::Completed),
        )?;

        assert_eq!(storage.reset_active_sessions()?, 1);
        let s1 = storage.get_session(&s1.id)?.unwrap();
        assert_eq!(s1.status, SessionStatus::Interrupted);
        let s2 = storage.get_session(&s2.id)?.unwrap();
        assert_eq!(s2.status, SessionStatus::Completed);

        storage.delete_quest(&quest.id)?;
        assert!(storage.list_quests(&project.id)?.is_empty());
        // The session survives with its quest link cleared.
        assert_eq!(storage.get_session(&s1.id)?.unwrap().quest_id, None);
        Ok(())
    }

    #[test]
    fn provider_session_crud_and_sync_cursor() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let ws = storage.ensure_default_workspace()?;
        let project = storage.ensure_project_for_path(&ws.id, &PathBuf::from("/tmp/same-ps"))?;
        let s = storage.create_session(&project.id, None, "multi", "claude", None)?;

        let now = Utc::now();
        let ps_claude = ProviderSession {
            id: Uuid::new_v4().to_string(),
            session_id: s.id.clone(),
            provider_id: "claude".into(),
            external_session_id: "claude-ext-1".into(),
            model: Some("sonnet".into()),
            exec_mode: "auto".into(),
            workdir: project.workdir.clone(),
            last_synced_message_id: None,
            status: ProviderSessionStatus::Active,
            created_at: now,
            last_used_at: now,
        };
        let ps_codex = ProviderSession {
            id: Uuid::new_v4().to_string(),
            session_id: s.id.clone(),
            provider_id: "codex".into(),
            external_session_id: "codex-thread-1".into(),
            model: Some("gpt-5.4".into()),
            exec_mode: "auto".into(),
            workdir: project.workdir.clone(),
            last_synced_message_id: None,
            status: ProviderSessionStatus::Active,
            created_at: now,
            last_used_at: now,
        };
        storage.upsert_provider_session(&ps_claude)?;
        storage.upsert_provider_session(&ps_codex)?;
        assert_eq!(storage.list_provider_sessions(&s.id)?.len(), 2);

        storage.mark_provider_session_synced(&ps_claude.id, "msg-2", Some("opus"))?;
        let found = storage
            .get_active_provider_session(&s.id, "claude", "auto", &project.workdir)?
            .expect("claude session");
        assert_eq!(found.external_session_id, "claude-ext-1");
        assert_eq!(found.last_synced_message_id.as_deref(), Some("msg-2"));
        assert_eq!(found.model.as_deref(), Some("opus"));

        // Different workdir should not match.
        assert!(storage
            .get_active_provider_session(&s.id, "claude", "auto", "/other/dir")?
            .is_none());

        // Invalidation hides the stale session from active lookup.
        storage.invalidate_provider_session(&ps_claude.id)?;
        assert!(storage
            .get_active_provider_session(&s.id, "claude", "auto", &project.workdir)?
            .is_none());
        Ok(())
    }

    #[test]
    fn agent_run_checkpoint_and_workdir_crud() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let ws = storage.ensure_default_workspace()?;
        let project = storage.ensure_project_for_path(&ws.id, &PathBuf::from("/tmp/same-ext"))?;
        let s = storage.create_session(&project.id, None, "work", "codex", None)?;

        let run = AgentRun {
            id: Uuid::new_v4().to_string(),
            session_id: s.id.clone(),
            provider_session_id: None,
            provider_id: "codex".into(),
            model: Some("gpt-5.4".into()),
            status: AgentRunStatus::Running,
            started_at: Utc::now(),
            finished_at: None,
            error: None,
        };
        storage.insert_agent_run(&run)?;
        storage.finish_agent_run(&run.id, AgentRunStatus::Completed, None)?;
        let runs = storage.list_agent_runs(&s.id)?;
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, AgentRunStatus::Completed);
        assert!(runs[0].finished_at.is_some());

        let cp = ContextCheckpoint {
            id: Uuid::new_v4().to_string(),
            session_id: s.id.clone(),
            summary: StructuredContext {
                objective: "Build parallel sessions".into(),
                ..Default::default()
            },
            covered_until_message_id: Some("m10".into()),
            token_estimate: 512,
            created_at: Utc::now(),
        };
        storage.insert_context_checkpoint(&cp)?;
        let loaded_cp = storage
            .get_latest_context_checkpoint(&s.id)?
            .expect("checkpoint");
        assert_eq!(loaded_cp.summary.objective, "Build parallel sessions");
        assert_eq!(loaded_cp.covered_until_message_id.as_deref(), Some("m10"));

        let sw = SessionWorkdir {
            session_id: s.id.clone(),
            mode: WorkdirMode::Isolated,
            path: "/tmp/same-wt-1".into(),
            base_branch: Some("main".into()),
            branch_name: Some("feat/wt-1".into()),
            is_worktree: true,
            created_at: Utc::now(),
        };
        storage.upsert_session_workdir(&sw)?;
        let loaded_sw = storage.get_session_workdir(&s.id)?.expect("workdir");
        assert_eq!(loaded_sw.mode, WorkdirMode::Isolated);
        assert_eq!(loaded_sw.branch_name.as_deref(), Some("feat/wt-1"));
        assert!(loaded_sw.is_worktree);

        storage.delete_session_workdir(&s.id)?;
        assert!(storage.get_session_workdir(&s.id)?.is_none());
        Ok(())
    }

    #[test]
    fn waiting_for_user_input_is_active_and_listed_across_projects() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let ws = storage.ensure_default_workspace()?;
        let p1 = storage.ensure_project_for_path(&ws.id, &PathBuf::from("/tmp/same-p1"))?;
        let p2 = storage.ensure_project_for_path(&ws.id, &PathBuf::from("/tmp/same-p2"))?;
        let s1 = storage.create_session(&p1.id, None, "s1", "claude", None)?;
        let s2 = storage.create_session(&p2.id, None, "s2", "codex", None)?;
        storage.update_session_meta(
            &s1.id,
            None,
            None,
            None,
            None,
            Some(SessionStatus::WaitingForUserInput),
        )?;
        storage.update_session_meta(
            &s2.id,
            None,
            None,
            None,
            None,
            Some(SessionStatus::Running),
        )?;
        let active = storage.list_active_sessions()?;
        assert_eq!(active.len(), 2);
        assert_eq!(storage.reset_active_sessions()?, 2);
        assert!(storage.list_active_sessions()?.is_empty());
        Ok(())
    }

    #[test]
    fn v6_to_v7_migration_preserves_existing_quests_and_runs() -> Result<()> {
        let db_path = std::env::temp_dir().join(format!(
            "same_v6_to_v7_mig_{}.db",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        {
            // Seed a minimal v6 database without v7 columns/tables.
            let conn = Connection::open(&db_path)?;
            conn.execute_batch(
                "
                PRAGMA foreign_keys = ON;
                CREATE TABLE workspaces (id TEXT PRIMARY KEY, name TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
                CREATE TABLE projects (id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, name TEXT NOT NULL, description TEXT NOT NULL DEFAULT '', workdir TEXT NOT NULL, instructions TEXT NOT NULL DEFAULT '', pinned INTEGER NOT NULL DEFAULT 0, archived INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
                CREATE TABLE sessions (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, quest_id TEXT, title TEXT NOT NULL, provider_id TEXT NOT NULL, model TEXT, external_session_id TEXT, status TEXT NOT NULL DEFAULT 'idle', pinned INTEGER NOT NULL DEFAULT 0, archived INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
                CREATE TABLE quests (
                    id TEXT PRIMARY KEY,
                    project_id TEXT NOT NULL,
                    title TEXT NOT NULL,
                    goal TEXT NOT NULL DEFAULT '',
                    instructions TEXT NOT NULL DEFAULT '',
                    initial_request TEXT NOT NULL DEFAULT '',
                    background TEXT NOT NULL DEFAULT '',
                    success_criteria_json TEXT NOT NULL DEFAULT '[]',
                    constraints_json TEXT NOT NULL DEFAULT '[]',
                    context_summary TEXT NOT NULL DEFAULT '',
                    context_sources_json TEXT NOT NULL DEFAULT '[]',
                    leader_session_id TEXT,
                    approved_plan_id TEXT,
                    status TEXT NOT NULL DEFAULT 'active',
                    pinned INTEGER NOT NULL DEFAULT 0,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE TABLE quest_plans (
                    id TEXT PRIMARY KEY, quest_id TEXT NOT NULL, revision INTEGER NOT NULL,
                    status TEXT NOT NULL DEFAULT 'draft', summary TEXT NOT NULL DEFAULT '',
                    party_members_json TEXT NOT NULL DEFAULT '[]', tasks_json TEXT NOT NULL DEFAULT '[]',
                    created_by_session_id TEXT, approved_at TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
                );
                CREATE TABLE quest_runs (
                    id TEXT PRIMARY KEY, quest_id TEXT NOT NULL, plan_id TEXT NOT NULL,
                    plan_revision INTEGER NOT NULL, status TEXT NOT NULL DEFAULT 'running',
                    base_commit TEXT, max_concurrency INTEGER NOT NULL DEFAULT 3,
                    max_retries INTEGER NOT NULL DEFAULT 2, leader_summary TEXT,
                    started_at TEXT NOT NULL, finished_at TEXT, updated_at TEXT NOT NULL
                );
                CREATE TABLE party_members (
                    id TEXT PRIMARY KEY, run_id TEXT NOT NULL, quest_id TEXT NOT NULL,
                    planned_member_id TEXT NOT NULL, name TEXT NOT NULL, role TEXT NOT NULL,
                    description TEXT NOT NULL DEFAULT '', provider_id TEXT, model TEXT,
                    skills_json TEXT NOT NULL DEFAULT '[]', approval_mode TEXT,
                    constraints_json TEXT NOT NULL DEFAULT '[]', session_id TEXT,
                    workdir_path TEXT, branch_name TEXT, is_worktree INTEGER NOT NULL DEFAULT 0,
                    current_task_id TEXT, current_attempt_id TEXT, status TEXT NOT NULL DEFAULT 'idle',
                    updated_at TEXT NOT NULL
                );
                CREATE TABLE quest_tasks (
                    id TEXT PRIMARY KEY, run_id TEXT NOT NULL, quest_id TEXT NOT NULL,
                    planned_task_id TEXT NOT NULL, title TEXT NOT NULL, description TEXT NOT NULL DEFAULT '',
                    assigned_party_member_id TEXT NOT NULL, depends_on_json TEXT NOT NULL DEFAULT '[]',
                    can_run_parallel INTEGER NOT NULL DEFAULT 0, acceptance_criteria_json TEXT NOT NULL DEFAULT '[]',
                    status TEXT NOT NULL DEFAULT 'pending', active_attempt_id TEXT,
                    attempt_count INTEGER NOT NULL DEFAULT 0, max_retries INTEGER NOT NULL DEFAULT 2,
                    result_summary TEXT, artifacts_json TEXT NOT NULL DEFAULT '[]',
                    progress_notes_json TEXT NOT NULL DEFAULT '[]', blocker_reason TEXT,
                    failure_kind TEXT, error TEXT, started_at TEXT, finished_at TEXT, updated_at TEXT NOT NULL
                );
                CREATE TABLE task_attempts (
                    id TEXT PRIMARY KEY, task_id TEXT NOT NULL, run_id TEXT NOT NULL,
                    party_member_id TEXT NOT NULL, session_id TEXT NOT NULL, attempt_number INTEGER NOT NULL,
                    status TEXT NOT NULL DEFAULT 'running', workdir_path TEXT, branch_name TEXT,
                    commit_sha TEXT, result_summary TEXT, error TEXT, failure_kind TEXT,
                    started_at TEXT NOT NULL, finished_at TEXT
                );
                CREATE TABLE quest_leader_events (
                    id TEXT PRIMARY KEY, run_id TEXT NOT NULL, quest_id TEXT NOT NULL,
                    kind TEXT NOT NULL, task_id TEXT, summary TEXT NOT NULL,
                    delivered INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL, delivered_at TEXT
                );
                CREATE TABLE memories (
                    id TEXT PRIMARY KEY, scope TEXT NOT NULL DEFAULT 'project', project_id TEXT,
                    category TEXT NOT NULL DEFAULT 'other', title TEXT NOT NULL, content TEXT NOT NULL,
                    tags_json TEXT NOT NULL DEFAULT '[]', source_kind TEXT NOT NULL DEFAULT 'user_explicit',
                    source_ref TEXT, approval_status TEXT NOT NULL DEFAULT 'approved', approved_at TEXT,
                    status TEXT NOT NULL DEFAULT 'active', revision INTEGER NOT NULL DEFAULT 1,
                    supersedes_id TEXT, base_revision INTEGER, pinned INTEGER NOT NULL DEFAULT 0,
                    created_at TEXT NOT NULL, updated_at TEXT NOT NULL
                );
                CREATE VIRTUAL TABLE memories_fts USING fts5(memory_id UNINDEXED, title, content, tags_text);
                INSERT INTO workspaces VALUES ('ws1', 'WS', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
                INSERT INTO projects VALUES ('p1', 'ws1', 'P1', '', '/tmp/p1', '', 0, 0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
                INSERT INTO quests VALUES ('q1', 'p1', 'Legacy Quest', 'Old goal', '', 'Old req', 'Old bg', '[]', '[]', '', '[]', NULL, 'pl1', 'paused', 0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
                INSERT INTO quest_plans VALUES ('pl1', 'q1', 1, 'approved', 'Plan v1', '[]', '[]', NULL, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
                INSERT INTO quest_runs VALUES ('r1', 'q1', 'pl1', 1, 'paused', NULL, 2, 2, 'Old summary', '2026-01-01T00:00:00Z', NULL, '2026-01-01T00:00:00Z');
                PRAGMA user_version = 6;
                ",
            )?;
        }

        let storage = Storage::open(&db_path)?;
        let q = storage.get_quest("q1")?.expect("migrated quest");
        assert_eq!(q.title, "Legacy Quest");
        assert_eq!(q.parent_quest_id, None);
        assert!(q.inherited_fields.is_empty());

        let run = storage.get_quest_run("r1")?.expect("migrated run");
        assert_eq!(run.leader_summary.as_deref(), Some("Old summary"));
        assert!(run.completion_report.is_none());
        assert!(run.failure_reason.is_none());
        assert!(storage.list_run_member_instructions("r1", true)?.is_empty());

        // Re-running migration on v7 is idempotent.
        storage.migrate()?;
        drop(storage);
        let _ = std::fs::remove_file(&db_path);
        Ok(())
    }

    #[test]
    fn reject_quest_plan_rejects_member_proposal_without_mutating_approved_plan_and_lists_all_leader_events(
    ) -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let ws = storage.create_workspace("WS")?;
        let proj = storage.create_project(&ws.id, "Proj", "", "/tmp/proj")?;
        let q = storage.create_quest_clarifying(&proj.id, "Q1", "Ship feature", "")?;
        let leader = storage.create_session(&proj.id, Some(&q.id), "Leader", "claude", None)?;
        storage.set_quest_leader_session(&q.id, &proj.id, &leader.id)?;

        let member = PlannedPartyMember {
            id: "dev-1".into(),
            name: "Dev".into(),
            role: "Developer".into(),
            description: "Builds code".into(),
            provider_id: Some("claude".into()),
            model: None,
            skills: vec![],
            approval_mode: Some(ApprovalMode::AcceptEdits),
            constraints: vec![],
        };
        let task = PlannedTask {
            id: "t1".into(),
            title: "Implement".into(),
            description: "Write code".into(),
            assigned_member_id: "dev-1".into(),
            depends_on: vec![],
            can_run_parallel: false,
            acceptance_criteria: vec!["Tests pass".into()],
        };

        let plan1 = storage.propose_quest_plan(
            &q.id,
            &proj.id,
            Some(&leader.id),
            "Plan v1".to_string(),
            vec![member],
            vec![task],
        )?;
        let (_q_appr, _p1_appr) =
            storage.approve_quest_plan(&q.id, &proj.id, &plan1.id, plan1.revision, None)?;
        let (run, _members, _tasks) =
            storage.start_quest_run(&q.id, &proj.id, &plan1.id, plan1.revision, None, 2, 1)?;

        // Propose adding a new member mid-run
        let new_member = PlannedPartyMember {
            id: "qa-1".into(),
            name: "QA".into(),
            role: "Tester".into(),
            description: "Tests code".into(),
            provider_id: Some("codex".into()),
            model: None,
            skills: vec![],
            approval_mode: Some(ApprovalMode::Plan),
            constraints: vec![],
        };
        let prop = storage.propose_party_member_change(
            &q.id,
            &proj.id,
            Some(&leader.id),
            new_member,
            "Need extra QA",
        )?;
        assert_eq!(prop.plan.status, QuestPlanStatus::Proposed);

        // Reject the proposed member plan; approved plan and Running status stay intact
        let (q_after, rejected) = storage.reject_quest_plan(&q.id, &proj.id, &prop.plan.id)?;
        assert_eq!(rejected.status, QuestPlanStatus::Rejected);
        assert_eq!(q_after.status, QuestStatus::Running);
        assert_eq!(q_after.approved_plan_id.as_deref(), Some(plan1.id.as_str()));

        // Rejecting an already-approved plan must fail
        assert!(storage
            .reject_quest_plan(&q.id, &proj.id, &plan1.id)
            .is_err());

        // Leader events: list_leader_events retains delivered events while list_pending_leader_events filters them
        let members_rt = storage.list_party_members(&run.id)?;
        storage.enqueue_member_instruction(
            &run.id,
            &members_rt[0].id,
            &proj.id,
            None,
            None,
            "Double check edge cases",
        )?;
        let pending_before = storage.list_pending_leader_events(&run.id)?;
        assert!(!pending_before.is_empty());
        let ids: Vec<String> = pending_before.iter().map(|e| e.id.clone()).collect();
        storage.mark_leader_events_delivered(&ids)?;

        assert!(storage.list_pending_leader_events(&run.id)?.is_empty());
        let all_events = storage.list_leader_events(&run.id)?;
        assert_eq!(all_events.len(), pending_before.len());
        assert!(all_events.iter().all(|e| e.delivered));
        Ok(())
    }

    #[test]
    fn approve_member_proposal_while_awaiting_completion_retires_prior_run_and_requires_explicit_approval(
    ) -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let ws = storage.create_workspace("WS")?;
        let proj = storage.create_project(&ws.id, "Proj", "", "/tmp/proj")?;
        let q = storage.create_quest_clarifying(&proj.id, "Q-AC", "Deliver feature", "")?;
        let leader = storage.create_session(&proj.id, Some(&q.id), "Leader", "claude", None)?;
        storage.set_quest_leader_session(&q.id, &proj.id, &leader.id)?;

        let dev = PlannedPartyMember {
            id: "dev-1".into(),
            name: "Dev".into(),
            role: "Developer".into(),
            description: "Implements".into(),
            provider_id: Some("claude".into()),
            model: None,
            skills: vec![],
            approval_mode: Some(ApprovalMode::AcceptEdits),
            constraints: vec![],
        };
        let t1 = PlannedTask {
            id: "t1".into(),
            title: "Build".into(),
            description: "Implement".into(),
            assigned_member_id: "dev-1".into(),
            depends_on: vec![],
            can_run_parallel: false,
            acceptance_criteria: vec!["Done".into()],
        };
        let plan1 = storage.propose_quest_plan(
            &q.id,
            &proj.id,
            Some(&leader.id),
            "Plan v1".into(),
            vec![dev],
            vec![t1],
        )?;
        storage.approve_quest_plan(&q.id, &proj.id, &plan1.id, plan1.revision, None)?;
        let (run1, _members, tasks) =
            storage.start_quest_run(&q.id, &proj.id, &plan1.id, plan1.revision, None, 1, 1)?;
        let member_sess = storage.create_session(&proj.id, Some(&q.id), "Dev", "claude", None)?;
        let (_, att, _) = storage.claim_task_attempt(
            &run1.id,
            &tasks[0].id,
            &member_sess.id,
            None,
            None,
            false,
        )?;
        storage.report_task_completion(
            &tasks[0].id,
            &proj.id,
            &member_sess.id,
            &att.id,
            "Built",
            vec![],
            None,
        )?;
        storage.finalize_task_turn(&tasks[0].id, &att.id, crate::TurnFinishOutcome::Succeeded)?;
        let awaiting_run = storage.record_leader_evaluation(
            &q.id,
            &proj.id,
            &leader.id,
            "Ready for completion",
            true,
        )?;
        assert_eq!(
            awaiting_run.status,
            crate::QuestRunStatus::AwaitingCompletion
        );

        // Party Leader proposes adding a new reviewer while AwaitingCompletion
        let prop = storage.propose_party_member_change(
            &q.id,
            &proj.id,
            Some(&leader.id),
            PlannedPartyMember {
                id: "rev-1".into(),
                name: "Reviewer".into(),
                role: "Reviewer".into(),
                description: "Verifies".into(),
                provider_id: Some("codex".into()),
                model: None,
                skills: vec![],
                approval_mode: Some(ApprovalMode::Plan),
                constraints: vec![],
            },
            "Need independent audit before clearing",
        )?;
        assert_eq!(prop.plan.status, QuestPlanStatus::Proposed);
        assert_eq!(prop.quest_status, QuestStatus::AwaitingCompletion);
        // Active run party roster must remain untouched prior to explicit approval
        assert_eq!(storage.list_party_members(&run1.id)?.len(), 1);
        // Direct transition_quest_status to Approved remains forbidden
        assert!(storage
            .transition_quest_status(&q.id, &proj.id, QuestStatus::Approved)
            .is_err());

        // Explicit user approval retires the prior AwaitingCompletion run and activates plan v2
        let (q_approved, plan2_approved) =
            storage.approve_quest_plan(&q.id, &proj.id, &prop.plan.id, prop.plan.revision, None)?;
        assert_eq!(q_approved.status, QuestStatus::Approved);
        assert_eq!(
            q_approved.approved_plan_id.as_deref(),
            Some(plan2_approved.id.as_str())
        );
        assert_eq!(plan2_approved.party_members.len(), 2);
        let prior_run = storage.get_quest_run(&run1.id)?.unwrap();
        assert_eq!(prior_run.status, crate::QuestRunStatus::Cancelled);
        Ok(())
    }

    #[test]
    fn v9_migration_migrates_legacy_read_only_sessions_to_plan() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("same-v9-mig-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir)?;
        let db_path = dir.join("same.db");

        // Create a v8 database with legacy `read_only` session_workdirs rows.
        {
            let storage = Storage::open(&db_path)?;
            let ws = storage.ensure_default_workspace()?;
            let proj = storage.create_project(&ws.id, "P", "/tmp/p", "")?;
            let s_full = storage.create_session(&proj.id, None, "Full", "claude", None)?;
            let s_none = storage.create_session(&proj.id, None, "Default", "claude", None)?;
            let s_plan = storage.create_session(&proj.id, None, "Plan", "claude", None)?;
            let s_shared = storage.create_session(&proj.id, None, "Shared", "claude", None)?;

            storage.set_session_approval_mode(&s_full.id, Some(ApprovalMode::FullAccess))?;
            storage.set_session_approval_mode(&s_plan.id, Some(ApprovalMode::Plan))?;
            storage.set_session_approval_mode(&s_shared.id, Some(ApprovalMode::FullAccess))?;

            let now = Utc::now().to_rfc3339();
            let conn = storage.conn.lock().unwrap();
            for sid in [&s_full.id, &s_none.id, &s_plan.id] {
                conn.execute(
                    "INSERT INTO session_workdirs (session_id, mode, path, is_worktree, created_at)
                     VALUES (?1, 'read_only', '/tmp/p', 0, ?2)",
                    params![sid, now],
                )?;
            }
            conn.execute(
                "INSERT INTO session_workdirs (session_id, mode, path, is_worktree, created_at)
                 VALUES (?1, 'shared', '/tmp/p', 0, ?2)",
                params![&s_shared.id, now],
            )?;
            // Also seed a legacy Quest party member bound to `s_full` with `full_access`
            // to ensure v9 downgrades `party_members.approval_mode` as well.
            conn.execute(
                "INSERT INTO quests (id, project_id, title, goal, status, created_at, updated_at)
                 VALUES ('q-v9', ?1, 'Legacy Q', 'Goal', 'running', ?2, ?2)",
                params![&proj.id, now],
            )?;
            conn.execute(
                "INSERT INTO quest_plans (id, quest_id, revision, status, summary, party_members_json, tasks_json, created_at, updated_at)
                 VALUES ('p-v9', 'q-v9', 1, 'approved', 's', '[]', '[]', ?1, ?1)",
                params![now],
            )?;
            conn.execute(
                "INSERT INTO quest_runs (id, quest_id, plan_id, plan_revision, status, max_concurrency, max_retries, started_at, updated_at)
                 VALUES ('r-v9', 'q-v9', 'p-v9', 1, 'paused', 1, 1, ?1, ?1)",
                params![now],
            )?;
            conn.execute(
                "INSERT INTO party_members (id, run_id, quest_id, planned_member_id, name, role, approval_mode, session_id, status, updated_at)
                 VALUES ('m-v9', 'r-v9', 'q-v9', 'pm-1', 'Dev', 'Developer', 'full_access', ?1, 'paused', ?2)",
                params![&s_full.id, now],
            )?;
            conn.execute_batch("PRAGMA user_version = 8;")?;
        }

        // Reopen to trigger v8 -> v9 migration.
        let reopened = Storage::open(&db_path)?;
        let projects = reopened.list_projects(&reopened.ensure_default_workspace()?.id)?;
        let sessions = reopened.list_sessions(&projects[0].id)?;
        let by_title = |title: &str| {
            sessions
                .iter()
                .find(|s| s.title == title)
                .cloned()
                .unwrap()
        };

        assert_eq!(by_title("Full").approval_mode, Some(ApprovalMode::Plan));
        assert_eq!(by_title("Default").approval_mode, Some(ApprovalMode::Plan));
        assert_eq!(by_title("Plan").approval_mode, Some(ApprovalMode::Plan));
        assert_eq!(
            by_title("Shared").approval_mode,
            Some(ApprovalMode::FullAccess)
        );
        let members = reopened.list_party_members("r-v9")?;
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].approval_mode, Some(ApprovalMode::Plan));
        for title in ["Full", "Default", "Plan", "Shared"] {
            let sw = reopened
                .get_session_workdir(&by_title(title).id)?
                .unwrap();
            assert_eq!(sw.mode, WorkdirMode::Shared);
        }

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
