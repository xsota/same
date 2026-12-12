use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection};
use same_core::*;
use same_ext_quest::*;
use same_ext_quest::{QuestCrud, QuestRuntimeStore, QuestStore};
use std::path::{Path, PathBuf};
use uuid::Uuid;
#[test]
fn scratch_workdirs_follow_a_moved_data_dir() -> Result<()> {
    let storage = Storage::open_in_memory_with(same_ext_quest::storage_extensions())?;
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
    storage.with_conn(|conn| {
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
        Ok(())
    })?;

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
    let member_path: String = storage.with_conn(|conn| {
        Ok(conn.query_row(
            "SELECT workdir_path FROM party_members WHERE id = 'pm1'",
            [],
            |r| r.get(0),
        )?)
    })?;
    assert_eq!(PathBuf::from(member_path), quest_dir);
    Ok(())
}

#[test]
fn test_storage_hierarchy_crud() -> Result<()> {
    let storage = Storage::open_in_memory_with(same_ext_quest::storage_extensions())?;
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
    let storage = Storage::open_in_memory_with(same_ext_quest::storage_extensions())?;
    let ws = storage.ensure_default_workspace()?;
    let project = storage.ensure_project_for_path(&ws.id, &PathBuf::from("/tmp/same-reset"))?;
    let quest = storage.create_quest(&project.id, "Q", "")?;
    let s1 = storage.create_session(&project.id, Some(&quest.id), "a", "opencode", None)?;
    let s2 = storage.create_session(&project.id, None, "b", "opencode", None)?;
    storage.update_session_meta(&s1.id, None, None, None, None, Some(SessionStatus::Running))?;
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

    assert_eq!(storage.quest_session_ids(&quest.id)?, vec![s1.id.clone()]);
    storage.delete_quest(&quest.id)?;
    assert!(storage.quest_session_ids(&quest.id)?.is_empty());
    assert!(storage.list_quests(&project.id)?.is_empty());
    // The session survives with its quest link cleared.
    assert_eq!(storage.get_session(&s1.id)?.unwrap().group_id, None);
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

    let storage = Storage::open_with(&db_path, same_ext_quest::storage_extensions())?;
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
    drop(storage);
    drop(Storage::open_with(
        &db_path,
        same_ext_quest::storage_extensions(),
    )?);
    let _ = std::fs::remove_file(&db_path);
    Ok(())
}

#[test]
fn reject_quest_plan_rejects_member_proposal_without_mutating_approved_plan_and_lists_all_leader_events(
) -> Result<()> {
    let storage = Storage::open_in_memory_with(same_ext_quest::storage_extensions())?;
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
    let storage = Storage::open_in_memory_with(same_ext_quest::storage_extensions())?;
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
    let (_, att, _) =
        storage.claim_task_attempt(&run1.id, &tasks[0].id, &member_sess.id, None, None, false)?;
    storage.report_task_completion(
        &tasks[0].id,
        &proj.id,
        &member_sess.id,
        &att.id,
        "Built",
        vec![],
        None,
    )?;
    storage.finalize_task_turn(
        &tasks[0].id,
        &att.id,
        same_ext_quest::TurnFinishOutcome::Succeeded,
    )?;
    let awaiting_run = storage.record_leader_evaluation(
        &q.id,
        &proj.id,
        &leader.id,
        "Ready for completion",
        true,
    )?;
    assert_eq!(
        awaiting_run.status,
        same_ext_quest::QuestRunStatus::AwaitingCompletion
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
    assert_eq!(prior_run.status, same_ext_quest::QuestRunStatus::Cancelled);
    Ok(())
}

#[test]
fn v9_migration_migrates_legacy_read_only_sessions_to_plan() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("same-v9-mig-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let db_path = dir.join("same.db");

    // Create a v8 database with legacy `read_only` session_workdirs rows.
    {
        let storage = Storage::open_with(&db_path, same_ext_quest::storage_extensions())?;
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
        storage.with_conn(|conn| {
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
            Ok(())
            })?;
    }

    // Reopen to trigger v8 -> v9 migration.
    let reopened = Storage::open_with(&db_path, same_ext_quest::storage_extensions())?;
    let projects = reopened.list_projects(&reopened.ensure_default_workspace()?.id)?;
    let sessions = reopened.list_sessions(&projects[0].id)?;
    let by_title = |title: &str| sessions.iter().find(|s| s.title == title).cloned().unwrap();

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
        let sw = reopened.get_session_workdir(&by_title(title).id)?.unwrap();
        assert_eq!(sw.mode, WorkdirMode::Shared);
    }

    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn deleting_quests_rolls_back_session_detachment_on_error() -> Result<()> {
    let storage = Storage::open_in_memory_with(storage_extensions())?;
    let workspace = storage.create_workspace("Workspace")?;
    let project = storage.create_project(&workspace.id, "Project", "/tmp/same-t7", "")?;
    let first = storage.create_quest(&project.id, "First", "")?;
    let second = storage.create_quest(&project.id, "Second", "")?;
    let a = storage.create_session(&project.id, Some(&first.id), "A", "codex", None)?;
    let b = storage.create_session(&project.id, Some(&second.id), "B", "codex", None)?;
    storage.with_conn(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER reject_second_quest_delete BEFORE DELETE ON quests
             WHEN OLD.title = 'Second'
             BEGIN SELECT RAISE(ABORT, 'simulated delete failure'); END;",
        )?;
        Ok(())
    })?;

    assert!(storage.delete_quests(&[&first.id, &second.id]).is_err());
    assert!(storage.get_quest(&first.id)?.is_some());
    assert!(storage.get_quest(&second.id)?.is_some());
    assert_eq!(storage.get_session(&a.id)?.unwrap().group_id, a.group_id);
    assert_eq!(storage.get_session(&b.id)?.unwrap().group_id, b.group_id);

    storage.with_conn(|conn| {
        conn.execute_batch("DROP TRIGGER reject_second_quest_delete")?;
        Ok(())
    })?;
    storage.delete_quests(&[&first.id, &second.id])?;
    assert!(storage.list_quests(&project.id)?.is_empty());
    assert!(storage.get_session(&a.id)?.unwrap().group_id.is_none());
    assert!(storage.get_session(&b.id)?.unwrap().group_id.is_none());
    Ok(())
}

