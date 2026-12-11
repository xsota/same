use same_core::{ApprovalMode, Storage};
use same_ext_quest::{select_dispatchable_tasks, TaskContextBuilder};
use same_ext_quest::{
    LeaderEventKind, PlannedPartyMember, PlannedTask, QuestRunStatus, QuestStatus, QuestTaskStatus,
    TaskArtifact, TaskArtifactKind, TaskFailureKind, TurnFinishOutcome,
};
use same_ext_quest::{QuestCrud, QuestRuntimeStore};

fn make_approved_quest(storage: &Storage) -> (String, String, String, String, i64) {
    let ws = storage.create_workspace("WS").unwrap();
    let proj = storage
        .create_project(&ws.id, "Proj", "/tmp/proj", "")
        .unwrap();
    let leader = storage
        .create_session(&proj.id, None, "Leader", "claude", None)
        .unwrap();
    let quest = storage
        .create_quest_clarifying(&proj.id, "Phase 4 Quest", "Build feature", "")
        .unwrap();
    storage
        .set_quest_leader_session(&quest.id, &proj.id, &leader.id)
        .unwrap();

    let members = vec![
        PlannedPartyMember {
            id: "dev-1".into(),
            name: "Dev Backend".into(),
            role: "developer".into(),
            description: "Backend work".into(),
            provider_id: Some("claude".into()),
            model: Some("sonnet".into()),
            skills: vec![],
            approval_mode: Some(ApprovalMode::AcceptEdits),
            constraints: vec![],
        },
        PlannedPartyMember {
            id: "dev-2".into(),
            name: "Dev Frontend".into(),
            role: "developer".into(),
            description: "Frontend work".into(),
            provider_id: Some("codex".into()),
            model: None,
            skills: vec![],
            approval_mode: Some(ApprovalMode::AcceptEdits),
            constraints: vec![],
        },
        PlannedPartyMember {
            id: "rev-1".into(),
            name: "Reviewer".into(),
            role: "reviewer".into(),
            description: "Read-only review".into(),
            provider_id: Some("claude".into()),
            model: None,
            skills: vec![],
            approval_mode: Some(ApprovalMode::Plan),
            constraints: vec!["Read-only".into()],
        },
    ];
    let tasks = vec![
        PlannedTask {
            id: "t1".into(),
            title: "Backend API".into(),
            description: "Implement endpoint".into(),
            assigned_member_id: "dev-1".into(),
            depends_on: vec![],
            can_run_parallel: true,
            acceptance_criteria: vec!["Tests pass".into()],
        },
        PlannedTask {
            id: "t2".into(),
            title: "Frontend View".into(),
            description: "Implement UI".into(),
            assigned_member_id: "dev-2".into(),
            depends_on: vec![],
            can_run_parallel: true,
            acceptance_criteria: vec!["Compiles".into()],
        },
        PlannedTask {
            id: "t3".into(),
            title: "Final Review".into(),
            description: "Review both changes".into(),
            assigned_member_id: "rev-1".into(),
            depends_on: vec!["t1".into(), "t2".into()],
            can_run_parallel: false,
            acceptance_criteria: vec!["No regressions".into()],
        },
    ];
    let plan = storage
        .propose_quest_plan(
            &quest.id,
            &proj.id,
            Some(&leader.id),
            "Approved execution plan".into(),
            members,
            tasks,
        )
        .unwrap();
    storage
        .approve_quest_plan(&quest.id, &proj.id, &plan.id, plan.revision, None)
        .unwrap();
    (proj.id, leader.id, quest.id, plan.id, plan.revision)
}

