use rusqlite::Connection;
use same_core::{ApprovalMode, EventBus, ExtensionKind, SameEvent, Storage};
use same_ext_quest::{
    LeaderEventKind, PartyMemberStatus, PlannedPartyMember, PlannedTask, QuestRunStatus,
    QuestStatus, QuestTaskStatus, TaskAttemptStatus, QUEST_EXTENSION_ID,
};
use same_ext_quest::{QuestCrud, QuestRuntimeStore};
use std::path::PathBuf;
use uuid::Uuid;

fn temp_db_path(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("same-ext-test-{label}-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("same.db")
}

fn make_approved_quest_with_run(
    storage: &Storage,
    title: &str,
) -> (String, String, String, String, String, String) {
    let ws = storage.create_workspace("WS").unwrap();
    let proj = storage
        .create_project(&ws.id, "Proj", "/tmp/proj", "")
        .unwrap();
    let leader = storage
        .create_session(&proj.id, None, "Leader", "claude", None)
        .unwrap();
    let quest = storage
        .create_quest_clarifying(&proj.id, title, "Build extension foundation", "")
        .unwrap();
    storage
        .set_quest_leader_session(&quest.id, &proj.id, &leader.id)
        .unwrap();

    let members = vec![PlannedPartyMember {
        id: "dev-1".into(),
        name: "Core Dev".into(),
        role: "developer".into(),
        description: "Core implementation".into(),
        provider_id: Some("claude".into()),
        model: Some("sonnet".into()),
        skills: vec![],
        approval_mode: Some(ApprovalMode::AcceptEdits),
        constraints: vec![],
    }];
    let tasks = vec![PlannedTask {
        id: "t1".into(),
        title: "Implement foundation".into(),
        description: "Write code".into(),
        assigned_member_id: "dev-1".into(),
        depends_on: vec![],
        can_run_parallel: false,
        acceptance_criteria: vec!["Tests pass".into()],
    }];

    let plan = storage
        .propose_quest_plan(
            &quest.id,
            &proj.id,
            Some(&leader.id),
            "Plan".into(),
            members,
            tasks,
        )
        .unwrap();
    storage
        .approve_quest_plan(&quest.id, &proj.id, &plan.id, plan.revision, None)
        .unwrap();

    let (run, _run_members, run_tasks) = storage
        .start_quest_run(&quest.id, &proj.id, &plan.id, plan.revision, None, 2, 2)
        .unwrap();
    let member_session = storage
        .create_session(&proj.id, Some(&quest.id), "Dev Session", "claude", None)
        .unwrap();

    let task = &run_tasks[0];
    let (_updated_task, attempt, _updated_member) = storage
        .claim_task_attempt(
            &run.id,
            &task.id,
            &member_session.id,
            Some("/tmp/wt-dev-1".into()),
            Some("quest/dev-1".into()),
            true,
        )
        .unwrap();

    (
        proj.id,
        quest.id,
        leader.id,
        run.id,
        member_session.id,
        attempt.id,
    )
}

#[test]
fn upgrading_existing_v7_db_keeps_quest_enabled_and_data_unchanged() {
    let db_path = temp_db_path("v7-upgrade");
    let (_proj_id, quest_id, leader_id, run_id, member_session_id, _attempt_id) = {
        let storage = Storage::open_with(&db_path, same_ext_quest::storage_extensions()).unwrap();
        make_approved_quest_with_run(&storage, "Existing v7 Quest")
    };

    // Simulate a pre-v8 database on disk: remove v8 tables and reset PRAGMA user_version = 7.
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "DROP TABLE IF EXISTS extensions;
             DROP TABLE IF EXISTS extension_migrations;
             PRAGMA user_version = 7;",
        )
        .unwrap();
    }

    // Reopen through Storage::open, which executes the v7 -> v8 migration.
    let storage = Storage::open_with(&db_path, same_ext_quest::storage_extensions()).unwrap();
    let registry = same_ext_quest::extension_registry();

    assert!(storage.is_extension_enabled(QUEST_EXTENSION_ID).unwrap());
    assert!(registry.is_enabled(&storage, QUEST_EXTENSION_ID).unwrap());

    // Verify user_version is 8 and extension_migrations has ('same.quest', 1).
    {
        let conn = Connection::open(&db_path).unwrap();
        let ver: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert!(ver >= 8, "expected user_version >= 8, got {ver}");
        let mig_ver: i64 = conn
            .query_row(
                "SELECT version FROM extension_migrations WHERE extension_id = ?1",
                [QUEST_EXTENSION_ID],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(mig_ver, 1);
    }

    // Verify existing Quest, Run, Party Member, and Session data are completely intact.
    let quest = storage.get_quest(&quest_id).unwrap().expect("quest intact");
    assert_eq!(quest.title, "Existing v7 Quest");
    assert_eq!(quest.leader_session_id.as_deref(), Some(leader_id.as_str()));

    let run = storage.get_quest_run(&run_id).unwrap().expect("run intact");
    assert_eq!(run.status, QuestRunStatus::Running);

    let member_session = storage
        .get_session(&member_session_id)
        .unwrap()
        .expect("member session intact");
    assert_eq!(member_session.group_id.as_deref(), Some(quest_id.as_str()));

    let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn disabled_state_persists_across_restart_and_emits_lifecycle_events() {
    let db_path = temp_db_path("persist-disabled");
    let registry = same_ext_quest::extension_registry();
    let events = EventBus::new(16);
    let mut rx = events.subscribe();

    {
        let storage = Storage::open_with(&db_path, same_ext_quest::storage_extensions()).unwrap();
        assert!(registry.is_enabled(&storage, QUEST_EXTENSION_ID).unwrap());

        let entries = registry.list(&storage).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].descriptor.id.as_str(), QUEST_EXTENSION_ID);
        assert_eq!(entries[0].descriptor.kind, ExtensionKind::Native);
        assert!(entries[0].enabled);

        // Disable same.quest and verify event emission.
        registry
            .set_enabled(&storage, Some(&events), QUEST_EXTENSION_ID, false)
            .unwrap();
        let ev = rx.try_recv().expect("expected ExtensionStateChanged event");
        assert!(matches!(
            ev,
            SameEvent::ExtensionStateChanged {
                ref extension_id,
                enabled: false
            } if extension_id == QUEST_EXTENSION_ID
        ));

        // Unknown extension IDs must fail-closed on read and fail on write.
        assert!(!storage.is_extension_enabled("thirdparty.unknown").unwrap());
        assert!(!registry.is_enabled(&storage, "thirdparty.unknown").unwrap());
        assert!(registry
            .set_enabled(&storage, Some(&events), "thirdparty.unknown", true)
            .is_err());
    }

    // Reopen DB (simulating application restart + Storage::migrate re-run).
    {
        let storage = Storage::open_with(&db_path, same_ext_quest::storage_extensions()).unwrap();
        assert!(!storage.is_extension_enabled(QUEST_EXTENSION_ID).unwrap());
        assert!(!registry.is_enabled(&storage, QUEST_EXTENSION_ID).unwrap());
        let entries = registry.list(&storage).unwrap();
        assert!(!entries[0].enabled);

        // Re-enable and verify event + persistence.
        registry
            .set_enabled(&storage, Some(&events), QUEST_EXTENSION_ID, true)
            .unwrap();
        let ev = rx.try_recv().expect("expected ExtensionStateChanged event");
        assert!(matches!(
            ev,
            SameEvent::ExtensionStateChanged {
                ref extension_id,
                enabled: true
            } if extension_id == QUEST_EXTENSION_ID
        ));
    }

    {
        let storage = Storage::open_with(&db_path, same_ext_quest::storage_extensions()).unwrap();
        assert!(storage.is_extension_enabled(QUEST_EXTENSION_ID).unwrap());
        assert!(registry.is_enabled(&storage, QUEST_EXTENSION_ID).unwrap());
    }

    let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn pause_all_active_quest_runs_for_disable_pauses_running_and_pausing_without_data_loss() {
    let storage = Storage::open_in_memory_with(same_ext_quest::storage_extensions()).unwrap();

    // Quest 1: actively Running with an active member attempt.
    let (_p1, q1_id, leader1_id, run1_id, member1_sess_id, attempt1_id) =
        make_approved_quest_with_run(&storage, "Running Quest");

    // Quest 2: already in Pausing state (must not remain stranded in Pausing).
    let (p2, q2_id, leader2_id, run2_id, member2_sess_id, _attempt2_id) =
        make_approved_quest_with_run(&storage, "Pausing Quest");
    storage.request_pause_quest_run(&run2_id, &p2).unwrap();
    assert_eq!(
        storage.get_quest_run(&run2_id).unwrap().unwrap().status,
        QuestRunStatus::Pausing
    );

    let report = storage.pause_all_active_quest_runs_for_disable().unwrap();
    assert_eq!(report.paused_runs_count, 2);
    assert_eq!(report.interrupted_tasks_count, 2);
    assert_eq!(report.interrupted_attempts_count, 2);

    // Both active Party Member sessions AND both Party Leader sessions must be returned for cancellation.
    for expected_sid in [&member1_sess_id, &member2_sess_id, &leader1_id, &leader2_id] {
        assert!(
            report.session_ids_to_cancel.contains(expected_sid),
            "expected session {:?} in {:?}",
            expected_sid,
            report.session_ids_to_cancel
        );
    }

    // Both runs are Paused (zero Pausing stranding).
    assert_eq!(
        storage.get_quest_run(&run1_id).unwrap().unwrap().status,
        QuestRunStatus::Paused
    );
    assert_eq!(
        storage.get_quest_run(&run2_id).unwrap().unwrap().status,
        QuestRunStatus::Paused
    );

    // Parent quests are Paused, never deleted.
    assert_eq!(
        storage.get_quest(&q1_id).unwrap().unwrap().status,
        QuestStatus::Paused
    );
    assert_eq!(
        storage.get_quest(&q2_id).unwrap().unwrap().status,
        QuestStatus::Paused
    );

    // Active task is Interrupted without burning retry count (1 -> 0), active_attempt_id cleared.
    let tasks1 = storage.list_quest_tasks(&run1_id).unwrap();
    assert_eq!(tasks1[0].status, QuestTaskStatus::Interrupted);
    assert_eq!(tasks1[0].attempt_count, 0);
    assert!(tasks1[0].active_attempt_id.is_none());

    // Active attempt is Interrupted with finished_at populated.
    let attempts1 = storage.list_task_attempts(&run1_id).unwrap();
    let att = attempts1.iter().find(|a| a.id == attempt1_id).unwrap();
    assert_eq!(att.status, TaskAttemptStatus::Interrupted);
    assert!(att.finished_at.is_some());

    // Party member is Paused with current_task/attempt cleared, but workdir/branch preserved!
    let members1 = storage.list_party_members(&run1_id).unwrap();
    assert_eq!(members1[0].status, PartyMemberStatus::Paused);
    assert!(members1[0].current_task_id.is_none());
    assert!(members1[0].current_attempt_id.is_none());
    assert_eq!(members1[0].workdir_path.as_deref(), Some("/tmp/wt-dev-1"));
    assert_eq!(members1[0].branch_name.as_deref(), Some("quest/dev-1"));

    // RunInterrupted leader event recorded for audit timeline.
    let events1 = storage.list_leader_events(&run1_id).unwrap();
    assert!(events1
        .iter()
        .any(|e| e.kind == LeaderEventKind::RunInterrupted));
}

