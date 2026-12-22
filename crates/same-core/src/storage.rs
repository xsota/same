use crate::consolidation::ConsolidationRunRecord;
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
    Project, ProviderSession, ProviderSessionStatus, Session, SessionStatus, SessionWorkdir,
    StructuredContext, ToolCallRecord, WorkdirMode, Workspace,
};
use crate::skills::{
    Skill, SkillAssignment, SkillDeployment, SkillDeploymentMethod, SkillDeploymentStatus,
    SkillScope, SkillSourceType,
};
use crate::storage_extensions::{migrate_extensions, SessionGroupHooks, StorageExtensions};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// Updates a session's group without changing its activity timestamp.
pub fn set_session_group_tx(
    tx: &rusqlite::Transaction<'_>,
    session_id: &str,
    group_id: Option<&str>,
) -> Result<()> {
    tx.execute(
        "UPDATE sessions SET quest_id = ?2 WHERE id = ?1",
        params![session_id, group_id],
    )?;
    Ok(())
}

struct ForeignKeysGuard<'a> {
    conn: &'a mut Connection,
    previous: Option<bool>,
}

impl<'a> ForeignKeysGuard<'a> {
    fn disable(conn: &'a mut Connection) -> Result<Self> {
        let previous = conn.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
        conn.pragma_update(None, "foreign_keys", false)?;
        Ok(Self {
            conn,
            previous: Some(previous),
        })
    }

    fn restore(&mut self) -> Result<()> {
        if let Some(previous) = self.previous {
            self.conn.pragma_update(None, "foreign_keys", previous)?;
            self.previous = None;
        }
        Ok(())
    }
}

impl Drop for ForeignKeysGuard<'_> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

/// Remove legacy foreign keys from sessions to extension-owned tables.
fn migrate_session_groups(conn: &mut Connection) -> Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version >= 10 {
        return Ok(());
    }

    // SQLite ignores changes to this setting inside a transaction. Leaving it
    // enabled during the rebuild would cascade through all session children.
    let mut guard = ForeignKeysGuard::disable(conn)?;
    {
        let tx = guard
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version >= 10 {
            tx.rollback()?;
            return guard.restore();
        }
        let needs_rebuild = tx
            .prepare(
                r#"SELECT 1 FROM pragma_foreign_key_list('sessions') WHERE "table" != 'projects'"#,
            )?
            .exists([])?;
        if needs_rebuild {
            let indexes = tx
                .prepare("SELECT sql FROM sqlite_schema WHERE type = 'index' AND tbl_name = 'sessions' AND sql IS NOT NULL")?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            tx.execute_batch(include_str!("rebuild_sessions.sql"))?;
            let columns = tx.prepare(
                r#"SELECT '"' || replace(name, '"', '""') || '"' FROM pragma_table_info('sessions_new')
                 WHERE name IN (SELECT name FROM pragma_table_info('sessions'))
                 ORDER BY cid"#,
            )?.query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?.join(", ");
            tx.execute_batch(&format!(
                "INSERT INTO sessions_new ({columns}) SELECT {columns} FROM sessions;
                 DROP TABLE sessions;
                 ALTER TABLE sessions_new RENAME TO sessions;"
            ))?;
            for index in indexes {
                tx.execute_batch(&index)?;
            }
            anyhow::ensure!(
                !tx.prepare("PRAGMA foreign_key_check")?.exists([])?,
                "Foreign key violation after rebuilding sessions"
            );
        }
        tx.pragma_update(None, "user_version", 10)?;
        tx.commit()?;
    }
    guard.restore()
}