#[test]
fn approved_plan_run_integrity_and_single_active_run() {
    let storage = Storage::open_in_memory_with(same_ext_quest::storage_extensions()).unwrap();
    let (pid, _leader, qid, plan_id, rev) = make_approved_quest(&storage);

    // Wrong revision rejected
    assert!(storage
        .start_quest_run(&qid, &pid, &plan_id, rev + 1, None, 3, 2)
        .is_err());

    // Valid start succeeds (also works with base_commit = None for non-Git projects)
    let (run, members, tasks) = storage
        .start_quest_run(&qid, &pid, &plan_id, rev, None, 3, 2)
        .unwrap();
    assert_eq!(run.status, QuestRunStatus::Running);
    assert_eq!(run.plan_id, plan_id);
    assert_eq!(run.plan_revision, rev);
    assert!(run.base_commit.is_none());
    assert_eq!(members.len(), 3);
    assert_eq!(tasks.len(), 3);
    assert_eq!(tasks[0].status, QuestTaskStatus::Ready);
    assert_eq!(tasks[1].status, QuestTaskStatus::Ready);
    assert_eq!(tasks[2].status, QuestTaskStatus::Pending);

    // Starting a second concurrent run on the same quest must fail
    assert!(storage
        .start_quest_run(&qid, &pid, &plan_id, rev, None, 3, 2)
        .is_err());
}

#[test]
fn session_finish_without_task_complete_is_blocked_and_failure_after_report_is_failed() {
    let storage = Storage::open_in_memory_with(same_ext_quest::storage_extensions()).unwrap();
    let (pid, _leader, qid, plan_id, rev) = make_approved_quest(&storage);
    let (run, _members, tasks) = storage
        .start_quest_run(&qid, &pid, &plan_id, rev, Some("abc1234".into()), 3, 2)
        .unwrap();

    let s1 = storage
        .create_session(&pid, Some(&qid), "Dev1", "claude", None)
        .unwrap();
    let (t1, a1, _) = storage
        .claim_task_attempt(
            &run.id,
            &tasks[0].id,
            &s1.id,
            Some("/tmp/wt1".into()),
            Some("quest-dev1".into()),
            true,
        )
        .unwrap();

    // Ending turn WITHOUT calling task_complete -> Blocked (NOT Completed)
    let (_, after_no_report) = storage
        .finalize_task_turn(&t1.id, &a1.id, TurnFinishOutcome::Succeeded)
        .unwrap();
    assert_eq!(after_no_report.status, QuestTaskStatus::Blocked);

    // Calling task_complete followed by SessionFailed -> Failed (NOT blindly Completed)
    let s2 = storage
        .create_session(&pid, Some(&qid), "Dev2", "codex", None)
        .unwrap();
    let (t2, a2, _) = storage
        .claim_task_attempt(
            &run.id,
            &tasks[1].id,
            &s2.id,
            Some("/tmp/wt2".into()),
            Some("quest-dev2".into()),
            true,
        )
        .unwrap();
    let reported = storage
        .report_task_completion(&t2.id, &pid, &s2.id, &a2.id, "Done UI", vec![], None)
        .unwrap();
    assert_eq!(reported.status, QuestTaskStatus::CompletionReported);

    let (_, after_fail) = storage
        .finalize_task_turn(
            &t2.id,
            &a2.id,
            TurnFinishOutcome::Failed {
                kind: TaskFailureKind::QuotaExhausted,
                error: "429 rate limit exceeded".into(),
            },
        )
        .unwrap();
    assert_eq!(after_fail.status, QuestTaskStatus::Failed);
    assert_eq!(
        after_fail.failure_kind,
        Some(TaskFailureKind::QuotaExhausted)
    );

    // Dependent task t3 is automatically Blocked because t2 failed
    let updated_tasks = storage.list_quest_tasks(&run.id).unwrap();
    let t3 = updated_tasks
        .iter()
        .find(|t| t.planned_task_id == "t3")
        .unwrap();
    assert_eq!(t3.status, QuestTaskStatus::Blocked);
    assert!(t3.blocker_reason.as_deref().unwrap_or("").contains("t2"));
}

