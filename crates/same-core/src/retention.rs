//! Retention: idle sessions and cleared Quests are archived (hidden from
//! the lists, and restorable). Nothing is deleted automatically: archived
//! items are deleted only by the user, from Settings → Archive.
//!
//! - A standalone session is archived after `archive_after` days without
//!   activity. Sessions of a Quest follow their Quest.
//! - A Quest is archived, with its sessions, only once it is completed (or
//!   ended as archived) and neither it nor any of its sessions was active for
//!   `archive_after` days. Unfinished Quests and Quests with Party Execution
//!   in progress are never touched.
//! - Pinned, running or waiting, and caller-protected items are skipped.
//! - Project Memory has no link to sessions or Quests and is never removed.

use crate::storage::Storage;
use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, TransactionBehavior};

/// Session states that mean an agent is (or may be) still working.
const ACTIVE_SESSION_STATES: &str =
    "'running', 'waiting_for_approval', 'waiting_for_user_input', 'waiting_for_subagent'";

/// Quest states after which the Quest no longer changes on its own.
const FINISHED_QUEST_STATES: &str = "'completed', 'archived'";

/// The Quest `q` has Party Execution in progress (the same check as
/// `Storage::delete_quest`).
const QUEST_EXECUTING: &str = "(EXISTS (SELECT 1 FROM quest_runs r
       WHERE r.quest_id = q.id AND r.status IN ('running', 'pausing'))
     OR EXISTS (SELECT 1 FROM quest_tasks t
       WHERE t.quest_id = q.id AND t.active_attempt_id IS NOT NULL))";

/// One of the sessions of Quest `q` has its own git worktree.
const QUEST_HAS_WORKTREE: &str = "EXISTS (SELECT 1 FROM sessions s
       JOIN session_workdirs w ON w.session_id = s.id
       WHERE s.quest_id = q.id AND w.is_worktree = 1)";

/// What one retention sweep did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetentionReport {
    pub archived_sessions: usize,
    pub archived_quests: usize,
    /// Every session archived in this sweep, also those of archived Quests
    /// (whose agent processes can be stopped).
    pub newly_archived_session_ids: Vec<String>,
}

impl RetentionReport {
    pub fn is_empty(&self) -> bool {
        self.archived_sessions == 0 && self.archived_quests == 0
    }
}

/// An archived session or Quest, for the Settings list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedItem {
    pub kind: ArchivedKind,
    pub id: String,
    pub project_id: String,
    pub project_name: String,
    /// It belongs to the built-in "No project" project, whose stored name
    /// is not shown (the UI shows "No project" in its own language).
    pub project_scratch: bool,
    pub title: String,
    pub archived_at: DateTime<Utc>,
    /// It (or, for a Quest, one of its sessions) has its own git worktree,
    /// which deleting it removes too.
    pub has_worktree: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchivedKind {
    Session,
    Quest,
}

/// `id IN (?, ?, ...)` placeholders for `n` values (at least one, so the SQL
/// stays valid when nothing is protected).
fn placeholders(n: usize) -> String {
    vec!["?"; n.max(1)].join(", ")
}

/// The protected ids as query parameters (a never-matching id when empty).
fn protected_params(protected: &[String]) -> Vec<String> {
    if protected.is_empty() {
        vec![String::new()]
    } else {
        protected.to_vec()
    }
}

fn collect_ids(conn: &Connection, sql: &str, params: impl rusqlite::Params) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params, |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Deletes sessions with what has no foreign key to them.
fn delete_sessions(conn: &Connection, ids: &[String]) -> Result<()> {
    for id in ids {
        conn.execute(
            "DELETE FROM mcp_call_logs WHERE session_id = ?1",
            params![id],
        )?;
        conn.execute(
            "DELETE FROM mcp_profiles WHERE session_id = ?1",
            params![id],
        )?;
        conn.execute("DELETE FROM sessions WHERE id = ?1", params![id])?;
    }
    Ok(())
}