#[test]
fn startup_repairs_orphans_for_standalone_retention_and_restore() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("same-orphan-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let db_path = dir.join("same.db");
    let (project, orphan, linked, live_quest) = {
        let storage = Storage::open_with(&db_path, storage_extensions())?;
        let workspace = storage.create_workspace("Workspace")?;
        let project = storage.create_project(&workspace.id, "Project", "/tmp/same-t7", "")?;
        let deleted = storage.create_quest(&project.id, "Deleted", "")?;
        let live = storage.create_quest(&project.id, "Live", "")?;
        let orphan =
            storage.create_session(&project.id, Some(&deleted.id), "Orphan", "codex", None)?;
        let linked =
            storage.create_session(&project.id, Some(&live.id), "Linked", "codex", None)?;
        storage.set_extension_enabled(QUEST_EXTENSION_ID, false)?;
        storage.with_conn(|conn| {
            conn.execute("DELETE FROM quests WHERE id = ?1", [&deleted.id])?;
            // Simulate a pre-trigger / externally corrupted dangling link to verify startup repair.
            conn.execute_batch("DROP TRIGGER IF EXISTS trg_sessions_before_update_check_quest;")?;
            conn.execute(
                "UPDATE sessions SET quest_id = ?1 WHERE id = ?2",
                [&deleted.id, &orphan.id],
            )?;
            Ok(())
        })?;
        assert!(storage.get_session(&orphan.id)?.unwrap().group_id.is_some());
        (project, orphan, linked, live)
    };

    let storage = Storage::open_with(&db_path, storage_extensions())?;
    assert!(!storage.is_extension_enabled(QUEST_EXTENSION_ID)?);
    let visible = storage.list_sessions(&project.id)?;
    let repaired = visible
        .iter()
        .find(|session| session.id == orphan.id)
        .unwrap();
    assert!(repaired.group_id.is_none());
    assert_eq!(repaired.updated_at, orphan.updated_at);
    assert_eq!(
        storage
            .get_session(&linked.id)?
            .unwrap()
            .group_id
            .as_deref(),
        Some(live_quest.id.as_str())
    );
    let json = serde_json::to_value(repaired)?;
    assert!(json.get("quest_id").unwrap().is_null());

    let now = Utc::now() + chrono::Duration::days(3);
    let report = storage.apply_retention(now, Some(1), &[], false)?;
    assert_eq!(report.newly_archived_session_ids, vec![orphan.id.clone()]);
    assert!(storage
        .list_archived()?
        .iter()
        .any(|item| { item.kind == ArchivedKind::Session && item.id == orphan.id }));
    storage.restore_session(&orphan.id, now)?;
    assert!(!storage.get_session(&orphan.id)?.unwrap().archived);
    drop(storage);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