#[test]
fn duplicate_claim_and_stale_attempt_reports_are_rejected() {
    let storage = Storage::open_in_memory_with(same_ext_quest::storage_extensions()).unwrap();
    let (pid, _leader, qid, plan_id, rev) = make_approved_quest(&storage);
    let (run, _members, tasks) = storage
        .start_quest_run(&qid, &pid, &plan_id, rev, None, 3, 2)
        .unwrap();

    let s1 = storage
        .create_session(&pid, Some(&qid), "Dev1", "claude", None)
        .unwrap();
    let s1_other = storage
        .create_session(&pid, Some(&qid), "Dev1-Old", "claude", None)
        .unwrap();

    let (t1, a1, _) = storage
        .claim_task_attempt(&run.id, &tasks[0].id, &s1.id, None, None, false)
        .unwrap();

    // Duplicate claim on already-running task must fail (prevents double launch)
    assert!(storage
        .claim_task_attempt(&run.id, &tasks[0].id, &s1_other.id, None, None, false)
        .is_err());

    // Report from wrong session ID must be rejected
    assert!(storage
        .record_task_progress(&t1.id, &pid, &s1_other.id, &a1.id, "Spoof", vec![])
        .is_err());

    // Interrupt attempt #1 -> NOT auto-dispatchable while Running; explicit pause+resume promotes back to Ready
    storage
        .finalize_task_turn(&t1.id, &a1.id, TurnFinishOutcome::Cancelled)
        .unwrap();
    let tasks_after_stop = storage.list_quest_tasks(&run.id).unwrap();
    assert!(!select_dispatchable_tasks(&run, &tasks_after_stop).contains(&t1.id));
    storage.request_pause_quest_run(&run.id, &pid).unwrap();
    storage.resume_quest_run(&run.id, &pid).unwrap();

    let (_, a2, _) = storage
        .claim_task_attempt(&run.id, &tasks[0].id, &s1.id, None, None, false)
        .unwrap();
    assert_eq!(a2.attempt_number, 2);

    assert!(storage
        .report_task_completion(
            &t1.id,
            &pid,
            &s1.id,
            &a1.id,
            "Stale completion",
            vec![],
            None
        )
        .is_err());
    assert!(storage
        .report_task_blocked(&t1.id, &pid, &s1.id, &a1.id, "Stale blocker", vec![])
        .is_err());
}

#[test]
fn pause_race_with_completion_report_and_resume_flow() {
    let storage = Storage::open_in_memory_with(same_ext_quest::storage_extensions()).unwrap();
    let (pid, _leader, qid, plan_id, rev) = make_approved_quest(&storage);
    let (run, _members, tasks) = storage
        .start_quest_run(&qid, &pid, &plan_id, rev, None, 3, 2)
        .unwrap();

    let s1 = storage
        .create_session(&pid, Some(&qid), "Dev1", "claude", None)
        .unwrap();
    let (t1, a1, _) = storage
        .claim_task_attempt(&run.id, &tasks[0].id, &s1.id, None, None, false)
        .unwrap();

    // Request pause while t1 is running -> run enters Pausing (NOT Paused yet)
    let (pausing_run, active_sids) = storage.request_pause_quest_run(&run.id, &pid).unwrap();
    assert_eq!(pausing_run.status, QuestRunStatus::Pausing);
    assert_eq!(active_sids, vec![s1.id.clone()]);

    // While Pausing, no new tasks may be dispatched or claimed
    let current_tasks = storage.list_quest_tasks(&run.id).unwrap();
    assert!(select_dispatchable_tasks(&pausing_run, &current_tasks).is_empty());
    assert!(storage
        .claim_task_attempt(&run.id, &tasks[1].id, &s1.id, None, None, false)
        .is_err());

    // Even if completion report races with pause cancellation, Cancelled keeps it Interrupted
    storage
        .report_task_completion(&t1.id, &pid, &s1.id, &a1.id, "Almost done", vec![], None)
        .unwrap();
    let (after_cancel_run, after_cancel_task) = storage
        .finalize_task_turn(&t1.id, &a1.id, TurnFinishOutcome::Cancelled)
        .unwrap();
    assert_eq!(after_cancel_task.status, QuestTaskStatus::Interrupted);
    assert_eq!(after_cancel_run.status, QuestRunStatus::Paused);

    // Resume -> Interrupted task is eligible for retry attempt #2
    let resumed = storage.resume_quest_run(&run.id, &pid).unwrap();
    assert_eq!(resumed.status, QuestRunStatus::Running);
    let ready_ids =
        select_dispatchable_tasks(&resumed, &storage.list_quest_tasks(&run.id).unwrap());
    assert!(ready_ids.contains(&t1.id));
}

