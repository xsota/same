-- Schema at v8 (before c0b7c02; v9 only changed data).
CREATE TABLE agent_runs (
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

CREATE TABLE context_checkpoints (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    summary_json TEXT NOT NULL,
    covered_until_message_id TEXT,
    token_estimate INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

CREATE TABLE extension_migrations (
    extension_id TEXT NOT NULL,
    version INTEGER NOT NULL,
    applied_at TEXT NOT NULL,
    PRIMARY KEY (extension_id, version)
);

CREATE TABLE extensions (
    id TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL DEFAULT 1,
    updated_at TEXT NOT NULL
);

CREATE TABLE mcp_call_logs (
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

CREATE TABLE mcp_pending_secret_deletes (
    credential_ref TEXT PRIMARY KEY,
    created_at TEXT NOT NULL,
    ready_at TEXT NOT NULL DEFAULT '',
    state TEXT NOT NULL DEFAULT 'deleting'
);

CREATE TABLE mcp_profiles (
    id TEXT PRIMARY KEY,
    project_id TEXT,
    session_id TEXT,
    workdir TEXT NOT NULL DEFAULT '',
    read_only INTEGER NOT NULL DEFAULT 0,
    policy_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE mcp_server_assignments (
    server_id TEXT NOT NULL REFERENCES mcp_servers(id) ON DELETE CASCADE,
    scope TEXT NOT NULL,
    scope_id TEXT NOT NULL,
    enabled INTEGER,
    permission_override TEXT,
    PRIMARY KEY (server_id, scope, scope_id)
);

CREATE TABLE mcp_servers (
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

CREATE TABLE mcp_tool_rules (
    server_id TEXT NOT NULL REFERENCES mcp_servers(id) ON DELETE CASCADE,
    tool_name TEXT NOT NULL,
    permission TEXT NOT NULL DEFAULT 'allow',
    read_only_safe INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (server_id, tool_name)
);

CREATE TABLE memories (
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

CREATE VIRTUAL TABLE memories_fts USING fts5(
    memory_id UNINDEXED,
    title,
    content,
    tags_text
);

CREATE TABLE memory_consolidation_runs (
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

CREATE TABLE messages (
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

CREATE TABLE party_members (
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

CREATE TABLE projects (
    id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    workdir TEXT NOT NULL,
    instructions TEXT NOT NULL DEFAULT '',
    pinned INTEGER NOT NULL DEFAULT 0,
    archived INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    scratch INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE provider_sessions (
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

CREATE TABLE quest_leader_events (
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

CREATE TABLE quest_member_instructions (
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

CREATE TABLE quest_plans (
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

CREATE TABLE quest_questions (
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

CREATE TABLE quest_runs (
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

CREATE TABLE quest_tasks (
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

CREATE TABLE quests (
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

CREATE TABLE session_workdirs (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    mode TEXT NOT NULL DEFAULT 'shared',
    path TEXT NOT NULL,
    base_branch TEXT,
    branch_name TEXT,
    is_worktree INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

CREATE TABLE sessions (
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
    updated_at TEXT NOT NULL,
    effort TEXT,
    approval_mode TEXT,
    handoff_mode TEXT,
    handoff_cutoff_message_id TEXT,
    archived_at TEXT
);

CREATE TABLE skill_assignments (
    skill_id TEXT NOT NULL REFERENCES skills(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    enabled INTEGER NOT NULL,
    PRIMARY KEY (skill_id, project_id)
);

CREATE TABLE skill_deployments (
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

CREATE TABLE skills (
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

CREATE TABLE task_attempts (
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

CREATE TABLE workspaces (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX idx_agent_runs_session
ON agent_runs(session_id, started_at);

CREATE INDEX idx_context_checkpoints_session
ON context_checkpoints(session_id, created_at);

CREATE INDEX idx_mcp_assignments_scope
ON mcp_server_assignments(scope, scope_id);

CREATE INDEX idx_mcp_call_logs_server
ON mcp_call_logs(server_id, created_at DESC);

CREATE INDEX idx_mcp_call_logs_session
ON mcp_call_logs(session_id, created_at DESC);

CREATE INDEX idx_mcp_servers_scope
ON mcp_servers(scope, scope_id);

CREATE INDEX idx_mem_consolidation_runs_lookup
ON memory_consolidation_runs(project_id, session_id, created_at DESC);

CREATE INDEX idx_memories_scope_project_status
ON memories(scope, project_id, status, pinned DESC, updated_at DESC);

CREATE INDEX idx_memories_supersedes
ON memories(supersedes_id);

CREATE INDEX idx_messages_session ON messages(session_id, created_at);

CREATE INDEX idx_party_members_run
ON party_members(run_id);

CREATE INDEX idx_party_members_session
ON party_members(session_id);

CREATE INDEX idx_projects_workspace ON projects(workspace_id);

CREATE INDEX idx_provider_sessions_lookup
ON provider_sessions(session_id, provider_id, status);

CREATE INDEX idx_quest_leader_events_run_pending
ON quest_leader_events(run_id, delivered, created_at ASC);

CREATE INDEX idx_quest_member_instructions_pending
ON quest_member_instructions(run_id, party_member_id, delivered, created_at ASC);

CREATE INDEX idx_quest_plans_quest_rev
ON quest_plans(quest_id, revision DESC);

CREATE INDEX idx_quest_questions_quest
ON quest_questions(quest_id, created_at ASC);

CREATE INDEX idx_quest_runs_quest_started
ON quest_runs(quest_id, started_at DESC);

CREATE INDEX idx_quest_tasks_run
ON quest_tasks(run_id);

CREATE INDEX idx_quests_parent
ON quests(parent_quest_id);

CREATE INDEX idx_quests_project ON quests(project_id);

CREATE INDEX idx_session_workdirs_path
ON session_workdirs(path);

CREATE INDEX idx_sessions_active
ON sessions(archived, status, updated_at);

CREATE INDEX idx_sessions_project ON sessions(project_id);

CREATE INDEX idx_sessions_project_list
ON sessions(project_id, archived, pinned DESC, updated_at DESC);

CREATE INDEX idx_skill_assignments_project ON skill_assignments(project_id);

CREATE INDEX idx_skill_deployments_provider ON skill_deployments(provider_id, project_id);

CREATE INDEX idx_skill_deployments_target
ON skill_deployments(provider_id, project_id, execution_target);

CREATE INDEX idx_skills_scope_project ON skills(scope, project_id);

CREATE INDEX idx_task_attempts_session
ON task_attempts(session_id, status);

CREATE INDEX idx_task_attempts_task
ON task_attempts(task_id, attempt_number ASC);

CREATE TRIGGER trg_memories_after_delete
AFTER DELETE ON memories
BEGIN
    DELETE FROM memories_fts WHERE memory_id = OLD.id;
END;

PRAGMA user_version = 8;