fn migrate_extensions_v11(conn: &mut Connection) -> Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version >= 11 {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let current_ver: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if current_ver < 11 {
        tx.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS installed_extensions (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                version TEXT NOT NULL,
                manifest_toml TEXT NOT NULL,
                package_dir TEXT NOT NULL,
                sha256 TEXT NOT NULL,
                runtime_status TEXT NOT NULL DEFAULT 'disabled',
                fault_reason TEXT,
                installed_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                previous_version TEXT,
                previous_backup_dir TEXT
            );

            CREATE TABLE IF NOT EXISTS extension_capabilities (
                extension_id TEXT NOT NULL,
                capability TEXT NOT NULL,
                scope TEXT NOT NULL DEFAULT '',
                granted INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (extension_id, capability, scope)
            );

            CREATE TABLE IF NOT EXISTS extension_kv (
                extension_id TEXT NOT NULL,
                key TEXT NOT NULL,
                value BLOB NOT NULL,
                byte_size INTEGER NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (extension_id, key)
            );
            CREATE INDEX IF NOT EXISTS idx_extension_kv_ext ON extension_kv(extension_id);

            CREATE TABLE IF NOT EXISTS extension_settings (
                extension_id TEXT NOT NULL,
                key TEXT NOT NULL,
                value_json TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (extension_id, key)
            );

            CREATE TABLE IF NOT EXISTS extension_logs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                extension_id TEXT NOT NULL,
                level TEXT NOT NULL,
                message TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_extension_logs_ext ON extension_logs(extension_id, id DESC);

            PRAGMA user_version = 11;
            ",
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub struct Storage {
    pub(crate) conn: Mutex<Connection>,
    pub(crate) group_hooks: Vec<Arc<dyn SessionGroupHooks>>,
}

impl Storage {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with(path, StorageExtensions::default())
    }

    /// Opens storage with the supplied extension schemas and session group hooks.
    pub fn open_with(path: &Path, extensions: StorageExtensions<'_>) -> Result<Self> {
        let conn = Connection::open(path)
            .with_context(|| format!("Failed to open SQLite DB at {}", path.display()))?;
        conn.execute_batch(
            "PRAGMA busy_timeout = 5000;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA cache_size = -16000;
             PRAGMA foreign_keys = ON;",
        )?;
        Self::initialize(conn, extensions)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::open_in_memory_with(StorageExtensions::default())
    }

    /// Opens temporary in-memory storage with the supplied extensions.
    pub fn open_in_memory_with(extensions: StorageExtensions<'_>) -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        Self::initialize(conn, extensions)
    }

    fn initialize(conn: Connection, extensions: StorageExtensions<'_>) -> Result<Self> {
        let storage = Self {
            conn: Mutex::new(conn),
            group_hooks: extensions.group_hooks,
        };
        storage.migrate()?;
        migrate_extensions(&mut storage.conn.lock().unwrap(), extensions.schemas)?;
        if !storage.group_hooks.is_empty() {
            storage.with_tx(rusqlite::TransactionBehavior::Immediate, |tx| {
                for hook in &storage.group_hooks {
                    hook.clear_missing_session_groups(tx)?;
                }
                Ok(())
            })?;
        }
        Ok(storage)
    }

    /// Runs a callback with the SQLite connection locked. The callback must
    /// use the supplied connection for database access.
    pub fn with_conn<R>(&self, f: impl FnOnce(&Connection) -> Result<R>) -> Result<R> {
        f(&self.conn.lock().unwrap())
    }

    /// Runs a callback in a transaction, committing on success. Use the
    /// supplied transaction for database access inside the callback.
    pub fn with_tx<R>(
        &self,
        behavior: rusqlite::TransactionBehavior,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<R>,
    ) -> Result<R> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(behavior)?;
        let value = f(&tx)?;
        tx.commit()?;
        Ok(value)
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

            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                quest_id TEXT,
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
        if user_version < 8 {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let current_ver: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if current_ver < 8 {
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

                    ",
                )?;
                if tx
                    .prepare("SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'party_members'")?
                    .exists([])?
                {
                    tx.execute_batch(
                        "UPDATE party_members
                    SET approval_mode = 'plan'
                    WHERE session_id IN (SELECT session_id FROM session_workdirs WHERE mode = 'read_only')
                      AND (approval_mode IS NULL OR approval_mode != 'plan');",
                    )?;
                }
                tx.execute_batch(
                    "
                    UPDATE session_workdirs
                    SET mode = 'shared'
                    WHERE mode = 'read_only';

                    PRAGMA user_version = 9;
                    ",
                )?;
            }
            tx.commit()?;
        }
        // Retention records when sessions were archived.
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for (table, col, def) in [
            ("sessions", "archived_at", "TEXT"),
            // The built-in "No project" row (see `ensure_scratch_project`).
            ("projects", "scratch", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            let exists = tx
                .prepare(&format!(
                    "SELECT 1 FROM pragma_table_info('{table}') WHERE name = '{col}'"
                ))?
                .exists([])?;
            if !exists {
                tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {def};"))?;
            }
        }
        tx.commit()?;
        migrate_session_groups(&mut conn)?;
        migrate_extensions_v11(&mut conn)?;
        crate::chat_inline_state::ensure_schema(&conn)?;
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
                    for hook in &self.group_hooks {
                        hook.rebase_scratch_paths(&tx, &id, &old_root, &workdir_str)?;
                    }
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
        for (sid, path, group_id) in rows {
            let path = crate::paths::simplify_path(&path);
            let rebased = if old_root != new_root {
                crate::scratch::rebase_scratch_path(&path, old_root, new_root)
                    .unwrap_or_else(|| path.clone())
            } else {
                path.clone()
            };
            let fixed = if Path::new(&rebased) == new_root_path {
                let dir = crate::scratch::scratch_workdir(new_root_path, &sid, group_id.as_deref());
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

    pub fn create_session(
        &self,
        project_id: &str,
        group_id: Option<&str>,
        title: &str,
        provider_id: &str,
        model: Option<&str>,
    ) -> Result<Session> {
        let now = Utc::now();
        let session = Session {
            id: Uuid::new_v4().to_string(),
            project_id: project_id.to_string(),
            group_id: group_id.map(str::to_string),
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
                session.group_id,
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
                group_id: r.get(2)?,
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
                    group_id: r.get(2)?,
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

    pub fn list_group_session_ids(&self, group_id: &str) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id FROM sessions WHERE quest_id = ?1")?;
        let rows = stmt.query_map(params![group_id], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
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
                group_id: r.get(2)?,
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

    /// Optimistic compare-and-swap update of the disk-derived metadata of a skill
    /// (`description`, `content_hash`, `updated_at`) only.
    ///
    /// The row is updated only if its `path` and `content_hash` still match the values
    /// observed when the disk scan started, so concurrent rename/move/toggle/save
    /// operations are never clobbered. Returns `true` when a row was updated.
    pub fn update_skill_disk_metadata(
        &self,
        skill_id: &str,
        expected_path: &str,
        expected_content_hash: &str,
        description: &str,
        content_hash: &str,
        updated_at: DateTime<Utc>,
    ) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE skills SET
                description = ?4,
                content_hash = ?5,
                updated_at = ?6
             WHERE id = ?1 AND path = ?2 AND content_hash = ?3",
            params![
                skill_id,
                expected_path,
                expected_content_hash,
                description,
                content_hash,
                updated_at.to_rfc3339(),
            ],
        )?;
        Ok(changed > 0)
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
}