#[test]
fn disable_and_reenable_keeps_quests_plans_runs_tasks_and_session_links_intact() {
    let db_path = temp_db_path("disable-reenable-data-intact");
    let registry = same_ext_quest::extension_registry();
    let events = EventBus::new(16);

    let (proj_id, quest_id, leader_id, plan_id, plan_rev, run_id, member_sess_id, task_ids) = {
        let storage = Storage::open_with(&db_path, same_ext_quest::storage_extensions()).unwrap();
        let ws = storage.create_workspace("WS-Intact").unwrap();
        let proj = storage
            .create_project(&ws.id, "Proj-Intact", "/tmp/proj-intact", "")
            .unwrap();
        let leader = storage
            .create_session(&proj.id, None, "Leader Session", "claude", None)
            .unwrap();
        let quest = storage
            .create_quest_clarifying(
                &proj.id,
                "Preserve Data Quest",
                "Initial request",
                "Keep all data",
            )
            .unwrap();
        storage
            .set_quest_leader_session(&quest.id, &proj.id, &leader.id)
            .unwrap();

        let members = vec![PlannedPartyMember {
            id: "dev-1".into(),
            name: "Core Dev".into(),
            role: "developer".into(),
            description: "Implements features".into(),
            provider_id: Some("claude".into()),
            model: Some("sonnet".into()),
            skills: vec![],
            approval_mode: Some(ApprovalMode::AcceptEdits),
            constraints: vec![],
        }];
        let tasks = vec![
            PlannedTask {
                id: "t1".into(),
                title: "First task".into(),
                description: "Step 1".into(),
                assigned_member_id: "dev-1".into(),
                depends_on: vec![],
                can_run_parallel: false,
                acceptance_criteria: vec!["Step 1 done".into()],
            },
            PlannedTask {
                id: "t2".into(),
                title: "Second task".into(),
                description: "Step 2".into(),
                assigned_member_id: "dev-1".into(),
                depends_on: vec!["t1".into()],
                can_run_parallel: false,
                acceptance_criteria: vec!["Step 2 done".into()],
            },
        ];
        let plan = storage
            .propose_quest_plan(
                &quest.id,
                &proj.id,
                Some(&leader.id),
                "Two-step plan".into(),
                members,
                tasks,
            )
            .unwrap();
        storage
            .approve_quest_plan(&quest.id, &proj.id, &plan.id, plan.revision, None)
            .unwrap();

        let (run, _members, run_tasks) = storage
            .start_quest_run(&quest.id, &proj.id, &plan.id, plan.revision, None, 2, 2)
            .unwrap();
        let member_sess = storage
            .create_session(&proj.id, Some(&quest.id), "Member Session", "claude", None)
            .unwrap();
        let task_ids: Vec<String> = run_tasks.iter().map(|t| t.id.clone()).collect();

        // Execute disable sequence: pause active runs -> flip enabled = false.
        storage.pause_all_active_quest_runs_for_disable().unwrap();
        registry
            .set_enabled(&storage, Some(&events), QUEST_EXTENSION_ID, false)
            .unwrap();

        (
            proj.id,
            quest.id,
            leader.id,
            plan.id,
            plan.revision,
            run.id,
            member_sess.id,
            task_ids,
        )
    };

    // Reopen DB while disabled: data and session.quest_id links must remain intact.
    {
        let storage = Storage::open_with(&db_path, same_ext_quest::storage_extensions()).unwrap();
        assert!(!registry.is_enabled(&storage, QUEST_EXTENSION_ID).unwrap());

        let leader_sess = storage
            .get_session(&leader_id)
            .unwrap()
            .expect("leader session preserved");
        assert_eq!(leader_sess.group_id.as_deref(), Some(quest_id.as_str()));

        let member_sess = storage
            .get_session(&member_sess_id)
            .unwrap()
            .expect("member session preserved");
        assert_eq!(member_sess.group_id.as_deref(), Some(quest_id.as_str()));

        // Re-enable same.quest.
        registry
            .set_enabled(&storage, Some(&events), QUEST_EXTENSION_ID, true)
            .unwrap();
    }

    // Reopen DB after re-enable and verify every Quest entity and association is intact.
    {
        let storage = Storage::open_with(&db_path, same_ext_quest::storage_extensions()).unwrap();
        assert!(registry.is_enabled(&storage, QUEST_EXTENSION_ID).unwrap());

        let quest = storage
            .get_quest_scoped(&quest_id, &proj_id)
            .unwrap()
            .expect("quest intact after re-enable");
        assert_eq!(quest.title, "Preserve Data Quest");
        assert_eq!(quest.initial_request, "Initial request");
        assert_eq!(quest.context_summary, "Keep all data");
        assert_eq!(quest.leader_session_id.as_deref(), Some(leader_id.as_str()));
        assert_eq!(quest.status, QuestStatus::Paused);

        let plans = storage.list_quest_plans(&quest_id, &proj_id).unwrap();
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].id, plan_id);
        assert_eq!(plans[0].revision, plan_rev);
        assert_eq!(plans[0].tasks.len(), 2);

        let run = storage
            .get_quest_run(&run_id)
            .unwrap()
            .expect("run intact after re-enable");
        assert_eq!(run.plan_id, plan_id);
        assert_eq!(run.plan_revision, plan_rev);
        assert_eq!(run.status, QuestRunStatus::Paused);

        let tasks = storage.list_quest_tasks(&run_id).unwrap();
        assert_eq!(tasks.len(), 2);
        let stored_task_ids: Vec<String> = tasks.iter().map(|t| t.id.clone()).collect();
        assert_eq!(stored_task_ids, task_ids);

        let leader_sess = storage.get_session(&leader_id).unwrap().unwrap();
        assert_eq!(leader_sess.group_id.as_deref(), Some(quest_id.as_str()));
        let member_sess = storage.get_session(&member_sess_id).unwrap().unwrap();
        assert_eq!(member_sess.group_id.as_deref(), Some(quest_id.as_str()));
    }

    let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn disabling_during_active_run_pauses_cleanly_and_is_resumable_after_reenable() {
    let db_path = temp_db_path("disable-during-run-resume");
    let registry = same_ext_quest::extension_registry();
    let events = EventBus::new(16);

    let (proj1, q1_id, run1_id, member1_sess, proj2, q2_id, run2_id) = {
        let storage = Storage::open_with(&db_path, same_ext_quest::storage_extensions()).unwrap();
        let (p1, q1, _l1, r1, m1_sess, _a1) =
            make_approved_quest_with_run(&storage, "Active Running Quest");
        let (p2, q2, _l2, r2, _m2_sess, _a2) =
            make_approved_quest_with_run(&storage, "Active Pausing Quest");
        storage.request_pause_quest_run(&r2, &p2).unwrap();
        assert_eq!(
            storage.get_quest_run(&r2).unwrap().unwrap().status,
            QuestRunStatus::Pausing
        );

        // Disable while run1 is Running and run2 is Pausing.
        let report = storage.pause_all_active_quest_runs_for_disable().unwrap();
        assert_eq!(report.paused_runs_count, 2);
        assert_eq!(report.interrupted_tasks_count, 2);
        assert_eq!(report.interrupted_attempts_count, 2);

        registry
            .set_enabled(&storage, Some(&events), QUEST_EXTENSION_ID, false)
            .unwrap();

        (p1, q1, r1, m1_sess, p2, q2, r2)
    };

    // Reopen DB: verify no stranded Pausing/Running runs, tasks, or attempts, then re-enable and resume.
    {
        let storage = Storage::open_with(&db_path, same_ext_quest::storage_extensions()).unwrap();
        assert!(!registry.is_enabled(&storage, QUEST_EXTENSION_ID).unwrap());

        for (rid, qid) in [(&run1_id, &q1_id), (&run2_id, &q2_id)] {
            let run = storage.get_quest_run(rid).unwrap().unwrap();
            assert_eq!(run.status, QuestRunStatus::Paused);
            assert_eq!(
                storage.get_quest(qid).unwrap().unwrap().status,
                QuestStatus::Paused
            );

            let tasks = storage.list_quest_tasks(rid).unwrap();
            assert!(tasks.iter().all(|t| t.status != QuestTaskStatus::Running));
            assert!(tasks.iter().all(|t| t.active_attempt_id.is_none()));
            assert_eq!(tasks[0].status, QuestTaskStatus::Interrupted);
            assert_eq!(tasks[0].attempt_count, 0);

            let attempts = storage.list_task_attempts(rid).unwrap();
            assert!(attempts
                .iter()
                .all(|a| a.status != TaskAttemptStatus::Running && a.finished_at.is_some()));
        }

        // Re-enable same.quest: runs MUST remain Paused (no auto-resume).
        registry
            .set_enabled(&storage, Some(&events), QUEST_EXTENSION_ID, true)
            .unwrap();
        assert_eq!(
            storage.get_quest_run(&run1_id).unwrap().unwrap().status,
            QuestRunStatus::Paused
        );
        assert_eq!(
            storage.get_quest_run(&run2_id).unwrap().unwrap().status,
            QuestRunStatus::Paused
        );

        // Explicit resume succeeds and allows re-claiming the interrupted task cleanly.
        let resumed1 = storage.resume_quest_run(&run1_id, &proj1).unwrap();
        assert_eq!(resumed1.status, QuestRunStatus::Running);
        assert_eq!(
            storage.get_quest(&q1_id).unwrap().unwrap().status,
            QuestStatus::Running
        );

        let tasks1 = storage.list_quest_tasks(&run1_id).unwrap();
        assert_eq!(tasks1[0].status, QuestTaskStatus::Ready);
        let (reclaimed_task, new_attempt, _member) = storage
            .claim_task_attempt(
                &run1_id,
                &tasks1[0].id,
                &member1_sess,
                Some("/tmp/wt-dev-1".into()),
                Some("quest/dev-1".into()),
                true,
            )
            .unwrap();
        assert_eq!(reclaimed_task.status, QuestTaskStatus::Running);
        assert_eq!(reclaimed_task.attempt_count, 1);
        assert_eq!(new_attempt.status, TaskAttemptStatus::Running);

        // Run 2 (previously Pausing) is also cleanly resumable.
        let resumed2 = storage.resume_quest_run(&run2_id, &proj2).unwrap();
        assert_eq!(resumed2.status, QuestRunStatus::Running);
    }

    let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn startup_recovery_while_disabled_pauses_in_flight_runs_without_data_loss() {
    let db_path = temp_db_path("startup-recovery-while-disabled");
    let registry = same_ext_quest::extension_registry();

    let (proj1, q1_id, leader1_id, run1_id, member1_sess, proj2, q2_id, run2_id) = {
        let storage = Storage::open_with(&db_path, same_ext_quest::storage_extensions()).unwrap();
        let (p1, q1, l1, r1, m1_sess, _a1) =
            make_approved_quest_with_run(&storage, "Crash Running Quest");
        let (p2, q2, _l2, r2, _m2_sess, _a2) =
            make_approved_quest_with_run(&storage, "Crash Pausing Quest");
        storage.request_pause_quest_run(&r2, &p2).unwrap();

        // Simulate `same.quest` being disabled on disk while in-flight runs remain unpaused
        // (e.g., process crash before disable cleanup completed).
        storage
            .set_extension_enabled(QUEST_EXTENSION_ID, false)
            .unwrap();

        (p1, q1, l1, r1, m1_sess, p2, q2, r2)
    };

    // Simulate application startup while `same.quest` is disabled.
    {
        let storage = Storage::open_with(&db_path, same_ext_quest::storage_extensions()).unwrap();
        assert!(!registry.is_enabled(&storage, QUEST_EXTENSION_ID).unwrap());

        let report = storage.recover_interrupted_runs_detailed().unwrap();
        assert_eq!(report.recovered_runs.len(), 2);

        // Extension remains disabled after silent startup recovery.
        assert!(!registry.is_enabled(&storage, QUEST_EXTENSION_ID).unwrap());

        // Both runs are safely Paused with no stranded Running/Pausing tasks or attempts.
        for (rid, qid) in [(&run1_id, &q1_id), (&run2_id, &q2_id)] {
            assert_eq!(
                storage.get_quest_run(rid).unwrap().unwrap().status,
                QuestRunStatus::Paused
            );
            assert_eq!(
                storage.get_quest(qid).unwrap().unwrap().status,
                QuestStatus::Paused
            );
            let tasks = storage.list_quest_tasks(rid).unwrap();
            assert_eq!(tasks[0].status, QuestTaskStatus::Interrupted);
            assert_eq!(tasks[0].attempt_count, 0);
            assert!(tasks[0].active_attempt_id.is_none());

            let attempts = storage.list_task_attempts(rid).unwrap();
            assert_eq!(attempts.len(), 1);
            assert_eq!(attempts[0].status, TaskAttemptStatus::Interrupted);
            assert!(attempts[0].finished_at.is_some());

            let members = storage.list_party_members(rid).unwrap();
            assert_eq!(members[0].status, PartyMemberStatus::Paused);
            assert_eq!(members[0].workdir_path.as_deref(), Some("/tmp/wt-dev-1"));
            assert_eq!(members[0].branch_name.as_deref(), Some("quest/dev-1"));
        }

        // All quest/session links remain intact.
        let leader = storage.get_session(&leader1_id).unwrap().unwrap();
        assert_eq!(leader.group_id.as_deref(), Some(q1_id.as_str()));
        let member = storage.get_session(&member1_sess).unwrap().unwrap();
        assert_eq!(member.group_id.as_deref(), Some(q1_id.as_str()));

        // Re-enable later and verify both recovered runs can be resumed cleanly.
        registry
            .set_enabled(&storage, None, QUEST_EXTENSION_ID, true)
            .unwrap();
        assert_eq!(
            storage.resume_quest_run(&run1_id, &proj1).unwrap().status,
            QuestRunStatus::Running
        );
        assert_eq!(
            storage.resume_quest_run(&run2_id, &proj2).unwrap().status,
            QuestRunStatus::Running
        );
    }

    let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn kernel_only_storage_can_create_and_delete_standalone_sessions() -> anyhow::Result<()> {
    let storage = Storage::open_in_memory()?;
    storage.with_conn(|conn| {
        assert!(!conn
            .prepare("SELECT 1 FROM sqlite_schema WHERE name = 'quests'")?
            .exists([])?);
        Ok(())
    })?;
    let workspace = storage.create_workspace("Workspace")?;
    let project = storage.create_project(&workspace.id, "Project", "/tmp/project", "")?;
    let session = storage.create_session(&project.id, None, "Session", "codex", None)?;
    storage.delete_session(&session.id)?;
    assert!(storage.get_session(&session.id)?.is_none());
    Ok(())
}
