CREATE TABLE sessions_new (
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
    updated_at TEXT NOT NULL,
    effort TEXT,
    approval_mode TEXT,
    handoff_mode TEXT,
    handoff_cutoff_message_id TEXT,
    archived_at TEXT
);