/// Deletes Quests and their sessions (which a Quest's own deletion would
/// only detach).
fn delete_quests(conn: &Connection, ids: &[String]) -> Result<()> {
    for id in ids {
        let sessions = collect_ids(
            conn,
            "SELECT id FROM sessions WHERE quest_id = ?1",
            params![id],
        )?;
        delete_sessions(conn, &sessions)?;
        conn.execute("DELETE FROM quests WHERE id = ?1", params![id])?;
    }
    Ok(())
}

impl Storage {
    /// Archives items idle for `archive_after` days as of `now` (`None`
    /// archives nothing). `protected` are session ids the app is using (selected,
    /// running, waiting for the user); neither they nor their Quests are
    /// touched. When `include_quests` is `false` (e.g. while `same.quest` is
    /// disabled), Quests and Quest-linked sessions are skipped while standalone
    /// sessions continue to be archived normally.
    pub fn apply_retention(
        &self,
        now: DateTime<Utc>,
        archive_after: Option<u32>,
        protected: &[String],
        include_quests: bool,
    ) -> Result<RetentionReport> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut report = RetentionReport::default();
        let now_s = now.to_rfc3339();
        let prot = protected_params(protected);
        let prot_in = placeholders(prot.len());

        if let Some(days) = archive_after {
            let cutoff = (now - Duration::days(i64::from(days))).to_rfc3339();
            // Items archived before archive times were kept get one now.
            tx.execute(
                "UPDATE sessions SET archived_at = ?1 WHERE archived = 1 AND archived_at IS NULL",
                params![now_s],
            )?;

            if include_quests {
                tx.execute(
                    "UPDATE quests SET archived_at = ?1 WHERE archived = 1 AND archived_at IS NULL",
                    params![now_s],
                )?;

                let quests = collect_ids(
                    &tx,
                    &format!(
                        "SELECT q.id FROM quests q
                         WHERE q.archived = 0 AND q.pinned = 0
                           AND q.status IN ({FINISHED_QUEST_STATES})
                           AND q.updated_at < ?
                           AND NOT {QUEST_EXECUTING}
                           AND NOT EXISTS (
                             SELECT 1 FROM sessions s WHERE s.quest_id = q.id
                               AND (s.updated_at >= ? OR s.pinned = 1 OR s.id IN ({prot_in})
                                    OR s.status IN ({ACTIVE_SESSION_STATES})))"
                    ),
                    params_from_iter(
                        [cutoff.clone(), cutoff.clone()]
                            .into_iter()
                            .chain(prot.iter().cloned()),
                    ),
                )?;
                for id in &quests {
                    report.newly_archived_session_ids.extend(collect_ids(
                        &tx,
                        "SELECT id FROM sessions WHERE quest_id = ?1 AND archived = 0",
                        params![id],
                    )?);
                    tx.execute(
                        "UPDATE quests SET archived = 1, archived_at = ?2 WHERE id = ?1",
                        params![id, now_s],
                    )?;
                    tx.execute(
                        "UPDATE sessions SET archived = 1, archived_at = ?2
                         WHERE quest_id = ?1 AND archived = 0",
                        params![id, now_s],
                    )?;
                }
                report.archived_quests = quests.len();
            }

            let sessions = collect_ids(
                &tx,
                &format!(
                    "SELECT id FROM sessions
                     WHERE archived = 0 AND pinned = 0 AND quest_id IS NULL
                       AND updated_at < ?
                       AND id NOT IN ({prot_in})
                       AND status NOT IN ({ACTIVE_SESSION_STATES})"
                ),
                params_from_iter(std::iter::once(cutoff).chain(prot.iter().cloned())),
            )?;
            for id in &sessions {
                tx.execute(
                    "UPDATE sessions SET archived = 1, archived_at = ?2 WHERE id = ?1",
                    params![id, now_s],
                )?;
            }
            report.archived_sessions = sessions.len();
            report.newly_archived_session_ids.extend(sessions);
        }