#[test]
fn worktree_artifact_handoff_reviewer_context_leader_evaluation_and_restart_recovery() {
    let db_path = std::env::temp_dir().join(format!(
        "same_quest_runtime_restart_{}.db",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));

    let (pid, leader_id, qid, run_id);
    {
        let storage = Storage::open_with(&db_path, same_ext_quest::storage_extensions()).unwrap();
        let (p, l, q, plan_id, rev) = make_approved_quest(&storage);
        pid = p;
        leader_id = l;
        qid = q;

        let (run, _, tasks) = storage
            .start_quest_run(&qid, &pid, &plan_id, rev, Some("deadbeef".into()), 3, 2)
            .unwrap();
        run_id = run.id.clone();

        // Complete t1 and t2 in separate worktrees with structured artifacts
        let s1 = storage
            .create_session(&pid, Some(&qid), "Dev1", "claude", None)
            .unwrap();
        let s2 = storage
            .create_session(&pid, Some(&qid), "Dev2", "codex", None)
            .unwrap();
        let (t1, a1, _) = storage
            .claim_task_attempt(
                &run.id,
                &tasks[0].id,
                &s1.id,
                Some("/tmp/wt-dev1".into()),
                Some("quest-dev1".into()),
                true,
            )
            .unwrap();
        let (t2, a2, _) = storage
            .claim_task_attempt(
                &run.id,
                &tasks[1].id,
                &s2.id,
                Some("/tmp/wt-dev2".into()),
                Some("quest-dev2".into()),
                true,
            )
            .unwrap();

        storage
            .report_task_completion(
                &t1.id,
                &pid,
                &s1.id,
                &a1.id,
                "Implemented API",
                vec![TaskArtifact {
                    kind: TaskArtifactKind::Commit,
                    label: "API commit".into(),
                    value: "111aaaa".into(),
                    workdir_path: Some("/tmp/wt-dev1".into()),
                    branch_name: Some("quest-dev1".into()),
                }],
                Some("111aaaa".into()),
            )
            .unwrap();
        storage
            .finalize_task_turn(&t1.id, &a1.id, TurnFinishOutcome::Succeeded)
            .unwrap();

        storage
            .report_task_completion(
                &t2.id,
                &pid,
                &s2.id,
                &a2.id,
                "Implemented UI",
                vec![TaskArtifact {
                    kind: TaskArtifactKind::Diff,
                    label: "UI diff".into(),
                    value: "2 files changed, +40/-5".into(),
                    workdir_path: Some("/tmp/wt-dev2".into()),
                    branch_name: Some("quest-dev2".into()),
                }],
                None,
            )
            .unwrap();
        storage
            .finalize_task_turn(&t2.id, &a2.id, TurnFinishOutcome::Succeeded)
            .unwrap();

        // Now t3 (Read Only Reviewer) is Ready and sees both worktrees & artifacts
        let all_tasks = storage.list_quest_tasks(&run.id).unwrap();
        let t3 = all_tasks
            .iter()
            .find(|t| t.planned_task_id == "t3")
            .unwrap();
        assert_eq!(t3.status, QuestTaskStatus::Ready);

        let s3 = storage
            .create_session(&pid, Some(&qid), "Reviewer", "claude", None)
            .unwrap();
        let (t3_claimed, a3, m3) = storage
            .claim_task_attempt(
                &run.id,
                &t3.id,
                &s3.id,
                Some("/tmp/proj".into()),
                None,
                false,
            )
            .unwrap();
        let prereqs: Vec<_> = all_tasks
            .iter()
            .filter(|t| t3_claimed.depends_on.contains(&t.planned_task_id))
            .cloned()
            .collect();
        let members = storage.list_party_members(&run.id).unwrap();
        let quest_obj = storage.get_quest(&qid).unwrap().unwrap();
        let reviewer_prompt = TaskContextBuilder::build_member_task_prompt(
            &quest_obj,
            &run,
            &m3,
            &t3_claimed,
            &a3,
            &prereqs,
            &members,
            true,
        );
        assert!(reviewer_prompt.contains("/tmp/wt-dev1"));
        assert!(reviewer_prompt.contains("quest-dev1"));
        assert!(reviewer_prompt.contains("111aaaa"));
        assert!(reviewer_prompt.contains("/tmp/wt-dev2"));
        assert!(reviewer_prompt.contains("2 files changed, +40/-5"));

        // Leader cannot mark AwaitingCompletion while t3 is still running
        assert!(storage
            .record_leader_evaluation(&qid, &pid, &leader_id, "Premature", true)
            .is_err());

        // Simulate abrupt app exit while t3 is in flight -> reopen and recover!
    }

    let reopened = Storage::open_with(&db_path, same_ext_quest::storage_extensions()).unwrap();
    let recovered = reopened.recover_interrupted_runs_on_startup().unwrap();
    assert_eq!(recovered, 1);

    let run_after = reopened.get_quest_run(&run_id).unwrap().unwrap();
    assert_eq!(run_after.status, QuestRunStatus::Paused);
    let tasks_after = reopened.list_quest_tasks(&run_id).unwrap();
    let t3_after = tasks_after
        .iter()
        .find(|t| t.planned_task_id == "t3")
        .unwrap();
    assert_eq!(t3_after.status, QuestTaskStatus::Interrupted);

    // Resume, complete t3, verify AllTasksCompleted leader event & AwaitingCompletion transition
    reopened.resume_quest_run(&run_id, &pid).unwrap();
    let s3_new = reopened
        .create_session(&pid, Some(&qid), "Reviewer-2", "claude", None)
        .unwrap();
    let (t3_resumed, a3_new, _) = reopened
        .claim_task_attempt(
            &run_id,
            &t3_after.id,
            &s3_new.id,
            Some("/tmp/proj".into()),
            None,
            false,
        )
        .unwrap();
    reopened
        .report_task_completion(
            &t3_resumed.id,
            &pid,
            &s3_new.id,
            &a3_new.id,
            "LGTM",
            vec![],
            None,
        )
        .unwrap();
    reopened
        .finalize_task_turn(&t3_resumed.id, &a3_new.id, TurnFinishOutcome::Succeeded)
        .unwrap();

    let events = reopened.list_pending_leader_events(&run_id).unwrap();
    assert!(events
        .iter()
        .any(|e| e.kind == LeaderEventKind::AllTasksCompleted));

    // Party Leader evaluates and moves Quest to AwaitingCompletion (NEVER Completed directly)
    let eval_run = reopened
        .record_leader_evaluation(&qid, &pid, &leader_id, "All criteria verified", true)
        .unwrap();
    assert_eq!(eval_run.status, QuestRunStatus::AwaitingCompletion);
    let q_final = reopened.get_quest_scoped(&qid, &pid).unwrap().unwrap();
    assert_eq!(q_final.status, QuestStatus::AwaitingCompletion);

    // Explicit user completion transitions both Quest and Run to Completed
    let completed_run = reopened.complete_quest_run(&qid, &pid).unwrap();
    assert_eq!(completed_run.status, QuestRunStatus::Completed);
    let q_done = reopened.get_quest_scoped(&qid, &pid).unwrap().unwrap();
    assert_eq!(q_done.status, QuestStatus::Completed);

    // Submitting another evaluation after completion must NOT reopen the Completed quest
    assert!(reopened
        .record_leader_evaluation(&qid, &pid, &leader_id, "Late duplicate eval", true)
        .is_err());

    drop(reopened);
    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn retry_failed_task_respects_budget_and_unblocks_dependents() {
    let storage = Storage::open_in_memory_with(same_ext_quest::storage_extensions()).unwrap();
    let (pid, _leader_id, qid, plan_id, rev) = make_approved_quest(&storage);
    let (run, _members, tasks) = storage
        .start_quest_run(&qid, &pid, &plan_id, rev, None, 2, 1)
        .unwrap();
    let t1 = tasks.iter().find(|t| t.planned_task_id == "t1").unwrap();
    let t2 = tasks.iter().find(|t| t.planned_task_id == "t2").unwrap();
    let t3 = tasks.iter().find(|t| t.planned_task_id == "t3").unwrap();

    // Fail t1 on attempt #1 -> t3 (which depends on t1 & t2) is auto-blocked.
    let s1 = storage
        .create_session(&pid, Some(&qid), "Dev1", "claude", None)
        .unwrap();
    let (_, a1, _) = storage
        .claim_task_attempt(&run.id, &t1.id, &s1.id, Some("/tmp/wt1".into()), None, true)
        .unwrap();
    storage
        .finalize_task_turn(
            &t1.id,
            &a1.id,
            TurnFinishOutcome::Failed {
                kind: TaskFailureKind::ProviderUnavailable,
                error: "temporary network error".into(),
            },
        )
        .unwrap();

    let tasks_after_fail = storage.list_quest_tasks(&run.id).unwrap();
    assert_eq!(
        tasks_after_fail
            .iter()
            .find(|t| t.id == t1.id)
            .unwrap()
            .status,
        QuestTaskStatus::Failed
    );
    assert_eq!(
        tasks_after_fail
            .iter()
            .find(|t| t.id == t3.id)
            .unwrap()
            .status,
        QuestTaskStatus::Blocked
    );

    // Retrying the dependency-blocked downstream task t3 directly must be rejected.
    assert!(storage.retry_failed_task(&t3.id, &pid).is_err());

    // Retry t1 within budget (attempt_count=1 <= max_retries=1) -> t1 becomes Ready, t3 returns to Pending.
    let (_, retried_t1) = storage.retry_failed_task(&t1.id, &pid).unwrap();
    assert_eq!(retried_t1.status, QuestTaskStatus::Ready);
    let tasks_after_retry = storage.list_quest_tasks(&run.id).unwrap();
    assert_eq!(
        tasks_after_retry
            .iter()
            .find(|t| t.id == t3.id)
            .unwrap()
            .status,
        QuestTaskStatus::Pending
    );

    // Fail t1 a second time (attempt #2 > max_retries=1) -> retry budget exhausted.
    let (_, a2, _) = storage
        .claim_task_attempt(&run.id, &t1.id, &s1.id, Some("/tmp/wt1".into()), None, true)
        .unwrap();
    storage
        .finalize_task_turn(
            &t1.id,
            &a2.id,
            TurnFinishOutcome::Failed {
                kind: TaskFailureKind::ProviderUnavailable,
                error: "second failure".into(),
            },
        )
        .unwrap();
    assert!(storage.retry_failed_task(&t1.id, &pid).is_err());
    // Ensure t2 is unaffected and still Ready.
    let final_tasks = storage.list_quest_tasks(&run.id).unwrap();
    assert_eq!(
        final_tasks.iter().find(|t| t.id == t2.id).unwrap().status,
        QuestTaskStatus::Ready
    );

    // Member-reported blocker whose text starts with "Prerequisite task '" must NOT be
    // misclassified as a scheduler-generated dependency blocker and must remain retryable.
    let s2 = storage
        .create_session(&pid, Some(&qid), "Dev2", "codex", None)
        .unwrap();
    let (_, a2_t2, _) = storage
        .claim_task_attempt(&run.id, &t2.id, &s2.id, Some("/tmp/wt2".into()), None, true)
        .unwrap();
    storage
        .report_task_blocked(
            &t2.id,
            &pid,
            &s2.id,
            &a2_t2.id,
            "Prerequisite task 'setup' left an unexpected schema",
            vec![],
        )
        .unwrap();
    storage
        .finalize_task_turn(&t2.id, &a2_t2.id, TurnFinishOutcome::Succeeded)
        .unwrap();
    let (_, retried_t2) = storage.retry_failed_task(&t2.id, &pid).unwrap();
    assert_eq!(retried_t2.status, QuestTaskStatus::Ready);
}
