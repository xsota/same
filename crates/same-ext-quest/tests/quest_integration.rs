use same_core::{ApprovalMode, Storage};
use same_ext_quest::QuestCrud;
use same_ext_quest::{
    validate_quest_plan, PlannedPartyMember, PlannedTask, QuestContextBuilder,
    QuestDefinitionUpdate, QuestPlanStatus, QuestQuestionStatus, QuestStatus,
};

fn sample_members() -> Vec<PlannedPartyMember> {
    vec![
        PlannedPartyMember {
            id: "dev-1".into(),
            name: "Backend Engineer".into(),
            role: "developer".into(),
            description: "Implements core logic".into(),
            provider_id: Some("claude".into()),
            model: Some("sonnet".into()),
            skills: vec!["rust".into()],
            approval_mode: Some(ApprovalMode::AcceptEdits),
            constraints: vec!["No breaking API changes".into()],
        },
        // Same role ("developer"), distinct unique id ("dev-2")
        PlannedPartyMember {
            id: "dev-2".into(),
            name: "Frontend Engineer".into(),
            role: "developer".into(),
            description: "Implements UI components".into(),
            provider_id: Some("codex".into()),
            model: Some("gpt-5".into()),
            skills: vec![],
            approval_mode: Some(ApprovalMode::Ask),
            constraints: vec![],
        },
        PlannedPartyMember {
            id: "rev-1".into(),
            name: "Code Reviewer".into(),
            role: "reviewer".into(),
            description: "Reviews changes".into(),
            provider_id: Some("claude".into()),
            model: None,
            skills: vec![],
            approval_mode: Some(ApprovalMode::Plan),
            constraints: vec!["Read-only review".into()],
        },
    ]
}

fn sample_tasks() -> Vec<PlannedTask> {
    vec![
        PlannedTask {
            id: "t1".into(),
            title: "Build core API".into(),
            description: "Add storage and models".into(),
            assigned_member_id: "dev-1".into(),
            depends_on: vec![],
            can_run_parallel: true,
            acceptance_criteria: vec!["Unit tests pass".into()],
        },
        PlannedTask {
            id: "t2".into(),
            title: "Build UI panel".into(),
            description: "Render plan approval panel".into(),
            assigned_member_id: "dev-2".into(),
            depends_on: vec![],
            can_run_parallel: true,
            acceptance_criteria: vec!["UI compiles".into()],
        },
        PlannedTask {
            id: "t3".into(),
            title: "Final review".into(),
            description: "Review API and UI together".into(),
            assigned_member_id: "rev-1".into(),
            depends_on: vec!["t1".into(), "t2".into()],
            can_run_parallel: false,
            acceptance_criteria: vec!["Zero blockers".into()],
        },
    ]
}

fn setup_project_and_session(storage: &Storage) -> (String, String) {
    let ws = storage.create_workspace("Test WS").unwrap();
    let proj = storage
        .create_project(&ws.id, "Test Project", "/tmp/test-proj", "")
        .unwrap();
    let sess = storage
        .create_session(&proj.id, None, "Leader 1", "claude", None)
        .unwrap();
    (proj.id, sess.id)
}

#[test]
fn quest_plan_dag_validation_and_multi_member_same_role() {
    // Valid plan with two members sharing role "developer"
    let members = sample_members();
    let tasks = sample_tasks();
    assert!(validate_quest_plan(&members, &tasks).is_ok());

    // Duplicate member id rejected
    let mut dup_members = members.clone();
    dup_members[1].id = "dev-1".into();
    assert!(validate_quest_plan(&dup_members, &tasks).is_err());

    // Unknown assigned_member_id rejected
    let mut bad_assignee = tasks.clone();
    bad_assignee[0].assigned_member_id = "ghost".into();
    assert!(validate_quest_plan(&members, &bad_assignee).is_err());

    // Self-dependency rejected
    let mut self_dep = tasks.clone();
    self_dep[0].depends_on = vec!["t1".into()];
    assert!(validate_quest_plan(&members, &self_dep).is_err());

    // Cyclic dependency rejected (t1 -> t2 -> t1)
    let mut cyclic = tasks.clone();
    cyclic[0].depends_on = vec!["t2".into()];
    cyclic[1].depends_on = vec!["t1".into()];
    assert!(validate_quest_plan(&members, &cyclic).is_err());

    // Non-canonical whitespace around IDs rejected consistently
    let mut padded_id = tasks.clone();
    padded_id[0].id = " t1 ".into();
    assert!(validate_quest_plan(&members, &padded_id).is_err());
    let mut padded_dep = tasks.clone();
    padded_dep[2].depends_on = vec![" t1".into()];
    assert!(validate_quest_plan(&members, &padded_dep).is_err());
}

