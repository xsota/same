//! Archives idle sessions and invokes registered session-group retention hooks.

use crate::storage::Storage;
use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use rusqlite::{
    params, params_from_iter, Connection, OptionalExtension, Transaction, TransactionBehavior,
};

/// Session states that mean an agent is (or may be) still working.
pub const ACTIVE_SESSION_STATES: &str =
    "'running', 'waiting_for_approval', 'waiting_for_user_input', 'waiting_for_subagent'";

/// What one retention sweep did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetentionReport {
    pub archived_sessions: usize,
    pub archived_groups: usize,
    /// Sessions whose agent processes can be stopped after the sweep.
    pub newly_archived_session_ids: Vec<String>,
}

impl RetentionReport {
    pub fn is_empty(&self) -> bool {
        self.archived_sessions == 0 && self.archived_groups == 0
    }
}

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
    /// Whether the session or a session in this group owns a worktree.
    pub has_worktree: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchivedKind {
    Session,
    Group,
}

/// `id IN (?, ?, ...)` placeholders for `n` values (at least one, so the SQL
/// stays valid when nothing is protected).
pub fn placeholders(n: usize) -> String {
    vec!["?"; n.max(1)].join(", ")
}

/// The protected ids as query parameters (a never-matching id when empty).
pub fn protected_params(protected: &[String]) -> Vec<String> {
    if protected.is_empty() {
        vec![String::new()]
    } else {
        protected.to_vec()
    }
}

pub fn collect_ids(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params, |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Deletes sessions with what has no foreign key to them.
pub fn delete_sessions_tx(conn: &Transaction<'_>, ids: &[String]) -> Result<()> {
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

impl Storage {
    /// Archives idle sessions and, when enabled, eligible session groups in one transaction.
    pub fn apply_retention(
        &self,
        now: DateTime<Utc>,
        archive_after: Option<u32>,
        protected: &[String],
        include_groups: bool,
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

            if include_groups {
                for hook in &self.group_hooks {
                    hook.archive_groups(&tx, &cutoff, &now_s, protected, &mut report)?;
                }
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

    /// Archived items across all projects, most recently archived first.
    pub fn list_archived(&self) -> Result<Vec<ArchivedItem>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT s.id, s.project_id, p.name, s.title, s.archived_at,
                    EXISTS (SELECT 1 FROM session_workdirs w
                            WHERE w.session_id = s.id AND w.is_worktree = 1),
                    p.scratch != 0
             FROM sessions s JOIN projects p ON p.id = s.project_id
             WHERE s.archived = 1 AND s.quest_id IS NULL AND s.archived_at IS NOT NULL
             ORDER BY s.archived_at DESC",
        )?;
        let mut items = read_archived_items(&mut stmt, ArchivedKind::Session)?;
        for hook in &self.group_hooks {
            items.extend(hook.list_archived_groups(&conn)?);
        }
        items.sort_by_key(|item| std::cmp::Reverse(item.archived_at));
        Ok(items)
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

    pub fn is_archived(&self, kind: ArchivedKind, id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        if kind == ArchivedKind::Group {
            for hook in &self.group_hooks {
                if hook.is_group_archived(&conn, id)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        let sql = "SELECT archived FROM sessions WHERE id = ?1";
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
        delete_sessions_tx(&tx, &[session_id.to_string()])?;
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
            let group_id: Option<String> = tx
                .query_row(
                    "SELECT quest_id FROM sessions WHERE id = ?1",
                    params![session_id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            if let Some(group_id) = group_id {
                for hook in &self.group_hooks {
                    hook.on_group_sessions_unarchived(&tx, &group_id)?;
                }
                tx.execute(
                    "UPDATE sessions SET archived = 0, archived_at = NULL WHERE quest_id = ?1",
                    params![group_id],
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

    /// Worktrees to remove before deleting an archived item.
    pub fn archived_worktrees(
        &self,
        kind: ArchivedKind,
        id: &str,
    ) -> Result<Vec<crate::models::SessionWorkdir>> {
        let sessions = match kind {
            ArchivedKind::Session => vec![id.to_string()],
            ArchivedKind::Group => {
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

pub fn read_archived_items(
    stmt: &mut rusqlite::Statement<'_>,
    kind: ArchivedKind,
) -> Result<Vec<ArchivedItem>> {
    let rows = stmt.query_map([], |r| {
        let archived_at: String = r.get(4)?;
        Ok(ArchivedItem {
            kind,
            id: r.get(0)?,
            project_id: r.get(1)?,
            project_name: r.get(2)?,
            title: r.get(3)?,
            archived_at: DateTime::parse_from_rfc3339(&archived_at)
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now()),
            has_worktree: r.get::<_, i64>(5)? != 0,
            project_scratch: r.get::<_, i64>(6)? != 0,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}
