
use crate::QuestStore;
use crate::{QuestCrud, QuestRuntimeStore};
use chrono::{DateTime, Duration, Utc};
use rusqlite::params;
use same_core::{ArchivedKind, RetentionReport, Storage};

use same_core::{Message, MessageRole};

fn ts(days_ago: i64, now: DateTime<Utc>) -> String {
    (now - Duration::days(days_ago)).to_rfc3339()
}

struct Fixture {
    storage: Storage,
    project_id: String,
    now: DateTime<Utc>,
}

impl Fixture {
    fn new() -> Self {
        let storage = Storage::open_in_memory_with(crate::storage_extensions()).unwrap();
        let ws = storage.ensure_default_workspace().unwrap();
        let project = storage
            .ensure_project_for_path(&ws.id, std::path::Path::new("/tmp/retention-test"))
            .unwrap();
        Self {
            storage,
            project_id: project.id,
            now: Utc::now(),
        }
    }

    /// A session last active `days_ago` days ago, with one message.
    fn session(&self, id: &str, days_ago: i64, quest: Option<&str>) {
        self.storage
            .with_conn(|conn| {
                Ok(conn.execute(
                    "INSERT INTO sessions (id, project_id, quest_id, title, provider_id, status,
                                           pinned, archived, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?1, 'claude', 'idle', 0, 0, ?4, ?4)",
                    params![id, self.project_id, quest, ts(days_ago, self.now)],
                )?)
            })
            .unwrap();
        self.storage
            .append_message(&Message {
                id: format!("{id}-m"),
                session_id: id.to_string(),
                role: MessageRole::User,
                content: "hi".into(),
                thinking: None,
                tool_calls: vec![],
                provider_id: None,
                model: None,
                created_at: self.now,
            })
            .unwrap();
        // Appending a message touches the session; put the time back.
        self.storage
            .with_conn(|conn| {
                Ok(conn.execute(
                    "UPDATE sessions SET updated_at = ?2 WHERE id = ?1",
                    params![id, ts(days_ago, self.now)],
                )?)
            })
            .unwrap();
    }

    fn quest(&self, id: &str, status: &str, days_ago: i64) {
        self.storage
            .with_conn(|conn| {
                Ok(conn.execute(
                    "INSERT INTO quests (id, project_id, title, status, created_at, updated_at)
                     VALUES (?1, ?2, ?1, ?3, ?4, ?4)",
                    params![id, self.project_id, status, ts(days_ago, self.now)],
                )?)
            })
            .unwrap();
    }

    fn exists(&self, table: &str, id: &str) -> bool {
        self.storage
            .with_conn(|conn| {
                Ok(conn.query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE id = ?1"),
                    params![id],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .unwrap()
            > 0
    }

    fn archived(&self, table: &str, id: &str) -> bool {
        self.storage
            .with_conn(|conn| {
                Ok(conn.query_row(
                    &format!("SELECT archived FROM {table} WHERE id = ?1"),
                    params![id],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .unwrap()
            != 0
    }

    fn sweep(&self, at: DateTime<Utc>, protected: &[&str]) -> RetentionReport {
        let protected: Vec<String> = protected.iter().map(|s| s.to_string()).collect();
        self.storage
            .apply_retention(at, Some(14), &protected, true)
            .unwrap()
    }
}

#[test]
fn idle_sessions_are_archived_and_deleted_only_manually() {
    let f = Fixture::new();
    f.session("old", 20, None);
    f.session("recent", 3, None);

    let r = f.sweep(f.now, &[]);
    assert_eq!(r.archived_sessions, 1);
    assert!(f.archived("sessions", "old"));
    assert!(!f.archived("sessions", "recent"));
    // Hidden from the project's list.
    let listed = f.storage.list_sessions(&f.project_id).unwrap();
    assert!(listed.iter().all(|s| s.id != "old"));

    // Never deleted automatically, no matter how long it stays archived.
    f.sweep(f.now + Duration::days(365), &[]);
    assert!(f.exists("sessions", "old"));
    assert!(f.archived("sessions", "old"));

    // Manual deletion removes the session and its messages.
    f.storage.delete_archived_session("old").unwrap();
    assert!(!f.exists("sessions", "old"));
    assert!(!f.exists("messages", "old-m"));
}

#[test]
fn archived_items_tell_whether_they_are_in_no_project() {
    let f = Fixture::new();
    let ws = f.storage.ensure_default_workspace().unwrap();
    let scratch = f
        .storage
        .ensure_scratch_project(&ws.id, std::path::Path::new("/tmp/retention-scratch"))
        .unwrap();
    f.session("real", 30, None);
    f.storage
        .with_conn(|conn| {
            Ok(conn.execute(
                "INSERT INTO sessions (id, project_id, title, provider_id, status,
                                       pinned, archived, created_at, updated_at)
                 VALUES ('chat', ?1, 'chat', 'claude', 'idle', 0, 0, ?2, ?2)",
                params![scratch.id, ts(30, f.now)],
            )?)
        })
        .unwrap();
    f.storage
        .with_conn(|conn| {
            Ok(conn.execute(
                "INSERT INTO quests (id, project_id, title, status, created_at, updated_at)
                 VALUES ('sq', ?1, 'sq', 'completed', ?2, ?2)",
                params![scratch.id, ts(30, f.now)],
            )?)
        })
        .unwrap();
    f.sweep(f.now, &[]);
    let listed = f.storage.list_archived().unwrap();
    let by_id = |id: &str| listed.iter().find(|i| i.id == id).unwrap();
    assert!(!by_id("real").project_scratch);
    assert!(by_id("chat").project_scratch);
    assert!(by_id("sq").project_scratch);
    assert_eq!(by_id("sq").kind, ArchivedKind::Group);
}

#[test]
fn pinned_active_and_protected_sessions_are_kept() {
    let f = Fixture::new();
    f.session("pinned", 30, None);
    f.storage.set_session_pinned("pinned", true).unwrap();
    f.session("running", 30, None);
    f.storage
        .with_conn(|conn| {
            Ok(conn.execute(
                "UPDATE sessions SET status = 'running' WHERE id = 'running'",
                [],
            )?)
        })
        .unwrap();
    f.session("selected", 30, None);
    f.session("worktree", 30, None);
    f.storage
        .with_conn(|conn| {
            Ok(conn.execute(
                "INSERT INTO session_workdirs (session_id, mode, path, is_worktree, created_at)
                 VALUES ('worktree', 'worktree', '/tmp/wt', 1, ?1)",
                params![f.now.to_rfc3339()],
            )?)
        })
        .unwrap();

    let r = f.sweep(f.now, &["selected"]);
    assert_eq!(r.archived_sessions, 1, "only the worktree session");
    assert!(!f.archived("sessions", "pinned"));
    assert!(!f.archived("sessions", "running"));
    assert!(!f.archived("sessions", "selected"));
    assert!(f.archived("sessions", "worktree"));

    let listed = f.storage.list_archived().unwrap();
    assert!(listed.iter().any(|i| i.id == "worktree" && i.has_worktree));
    let wts = f
        .storage
        .archived_worktrees(ArchivedKind::Session, "worktree")
        .unwrap();
    assert_eq!(wts.len(), 1);
    assert_eq!(wts[0].path, "/tmp/wt");
}

#[test]
fn only_finished_idle_quests_are_archived_with_their_sessions() {
    let f = Fixture::new();
    f.quest("done", "completed", 20);
    f.session("done-leader", 20, Some("done"));
    f.quest("busy", "completed", 20);
    f.session("busy-member", 2, Some("busy"));
    f.quest("open", "running", 60);
    f.session("open-leader", 60, Some("open"));

    let r = f.sweep(f.now, &[]);
    assert_eq!(r.archived_groups, 1);
    assert_eq!(r.archived_sessions, 0, "Quest sessions follow their Quest");
    assert!(f.archived("quests", "done"));
    assert!(f.archived("sessions", "done-leader"));
    assert!(
        !f.archived("quests", "busy"),
        "a session was active recently"
    );
    assert!(!f.archived("quests", "open"), "unfinished Quests are kept");
    assert!(!f.archived("sessions", "open-leader"));
    let quests = f.storage.list_quests(&f.project_id).unwrap();
    assert!(quests.iter().all(|q| q.id != "done"));

    // Stays archived until deleted manually.
    f.sweep(f.now + Duration::days(30), &[]);
    assert!(f.exists("quests", "done"));
    assert!(f.archived("quests", "done"));
    assert!(f.exists("sessions", "done-leader"));

    f.storage.delete_archived_quest("done").unwrap();
    assert!(!f.exists("quests", "done"));
    assert!(
        !f.exists("sessions", "done-leader"),
        "deleted with its Quest"
    );
}

#[test]
fn project_memory_survives_manual_deletion() {
    let f = Fixture::new();
    f.quest("done", "completed", 20);
    f.session("done-leader", 20, Some("done"));
    f.storage.with_conn(|conn| Ok(conn
            .execute(
                "INSERT INTO memories (id, scope, project_id, title, content, created_at, updated_at)
                 VALUES ('mem', 'project', ?1, 't', 'b', ?2, ?2)",
                params![f.project_id, f.now.to_rfc3339()],
            )?))
            .unwrap();
    f.sweep(f.now, &[]);
    f.storage.delete_archived_quest("done").unwrap();
    assert!(!f.exists("quests", "done"));
    assert!(f.exists("memories", "mem"));
}

#[test]
fn restored_items_are_not_archived_again_right_away() {
    let f = Fixture::new();
    f.session("old", 20, None);
    f.quest("done", "completed", 20);
    f.session("done-leader", 20, Some("done"));
    f.sweep(f.now, &[]);
    assert_eq!(f.storage.list_archived().unwrap().len(), 2);

    let later = f.now + Duration::days(5);
    f.storage.restore_session("old", later).unwrap();
    f.storage.restore_quest("done", later).unwrap();
    assert!(!f.archived("sessions", "old"));
    assert!(!f.archived("quests", "done"));
    assert!(!f.archived("sessions", "done-leader"));
    assert!(f.storage.list_archived().unwrap().is_empty());

    let r = f.sweep(later + Duration::days(1), &[]);
    assert!(r.is_empty());
}

#[test]
fn archiving_can_be_turned_off() {
    let f = Fixture::new();
    f.session("old", 400, None);
    let r = f.storage.apply_retention(f.now, None, &[], true).unwrap();
    assert!(r.is_empty());
    assert!(!f.archived("sessions", "old"));
}

/// A Quest made through the real APIs: leader, approved plan, a run with
/// attempts, member sessions and a child Quest.
#[test]
fn a_fully_run_quest_is_deleted_cleanly() {
    use crate::{PlannedPartyMember, PlannedTask};
    use same_core::ApprovalMode;
    let f = Fixture::new();
    let s = &f.storage;
    let pid = f.project_id.clone();
    let leader = s
        .create_session(&pid, None, "Leader", "claude", None)
        .unwrap();
    let quest = s.create_quest_clarifying(&pid, "Q", "goal", "").unwrap();
    s.set_quest_leader_session(&quest.id, &pid, &leader.id)
        .unwrap();
    let member = |id: &str| PlannedPartyMember {
        id: id.into(),
        name: id.into(),
        role: "developer".into(),
        description: String::new(),
        provider_id: Some("claude".into()),
        model: None,
        skills: vec![],
        approval_mode: Some(ApprovalMode::AcceptEdits),
        constraints: vec![],
    };
    let task = |id: &str, m: &str| PlannedTask {
        id: id.into(),
        title: id.into(),
        description: String::new(),
        assigned_member_id: m.into(),
        depends_on: vec![],
        can_run_parallel: true,
        acceptance_criteria: vec![],
    };
    let plan = s
        .propose_quest_plan(
            &quest.id,
            &pid,
            Some(&leader.id),
            "plan".into(),
            vec![member("dev-1"), member("dev-2")],
            vec![task("t1", "dev-1"), task("t2", "dev-2")],
        )
        .unwrap();
    s.approve_quest_plan(&quest.id, &pid, &plan.id, plan.revision, None)
        .unwrap();
    let (run, _members, tasks) = s
        .start_quest_run(&quest.id, &pid, &plan.id, plan.revision, None, 3, 2)
        .unwrap();
    for (i, t) in tasks.iter().enumerate() {
        let sess = s
            .create_session(&pid, Some(&quest.id), &format!("m{i}"), "claude", None)
            .unwrap();
        let (t, a, _) = s
            .claim_task_attempt(&run.id, &t.id, &sess.id, None, None, false)
            .unwrap();
        s.finalize_task_turn(&t.id, &a.id, crate::TurnFinishOutcome::Succeeded)
            .unwrap();
    }
    let child = s
        .create_quest_clarifying(&pid, "Child", "goal", "")
        .unwrap();
    f.storage
        .with_conn(|conn| {
            conn.execute(
                "UPDATE quests SET parent_quest_id = ?1 WHERE id = ?2",
                params![quest.id, child.id],
            )
            .unwrap();
            conn.execute(
                "UPDATE quest_runs SET status = 'completed' WHERE quest_id = ?1",
                params![quest.id],
            )
            .unwrap();
            conn.execute(
                "UPDATE quests SET status = 'completed', updated_at = ?2 WHERE id = ?1",
                params![quest.id, ts(20, f.now)],
            )
            .unwrap();
            conn.execute(
                "UPDATE sessions SET updated_at = ?2, quest_id = ?1
                 WHERE quest_id = ?1 OR id = ?3",
                params![quest.id, ts(20, f.now), leader.id],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();

    let r = f.sweep(f.now, &[]);
    assert_eq!(r.archived_groups, 1);
    f.storage.delete_archived_quest(&quest.id).unwrap();
    assert!(!f.exists("quests", &quest.id));
    assert!(!f.exists("sessions", &leader.id));
    assert!(f.exists("quests", &child.id), "a child Quest is kept");
    f.storage
        .with_conn(|conn| {
            let broken: i64 = conn
                .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(broken, 0);
            let left: i64 = conn
                .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
                .unwrap();
            assert_eq!(left, 0);
            Ok(())
        })
        .unwrap();
}

#[test]
fn archived_worktrees_lists_quest_session_worktrees() {
    let f = Fixture::new();
    f.quest("wt", "completed", 20);
    f.session("wt-member", 20, Some("wt"));
    f.storage
        .with_conn(|conn| {
            Ok(conn.execute(
                "INSERT INTO session_workdirs (session_id, mode, path, is_worktree, created_at)
                 VALUES ('wt-member', 'worktree', '/tmp/wt', 1, ?1)",
                params![f.now.to_rfc3339()],
            )?)
        })
        .unwrap();
    assert_eq!(f.sweep(f.now, &[]).archived_groups, 1);
    let listed = f.storage.list_archived().unwrap();
    assert!(listed.iter().any(|i| i.id == "wt" && i.has_worktree));
    let wts = f
        .storage
        .archived_worktrees(ArchivedKind::Group, "wt")
        .unwrap();
    assert_eq!(wts.len(), 1);
    assert_eq!(wts[0].session_id, "wt-member");
    assert_eq!(wts[0].path, "/tmp/wt");
}

#[test]
fn delete_archived_refuses_restored_items() {
    let f = Fixture::new();
    f.session("s", 20, None);
    f.quest("q", "completed", 20);
    f.session("q-s", 20, Some("q"));
    f.sweep(f.now, &[]);

    assert!(f.storage.is_archived(ArchivedKind::Session, "s").unwrap());
    assert!(f.storage.is_archived(ArchivedKind::Group, "q").unwrap());

    f.storage.restore_session("s", f.now).unwrap();
    f.storage.restore_quest("q", f.now).unwrap();

    assert!(!f.storage.is_archived(ArchivedKind::Session, "s").unwrap());
    assert!(!f.storage.is_archived(ArchivedKind::Group, "q").unwrap());
    assert!(!f.storage.delete_archived_session("s").unwrap());
    assert!(!f.storage.delete_archived_quest("q").unwrap());
    assert!(f.exists("sessions", "s"));
    assert!(f.exists("quests", "q"));
    assert!(f.exists("sessions", "q-s"));
}

#[test]
fn pinning_an_archived_item_unarchives_it() {
    let f = Fixture::new();
    f.session("s", 20, None);
    f.quest("q", "completed", 20);
    f.session("q-s", 20, Some("q"));
    f.sweep(f.now, &[]);
    assert!(f.archived("sessions", "s"));
    assert!(f.archived("quests", "q"));
    assert!(f.archived("sessions", "q-s"));

    f.storage.set_session_pinned("s", true).unwrap();
    f.storage.set_quest_pinned("q", true).unwrap();
    assert!(!f.archived("sessions", "s"));
    assert!(!f.archived("quests", "q"));
    assert!(!f.archived("sessions", "q-s"));

    // Pinning a member session of an archived Quest restores the whole Quest.
    f.quest("q2", "completed", 20);
    f.session("q2-a", 20, Some("q2"));
    f.session("q2-b", 20, Some("q2"));
    f.sweep(f.now, &[]);
    assert!(f.archived("quests", "q2"));
    assert!(f.archived("sessions", "q2-a"));
    assert!(f.archived("sessions", "q2-b"));

    f.storage.set_session_pinned("q2-a", true).unwrap();
    assert!(!f.archived("quests", "q2"));
    assert!(!f.archived("sessions", "q2-a"));
    assert!(!f.archived("sessions", "q2-b"));
}

#[test]
fn include_quests_false_skips_quests_while_archiving_standalone_sessions() {
    let f = Fixture::new();
    f.session("standalone-old", 20, None);
    f.quest("q-old", "completed", 20);
    f.session("q-session-old", 20, Some("q-old"));

    let r = f
        .storage
        .apply_retention(f.now, Some(14), &[], false)
        .unwrap();
    assert_eq!(r.archived_sessions, 1);
    assert_eq!(r.archived_groups, 0);
    assert!(f.archived("sessions", "standalone-old"));
    assert!(!f.archived("quests", "q-old"));
    assert!(!f.archived("sessions", "q-session-old"));
}