#[test]
fn quest_plan_immutability_and_revision_conflict_prevention() {
    let storage = Storage::open_in_memory_with(same_ext_quest::storage_extensions()).unwrap();
    let (pid, leader_sid) = setup_project_and_session(&storage);

    let quest = storage
        .create_quest_clarifying(&pid, "Auth Refactor", "Improve login reliability", "")
        .unwrap();
    assert_eq!(quest.status, QuestStatus::Clarifying);
    storage
        .set_quest_leader_session(&quest.id, &pid, &leader_sid)
        .unwrap();

    // Propose v1
    let v1 = storage
        .propose_quest_plan(
            &quest.id,
            &pid,
            Some(&leader_sid),
            "Plan v1".into(),
            sample_members(),
            sample_tasks(),
        )
        .unwrap();
    assert_eq!(v1.revision, 1);
    assert_eq!(v1.status, QuestPlanStatus::Proposed);

    // Propose v2 supersedes v1
    let v2 = storage
        .propose_quest_plan(
            &quest.id,
            &pid,
            Some(&leader_sid),
            "Plan v2".into(),
            sample_members(),
            sample_tasks(),
        )
        .unwrap();
    assert_eq!(v2.revision, 2);

    // Approving superseded v1 must fail
    assert!(storage
        .approve_quest_plan(&quest.id, &pid, &v1.id, 1, None)
        .is_err());

    // Revision conflict on v2 (expecting revision 1 instead of 2) must fail
    assert!(storage
        .approve_quest_plan(&quest.id, &pid, &v2.id, 1, None)
        .is_err());

    // Approve v2 with customized provider/model/approval_mode
    let mut customized = sample_members();
    customized[0].provider_id = Some("gemini".into());
    customized[0].model = Some("gemini-2.5-pro".into());
    customized[0].approval_mode = Some(ApprovalMode::FullAccess);

    let (approved_quest, approved_plan) = storage
        .approve_quest_plan(&quest.id, &pid, &v2.id, 2, Some(customized.clone()))
        .unwrap();
    assert_eq!(approved_quest.status, QuestStatus::Approved);
    assert_eq!(
        approved_quest.approved_plan_id.as_deref(),
        Some(v2.id.as_str())
    );
    assert_eq!(approved_plan.status, QuestPlanStatus::Approved);
    assert_eq!(approved_plan.party_members, customized);

    // Mutating approved plan in place must fail (immutability)
    assert!(storage
        .update_quest_plan_summary(&approved_plan.id, &pid, "Tampered summary")
        .is_err());

    // Re-approving an already approved plan must fail
    assert!(storage
        .approve_quest_plan(&quest.id, &pid, &approved_plan.id, 2, None)
        .is_err());
}