        tx.commit()?;
        Ok(report)
    }

    /// Archived sessions (standalone) and Quests across all projects, most
    /// recently archived first.
    pub fn list_archived(&self) -> Result<Vec<ArchivedItem>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!(
            "SELECT 'session', s.id, s.project_id, p.name, s.title, s.archived_at,
                    EXISTS (SELECT 1 FROM session_workdirs w
                            WHERE w.session_id = s.id AND w.is_worktree = 1),
                    p.scratch != 0
             FROM sessions s JOIN projects p ON p.id = s.project_id
             WHERE s.archived = 1 AND s.quest_id IS NULL AND s.archived_at IS NOT NULL
             UNION ALL
             SELECT 'quest', q.id, q.project_id, p.name, q.title, q.archived_at,
                    {QUEST_HAS_WORKTREE},
                    p.scratch != 0
             FROM quests q JOIN projects p ON p.id = q.project_id
             WHERE q.archived = 1 AND q.archived_at IS NOT NULL
             ORDER BY 6 DESC"
        ))?;
        let rows = stmt.query_map([], |r| {
            let kind: String = r.get(0)?;
            let archived_at: String = r.get(5)?;
            Ok(ArchivedItem {
                kind: if kind == "quest" {
                    ArchivedKind::Quest
                } else {
                    ArchivedKind::Session
                },
                id: r.get(1)?,
                project_id: r.get(2)?,
                project_name: r.get(3)?,
                title: r.get(4)?,
                archived_at: DateTime::parse_from_rfc3339(&archived_at)
                    .map(|d| d.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
                has_worktree: r.get::<_, i64>(6)? != 0,
                project_scratch: r.get::<_, i64>(7)? != 0,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Brings an archived session back. Its activity time becomes `now`, so
    /// the next sweep does not archive it again right away.
    pub fn restore_session(&self, session_id: &str, now: DateTime<Utc>) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sessions SET archived = 0, archived_at = NULL, updated_at = ?2 WHERE id = ?1",
            params![session_id, now.to_rfc3339()],
        )?;
        Ok(())
    }

    /// Brings an archived Quest back with its sessions.
    pub fn restore_quest(&self, quest_id: &str, now: DateTime<Utc>) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let now_s = now.to_rfc3339();
        tx.execute(
            "UPDATE quests SET archived = 0, archived_at = NULL, updated_at = ?2 WHERE id = ?1",
            params![quest_id, now_s],
        )?;
        tx.execute(
            "UPDATE sessions SET archived = 0, archived_at = NULL, updated_at = ?2
             WHERE quest_id = ?1",
            params![quest_id, now_s],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Returns true if the session or Quest exists and is currently archived.
    pub fn is_archived(&self, kind: ArchivedKind, id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let sql = match kind {
            ArchivedKind::Session => "SELECT archived FROM sessions WHERE id = ?1",
            ArchivedKind::Quest => "SELECT archived FROM quests WHERE id = ?1",
        };
        let archived: Option<i64> = conn.query_row(sql, params![id], |r| r.get(0)).optional()?;
        Ok(archived == Some(1))
    }

    /// Returns `(session_id, path)` for every recorded session working directory.
    pub fn list_all_session_workdirs(&self) -> Result<Vec<(String, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT session_id, path FROM session_workdirs")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Deletes an archived session now (from the Settings list).
    /// Returns `Ok(false)` without deleting if the session is no longer archived.
    pub fn delete_archived_session(&self, session_id: &str) -> Result<bool> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let archived: Option<i64> = tx
            .query_row(
                "SELECT archived FROM sessions WHERE id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?;
        if archived != Some(1) {
            return Ok(false);
        }
        delete_sessions(&tx, &[session_id.to_string()])?;
        tx.commit()?;
        Ok(true)
    }

    /// Deletes an archived Quest and its sessions now (from the Settings list).
    /// Returns `Ok(false)` without deleting if the Quest is no longer archived.
    pub fn delete_archived_quest(&self, quest_id: &str) -> Result<bool> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let archived: Option<i64> = tx
            .query_row(
                "SELECT archived FROM quests WHERE id = ?1",
                params![quest_id],
                |r| r.get(0),
            )
            .optional()?;
        if archived != Some(1) {
            return Ok(false);
        }
        delete_quests(&tx, &[quest_id.to_string()])?;
        tx.commit()?;
        Ok(true)
    }

    pub fn set_session_pinned(&self, session_id: &str, pinned: bool) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        if pinned {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "UPDATE sessions SET pinned = 1, archived = 0, archived_at = NULL WHERE id = ?1",
                params![session_id],
            )?;
            let quest_id: Option<String> = tx
                .query_row(
                    "SELECT quest_id FROM sessions WHERE id = ?1",
                    params![session_id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            if let Some(qid) = quest_id {
                tx.execute(
                    "UPDATE quests SET archived = 0, archived_at = NULL WHERE id = ?1",
                    params![qid],
                )?;
                tx.execute(
                    "UPDATE sessions SET archived = 0, archived_at = NULL WHERE quest_id = ?1",
                    params![qid],
                )?;
            }
            tx.commit()?;
        } else {
            conn.execute(
                "UPDATE sessions SET pinned = 0 WHERE id = ?1",
                params![session_id],
            )?;
        }
        Ok(())
    }

    pub fn set_quest_pinned(&self, quest_id: &str, pinned: bool) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        if pinned {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "UPDATE quests SET pinned = 1, archived = 0, archived_at = NULL WHERE id = ?1",
                params![quest_id],
            )?;
            tx.execute(
                "UPDATE sessions SET archived = 0, archived_at = NULL WHERE quest_id = ?1",
                params![quest_id],
            )?;
            tx.commit()?;
        } else {
            conn.execute(
                "UPDATE quests SET pinned = 0 WHERE id = ?1",
                params![quest_id],
            )?;
        }
        Ok(())
    }

    /// Every session of a Quest, archived or not.
    pub fn quest_session_ids(&self, quest_id: &str) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        collect_ids(
            &conn,
            "SELECT id FROM sessions WHERE quest_id = ?1",
            params![quest_id],
        )
    }

    /// The git worktrees owned by an archived session, or by the sessions
    /// of an archived Quest, which deleting it should remove first.
    pub fn archived_worktrees(
        &self,
        kind: ArchivedKind,
        id: &str,
    ) -> Result<Vec<crate::models::SessionWorkdir>> {
        let sessions = match kind {
            ArchivedKind::Session => vec![id.to_string()],
            ArchivedKind::Quest => {
                let conn = self.conn.lock().unwrap();
                collect_ids(
                    &conn,
                    "SELECT id FROM sessions WHERE quest_id = ?1",
                    params![id],
                )?
            }
        };
        let mut out = Vec::new();
        for sid in sessions {
            if let Some(wd) = self.get_session_workdir(&sid)? {
                if wd.is_worktree {
                    out.push(wd);
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Message, MessageRole};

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
            let storage = Storage::open_in_memory().unwrap();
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

        fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
            self.storage.conn.lock().unwrap()
        }

        /// A session last active `days_ago` days ago, with one message.
        fn session(&self, id: &str, days_ago: i64, quest: Option<&str>) {
            self.conn()
                .execute(
                    "INSERT INTO sessions (id, project_id, quest_id, title, provider_id, status,
                                           pinned, archived, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?1, 'claude', 'idle', 0, 0, ?4, ?4)",
                    params![id, self.project_id, quest, ts(days_ago, self.now)],
                )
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
            self.conn()
                .execute(
                    "UPDATE sessions SET updated_at = ?2 WHERE id = ?1",
                    params![id, ts(days_ago, self.now)],
                )
                .unwrap();
        }

        fn quest(&self, id: &str, status: &str, days_ago: i64) {
            self.conn()
                .execute(
                    "INSERT INTO quests (id, project_id, title, status, created_at, updated_at)
                     VALUES (?1, ?2, ?1, ?3, ?4, ?4)",
                    params![id, self.project_id, status, ts(days_ago, self.now)],
                )
                .unwrap();
        }

        fn exists(&self, table: &str, id: &str) -> bool {
            self.conn()
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE id = ?1"),
                    params![id],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap()
                > 0
        }

        fn archived(&self, table: &str, id: &str) -> bool {
            self.conn()
                .query_row(
                    &format!("SELECT archived FROM {table} WHERE id = ?1"),
                    params![id],
                    |r| r.get::<_, i64>(0),
                )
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
        f.conn()
            .execute(
                "INSERT INTO sessions (id, project_id, title, provider_id, status,
                                       pinned, archived, created_at, updated_at)
                 VALUES ('chat', ?1, 'chat', 'claude', 'idle', 0, 0, ?2, ?2)",
                params![scratch.id, ts(30, f.now)],
            )
            .unwrap();
        f.conn()
            .execute(
                "INSERT INTO quests (id, project_id, title, status, created_at, updated_at)
                 VALUES ('sq', ?1, 'sq', 'completed', ?2, ?2)",
                params![scratch.id, ts(30, f.now)],
            )
            .unwrap();
        f.sweep(f.now, &[]);
        let listed = f.storage.list_archived().unwrap();
        let by_id = |id: &str| listed.iter().find(|i| i.id == id).unwrap();
        assert!(!by_id("real").project_scratch);
        assert!(by_id("chat").project_scratch);
        assert!(by_id("sq").project_scratch);
        assert_eq!(by_id("sq").kind, ArchivedKind::Quest);
    }

    #[test]
    fn pinned_active_and_protected_sessions_are_kept() {
        let f = Fixture::new();
        f.session("pinned", 30, None);
        f.storage.set_session_pinned("pinned", true).unwrap();
        f.session("running", 30, None);
        f.conn()
            .execute(
                "UPDATE sessions SET status = 'running' WHERE id = 'running'",
                [],
            )
            .unwrap();
        f.session("selected", 30, None);
        f.session("worktree", 30, None);
        f.conn()
            .execute(
                "INSERT INTO session_workdirs (session_id, mode, path, is_worktree, created_at)
                 VALUES ('worktree', 'worktree', '/tmp/wt', 1, ?1)",
                params![f.now.to_rfc3339()],
            )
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
        assert_eq!(r.archived_quests, 1);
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
        f.conn()
            .execute(
                "INSERT INTO memories (id, scope, project_id, title, content, created_at, updated_at)
                 VALUES ('mem', 'project', ?1, 't', 'b', ?2, ?2)",
                params![f.project_id, f.now.to_rfc3339()],
            )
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
        use crate::{ApprovalMode, PlannedPartyMember, PlannedTask};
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
        {
            let conn = f.conn();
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
        }

        let r = f.sweep(f.now, &[]);
        assert_eq!(r.archived_quests, 1);
        f.storage.delete_archived_quest(&quest.id).unwrap();
        assert!(!f.exists("quests", &quest.id));
        assert!(!f.exists("sessions", &leader.id));
        assert!(f.exists("quests", &child.id), "a child Quest is kept");
        let conn = f.conn();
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
    }

    #[test]
    fn archived_worktrees_lists_quest_session_worktrees() {
        let f = Fixture::new();
        f.quest("wt", "completed", 20);
        f.session("wt-member", 20, Some("wt"));
        f.conn()
            .execute(
                "INSERT INTO session_workdirs (session_id, mode, path, is_worktree, created_at)
                 VALUES ('wt-member', 'worktree', '/tmp/wt', 1, ?1)",
                params![f.now.to_rfc3339()],
            )
            .unwrap();
        assert_eq!(f.sweep(f.now, &[]).archived_quests, 1);
        let listed = f.storage.list_archived().unwrap();
        assert!(listed.iter().any(|i| i.id == "wt" && i.has_worktree));
        let wts = f
            .storage
            .archived_worktrees(ArchivedKind::Quest, "wt")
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
        assert!(f.storage.is_archived(ArchivedKind::Quest, "q").unwrap());

        f.storage.restore_session("s", f.now).unwrap();
        f.storage.restore_quest("q", f.now).unwrap();

        assert!(!f.storage.is_archived(ArchivedKind::Session, "s").unwrap());
        assert!(!f.storage.is_archived(ArchivedKind::Quest, "q").unwrap());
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
        assert_eq!(r.archived_quests, 0);
        assert!(f.archived("sessions", "standalone-old"));
        assert!(!f.archived("quests", "q-old"));
        assert!(!f.archived("sessions", "q-session-old"));
    }
}
