INSERT INTO workspaces (id, name, created_at, updated_at) VALUES ('ws', 'Workspace', '2026-01-01', '2026-01-02');
INSERT INTO projects (id, workspace_id, name, workdir, created_at, updated_at)
VALUES ('proj', 'ws', 'Project', 'fixture/project', '2026-01-01', '2026-01-02');
INSERT INTO quests (id, project_id, title, goal, status, created_at, updated_at)
VALUES ('q', 'proj', 'Quest', 'Preserve data', 'running', '2026-01-01', '2026-01-02');
INSERT INTO sessions (id, project_id, quest_id, title, provider_id, approval_mode, created_at, updated_at)
VALUES ('leader', 'proj', 'q', 'Leader', 'codex', 'plan', '2026-01-01', '2026-01-02'),
       ('member', 'proj', 'q', 'Member', 'codex', 'full_access', '2026-01-01', '2026-01-03'),
       ('solo', 'proj', NULL, 'Standalone', 'codex', 'ask', '2026-01-01', '2026-01-04');
UPDATE sessions SET archived = 1, archived_at = '2026-01-04' WHERE id = 'solo';
UPDATE quests SET leader_session_id = 'leader', approved_plan_id = 'plan' WHERE id = 'q';
INSERT INTO quest_plans (id, quest_id, revision, status, summary, created_by_session_id, created_at, updated_at)
VALUES ('plan', 'q', 1, 'approved', 'Plan summary', 'leader', '2026-01-01', '2026-01-02');
INSERT INTO quest_questions (id, quest_id, question, asked_by_session_id, created_at)
VALUES ('question', 'q', 'Proceed?', 'leader', '2026-01-01');
INSERT INTO quest_runs (id, quest_id, plan_id, plan_revision, status, started_at, updated_at)
VALUES ('run', 'q', 'plan', 1, 'paused', '2026-01-01', '2026-01-02');
INSERT INTO party_members (id, run_id, quest_id, planned_member_id, name, role, session_id, approval_mode, updated_at)
VALUES ('dev', 'run', 'q', 'planned-dev', 'Developer', 'developer', 'member', 'full_access', '2026-01-02');
INSERT INTO quest_tasks (id, run_id, quest_id, planned_task_id, title, assigned_party_member_id, active_attempt_id, attempt_count, started_at, updated_at)
VALUES ('task', 'run', 'q', 'planned-task', 'Task', 'dev', 'attempt', 1, '2026-01-01', '2026-01-02');
INSERT INTO task_attempts (id, task_id, run_id, party_member_id, session_id, attempt_number, started_at)
VALUES ('attempt', 'task', 'run', 'dev', 'member', 1, '2026-01-02');
INSERT INTO quest_leader_events (id, run_id, quest_id, kind, task_id, summary, created_at)
VALUES ('event', 'run', 'q', 'task_completed', 'task', 'Task completed', '2026-01-02');
INSERT INTO quest_member_instructions (id, run_id, quest_id, party_member_id, task_id, content, created_at)
VALUES ('instruction', 'run', 'q', 'dev', 'task', 'Keep the data', '2026-01-02');
INSERT INTO memories (id, project_id, title, content, source_kind, source_ref, created_at, updated_at)
VALUES ('memory', 'proj', 'Finding', 'Quest outcome', 'quest_extracted', 'quest:q', '2026-01-01', '2026-01-02');
INSERT INTO extensions (id, enabled, updated_at) VALUES ('same.quest', 0, '2026-01-02');
INSERT INTO extension_migrations (extension_id, version, applied_at) VALUES ('same.quest', 1, '2026-01-01');

INSERT INTO messages (id, session_id, role, content, created_at)
VALUES ('msg', 'member', 'user', 'Hello', '2026-01-01');
INSERT INTO session_workdirs (session_id, mode, path, created_at)
VALUES ('member', 'read_only', 'fixture/workdir', '2026-01-01');
INSERT INTO provider_sessions (id, session_id, provider_id, external_session_id, created_at, last_used_at)
VALUES ('provider-session', 'member', 'codex', 'external', '2026-01-01', '2026-01-02');
INSERT INTO agent_runs (id, session_id, provider_session_id, provider_id, started_at)
VALUES ('agent-run', 'member', 'provider-session', 'codex', '2026-01-01');
INSERT INTO context_checkpoints (id, session_id, summary_json, covered_until_message_id, created_at)
VALUES ('checkpoint', 'member', '{}', 'msg', '2026-01-01');
INSERT INTO memory_consolidation_runs (id, project_id, session_id, provider_id, summary, created_at)
VALUES ('consolidation', 'proj', 'member', 'codex', 'quest:q', '2026-01-02');