#[test]
fn quest_approval_invalidated_on_premise_change_but_preserved_on_context_note() {
    let storage = Storage::open_in_memory_with(same_ext_quest::storage_extensions()).unwrap();
    let (pid, leader_sid) = setup_project_and_session(&storage);

    let quest = storage
        .create_quest_clarifying(&pid, "Search Upgrade", "Add FTS5 search", "")
        .unwrap();
    storage
        .set_quest_leader_session(&quest.id, &pid, &leader_sid)
        .unwrap();

    let plan = storage
        .propose_quest_plan(
            &quest.id,
            &pid,
            Some(&leader_sid),
            "FTS5 Plan".into(),
            sample_members(),
            sample_tasks(),
        )
        .unwrap();
    let (q_approved, _) = storage
        .approve_quest_plan(&quest.id, &pid, &plan.id, 1, None)
        .unwrap();
    assert_eq!(q_approved.status, QuestStatus::Approved);

    // Updating non-premise field (context_summary) does NOT invalidate approval
    let (q_ctx, invalidated) = storage
        .update_quest_definition(
            &quest.id,
            &pid,
            Some(&leader_sid),
            QuestDefinitionUpdate {
                context_summary: Some("Found storage.rs FTS setup".into()),
                context_sources: Some(vec!["crates/same-core/src/storage.rs".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!invalidated);
    assert_eq!(q_ctx.status, QuestStatus::Approved);
    assert_eq!(q_ctx.approved_plan_id.as_deref(), Some(plan.id.as_str()));

    // Changing constraints DOES invalidate approval and returns quest to Clarifying
    let (q_inv, invalidated) = storage
        .update_quest_definition(
            &quest.id,
            &pid,
            Some(&leader_sid),
            QuestDefinitionUpdate {
                constraints: Some(vec!["Must work without FTS5 extension".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(invalidated);
    assert_eq!(q_inv.status, QuestStatus::Clarifying);
    assert!(q_inv.approved_plan_id.is_none());

    let latest = storage
        .get_latest_quest_plan(&quest.id, &pid)
        .unwrap()
        .unwrap();
    assert_eq!(latest.status, QuestPlanStatus::Invalidated);

    // Pending proposed plan is ALSO invalidated on premise change even if quest moved to Paused
    let p2 = storage
        .propose_quest_plan(
            &quest.id,
            &pid,
            Some(&leader_sid),
            "Plan v2".into(),
            sample_members(),
            sample_tasks(),
        )
        .unwrap();
    storage
        .transition_quest_status(&quest.id, &pid, QuestStatus::Paused)
        .unwrap();
    let (_, paused_invalidated) = storage
        .update_quest_definition(
            &quest.id,
            &pid,
            Some(&leader_sid),
            QuestDefinitionUpdate {
                goal: Some("Changed goal while paused".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(paused_invalidated);
    let latest_after_pause = storage
        .get_latest_quest_plan(&quest.id, &pid)
        .unwrap()
        .unwrap();
    assert_eq!(latest_after_pause.id, p2.id);
    assert_eq!(latest_after_pause.status, QuestPlanStatus::Invalidated);
}

#[test]
fn quest_invalid_status_transitions_are_rejected() {
    let storage = Storage::open_in_memory_with(same_ext_quest::storage_extensions()).unwrap();
    let (pid, leader_sid) = setup_project_and_session(&storage);

    let quest = storage
        .create_quest_clarifying(&pid, "Lifecycle Test", "Verify transitions", "")
        .unwrap();
    storage
        .set_quest_leader_session(&quest.id, &pid, &leader_sid)
        .unwrap();

    // Clarifying -> Running directly is forbidden
    assert!(storage
        .transition_quest_status(&quest.id, &pid, QuestStatus::Running)
        .is_err());
    // Clarifying -> Approved without approve_quest_plan is forbidden
    assert!(storage
        .transition_quest_status(&quest.id, &pid, QuestStatus::Approved)
        .is_err());

    // Valid: Clarifying -> Planning -> AwaitingApproval
    assert!(storage
        .transition_quest_status(&quest.id, &pid, QuestStatus::Planning)
        .is_ok());
    let plan = storage
        .propose_quest_plan(
            &quest.id,
            &pid,
            Some(&leader_sid),
            "Lifecycle plan".into(),
            sample_members(),
            sample_tasks(),
        )
        .unwrap();

    // Direct transition_quest_status to Approved is forbidden even from AwaitingApproval
    assert!(storage
        .transition_quest_status(&quest.id, &pid, QuestStatus::Approved)
        .is_err());
    // Starting Running without approving the plan is forbidden
    assert!(storage
        .transition_quest_status(&quest.id, &pid, QuestStatus::Running)
        .is_err());

    // Proper approval via approve_quest_plan -> Running -> AwaitingCompletion -> Completed
    storage
        .approve_quest_plan(&quest.id, &pid, &plan.id, 1, None)
        .unwrap();
    assert!(storage
        .transition_quest_status(&quest.id, &pid, QuestStatus::Running)
        .is_ok());
    // Material premise edits are rejected while Running to keep execution approval consistent
    assert!(storage
        .update_quest_definition(
            &quest.id,
            &pid,
            Some(&leader_sid),
            QuestDefinitionUpdate {
                goal: Some("Mutated mid-execution".into()),
                ..Default::default()
            },
        )
        .is_err());
    // Paused execution can resume directly on its unchanged approved plan
    assert!(storage
        .transition_quest_status(&quest.id, &pid, QuestStatus::Paused)
        .is_ok());
    assert!(storage
        .transition_quest_status(&quest.id, &pid, QuestStatus::Running)
        .is_ok());
    assert!(storage
        .transition_quest_status(&quest.id, &pid, QuestStatus::AwaitingCompletion)
        .is_ok());
    assert!(storage
        .transition_quest_status(&quest.id, &pid, QuestStatus::Completed)
        .is_ok());

    // Completed -> Approved is forbidden
    assert!(storage
        .transition_quest_status(&quest.id, &pid, QuestStatus::Approved)
        .is_err());
}

#[test]
fn quest_leader_handover_blocks_old_session_and_builds_full_context() {
    let storage = Storage::open_in_memory_with(same_ext_quest::storage_extensions()).unwrap();
    let (pid, leader1) = setup_project_and_session(&storage);
    let leader2 = storage
        .create_session(&pid, None, "Leader 2", "codex", None)
        .unwrap()
        .id;

    let quest = storage
        .create_quest_clarifying(&pid, "Handover Test", "Initial ask", "Prior notes")
        .unwrap();
    storage
        .set_quest_leader_session(&quest.id, &pid, &leader1)
        .unwrap();

    // Leader 1 updates objective, adds a question, proposes plan
    storage
        .update_quest_definition(
            &quest.id,
            &pid,
            Some(&leader1),
            QuestDefinitionUpdate {
                goal: Some("Deliver reliable handover".into()),
                success_criteria: Some(vec!["Zero context loss".into()]),
                constraints: Some(vec!["No auto-start".into()]),
                context_sources: Some(vec!["docs/quest.md".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    let q_item = storage
        .add_quest_question(
            &quest.id,
            &pid,
            Some(&leader1),
            "Should we support offline mode?".into(),
            vec!["Yes".into(), "No".into()],
        )
        .unwrap();
    storage
        .answer_quest_question(&q_item.id, &pid, "Yes")
        .unwrap();
    storage
        .add_quest_question(
            &quest.id,
            &pid,
            Some(&leader1),
            "Target latency?".into(),
            vec![],
        )
        .unwrap();
    let plan = storage
        .propose_quest_plan(
            &quest.id,
            &pid,
            Some(&leader1),
            "Handover plan v1".into(),
            sample_members(),
            sample_tasks(),
        )
        .unwrap();

    // Handover to Leader 2
    storage
        .set_quest_leader_session(&quest.id, &pid, &leader2)
        .unwrap();

    // Cross-quest leader assignment must be rejected (leader2 already belongs to `quest`)
    let other_quest = storage
        .create_quest_clarifying(&pid, "Other Quest", "Separate task", "")
        .unwrap();
    assert!(storage
        .set_quest_leader_session(&other_quest.id, &pid, &leader2)
        .is_err());

    // Old Leader 1 must be rejected on all mutating operations
    assert!(storage
        .update_quest_definition(
            &quest.id,
            &pid,
            Some(&leader1),
            QuestDefinitionUpdate {
                goal: Some("Hijack".into()),
                ..Default::default()
            },
        )
        .is_err());
    assert!(storage
        .propose_quest_plan(
            &quest.id,
            &pid,
            Some(&leader1),
            "Rogue plan".into(),
            sample_members(),
            sample_tasks(),
        )
        .is_err());
    assert!(storage
        .add_quest_question(
            &quest.id,
            &pid,
            Some(&leader1),
            "Rogue question?".into(),
            vec![],
        )
        .is_err());

    // Leader 2 can mutate and inherits full structured context
    let loaded_quest = storage.get_quest_scoped(&quest.id, &pid).unwrap().unwrap();
    let loaded_plan = storage.get_latest_quest_plan(&quest.id, &pid).unwrap();
    let loaded_questions = storage.list_quest_questions(&quest.id, &pid).unwrap();
    assert_eq!(
        loaded_plan.as_ref().map(|p| p.id.as_str()),
        Some(plan.id.as_str())
    );
    assert_eq!(loaded_questions.len(), 2);
    assert_eq!(loaded_questions[0].status, QuestQuestionStatus::Answered);
    assert_eq!(loaded_questions[1].status, QuestQuestionStatus::Open);

    let ctx = QuestContextBuilder::build_leader_context(
        &loaded_quest,
        loaded_plan.as_ref(),
        &loaded_questions,
    );
    assert!(ctx.contains("Deliver reliable handover"));
    assert!(ctx.contains("Zero context loss"));
    assert!(ctx.contains("No auto-start"));
    assert!(ctx.contains("docs/quest.md"));
    assert!(ctx.contains("Handover plan v1"));
    assert!(ctx.contains("Should we support offline mode?"));
    assert!(ctx.contains("Yes"));
    assert!(ctx.contains("Target latency?"));
}

#[test]
fn legacy_active_quest_compatibility_and_restart_persistence() {
    let db_path = std::env::temp_dir().join(format!(
        "same_quest_restart_{}.db",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));

    let (pid, legacy_qid, phase3_qid, plan_id);
    {
        let storage = Storage::open_with(&db_path, same_ext_quest::storage_extensions()).unwrap();
        let (p, leader_sid) = setup_project_and_session(&storage);
        pid = p;

        // Legacy Active quest created via create_quest
        let legacy = storage
            .create_quest(&pid, "Legacy Quest", "Keep working seamlessly")
            .unwrap();
        assert_eq!(legacy.status, QuestStatus::Active);
        legacy_qid = legacy.id;

        // Phase 3 quest approved and ready (must NOT auto-transition to Running)
        let q = storage
            .create_quest_clarifying(&pid, "Phase 3 Quest", "Build foundation", "Context A")
            .unwrap();
        storage
            .set_quest_leader_session(&q.id, &pid, &leader_sid)
            .unwrap();
        storage
            .update_quest_definition(
                &q.id,
                &pid,
                Some(&leader_sid),
                QuestDefinitionUpdate {
                    goal: Some("Ship Quest Foundation".into()),
                    success_criteria: Some(vec!["All tests pass".into()]),
                    ..Default::default()
                },
            )
            .unwrap();
        let plan = storage
            .propose_quest_plan(
                &q.id,
                &pid,
                Some(&leader_sid),
                "Approved plan".into(),
                sample_members(),
                sample_tasks(),
            )
            .unwrap();
        storage
            .approve_quest_plan(&q.id, &pid, &plan.id, 1, None)
            .unwrap();
        phase3_qid = q.id;
        plan_id = plan.id;
    }

    // Reopen SQLite database (simulating app restart)
    let reopened = Storage::open_with(&db_path, same_ext_quest::storage_extensions()).unwrap();
    let legacy = reopened
        .get_quest_scoped(&legacy_qid, &pid)
        .unwrap()
        .unwrap();
    assert_eq!(legacy.status, QuestStatus::Active);
    assert_eq!(legacy.goal, "Keep working seamlessly");

    let q = reopened
        .get_quest_scoped(&phase3_qid, &pid)
        .unwrap()
        .unwrap();
    assert_eq!(q.status, QuestStatus::Approved);
    assert_eq!(q.approved_plan_id.as_deref(), Some(plan_id.as_str()));
    assert_eq!(q.goal, "Ship Quest Foundation");
    assert_eq!(q.success_criteria, vec!["All tests pass".to_string()]);
    assert_eq!(q.context_summary, "Context A");

    let plan = reopened
        .get_latest_quest_plan(&phase3_qid, &pid)
        .unwrap()
        .unwrap();
    assert_eq!(plan.status, QuestPlanStatus::Approved);
    assert_eq!(plan.revision, 1);
    assert_eq!(plan.party_members.len(), 3);
    assert_eq!(plan.tasks.len(), 3);
    drop(reopened);
    let _ = std::fs::remove_file(&db_path);
}
