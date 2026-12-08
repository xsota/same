use rusqlite::Connection;
use same_core::{
    ApprovalMode, EventBus, ExtensionKind, ExtensionRegistry, LeaderEventKind, PartyMemberStatus,
    PlannedPartyMember, PlannedTask, QuestRunStatus, QuestStatus, QuestTaskStatus, SameEvent,
    Storage, TaskAttemptStatus, QUEST_EXTENSION_ID,
};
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
        let storage = Storage::open(&db_path).unwrap();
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
    let storage = Storage::open(&db_path).unwrap();
    let registry = ExtensionRegistry::builtin();

    assert!(storage.is_extension_enabled(QUEST_EXTENSION_ID).unwrap());
    assert!(registry.is_enabled(&storage, QUEST_EXTENSION_ID).unwrap());

    // Verify user_version is 8 and extension_migrations has ('same.quest', 1).
    {
        let conn = Connection::open(&db_path).unwrap();
        let ver: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, 8);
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
    assert_eq!(member_session.quest_id.as_deref(), Some(quest_id.as_str()));

    let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn disabled_state_persists_across_restart_and_emits_lifecycle_events() {
    let db_path = temp_db_path("persist-disabled");
    let registry = ExtensionRegistry::builtin();
    let events = EventBus::new(16);
    let mut rx = events.subscribe();

    {
        let storage = Storage::open(&db_path).unwrap();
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
        let storage = Storage::open(&db_path).unwrap();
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
        let storage = Storage::open(&db_path).unwrap();
        assert!(storage.is_extension_enabled(QUEST_EXTENSION_ID).unwrap());
        assert!(registry.is_enabled(&storage, QUEST_EXTENSION_ID).unwrap());
    }

    let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn pause_all_active_quest_runs_for_disable_pauses_running_and_pausing_without_data_loss() {
    let storage = Storage::open_in_memory().unwrap();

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
