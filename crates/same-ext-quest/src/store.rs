use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use same_core::{retention::delete_sessions_tx, storage::set_session_group_tx, Storage};

/// Storage operations owned by the Quest extension.
pub trait QuestStore {
    /// Brings an archived Quest back with its sessions.
    fn restore_quest(&self, quest_id: &str, now: DateTime<Utc>) -> Result<()>;

    /// Deletes an archived Quest and its sessions now (from the Settings list).
    /// Returns `Ok(false)` without deleting if the Quest is no longer archived.
    fn delete_archived_quest(&self, quest_id: &str) -> Result<bool>;

    fn set_quest_pinned(&self, quest_id: &str, pinned: bool) -> Result<()>;

    /// Every session of a Quest, archived or not.
    fn quest_session_ids(&self, quest_id: &str) -> Result<Vec<String>>;

    fn delete_quest(&self, quest_id: &str) -> Result<()> {
        self.delete_quests(&[quest_id])
    }

    /// Deletes Quests atomically, keeping their sessions as standalone chats.
    fn delete_quests(&self, quest_ids: &[&str]) -> Result<()>;
}

impl QuestStore for Storage {
    fn restore_quest(&self, quest_id: &str, now: DateTime<Utc>) -> Result<()> {
        self.with_tx(TransactionBehavior::Deferred, |tx| {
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
            Ok(())
        })
    }

    fn delete_archived_quest(&self, quest_id: &str) -> Result<bool> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {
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
            delete_archived_group(tx, quest_id)?;
            Ok(true)
        })
    }

    fn set_quest_pinned(&self, quest_id: &str, pinned: bool) -> Result<()> {
        if pinned {
            self.with_tx(TransactionBehavior::Immediate, |tx| {
                tx.execute(
                    "UPDATE quests SET pinned = 1, archived = 0, archived_at = NULL WHERE id = ?1",
                    params![quest_id],
                )?;
                tx.execute(
                    "UPDATE sessions SET archived = 0, archived_at = NULL WHERE quest_id = ?1",
                    params![quest_id],
                )?;
                Ok(())
            })?;
        } else {
            self.with_conn(|conn| {
                conn.execute(
                    "UPDATE quests SET pinned = 0 WHERE id = ?1",
                    params![quest_id],
                )?;
                Ok(())
            })?;
        }
        Ok(())
    }

    fn quest_session_ids(&self, quest_id: &str) -> Result<Vec<String>> {
        self.with_conn(|conn| group_sessions(conn, quest_id))
    }

    fn delete_quests(&self, quest_ids: &[&str]) -> Result<()> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            for quest_id in quest_ids {
                delete_quest_tx(tx, quest_id)?;
            }
            Ok(())
        })
    }
}

fn delete_quest_tx(tx: &Transaction<'_>, quest_id: &str) -> Result<()> {
    let active: bool = tx.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM quest_runs WHERE quest_id = ?1 AND status IN ('running', 'pausing')
         ) OR EXISTS (
             SELECT 1 FROM quest_tasks WHERE quest_id = ?1 AND active_attempt_id IS NOT NULL
         )",
        [quest_id],
        |row| row.get(0),
    )?;
    if active {
        anyhow::bail!(
            "Cannot delete Quest while Party Execution is active; pause and stop all running tasks first"
        );
    }
    for session_id in group_sessions(tx, quest_id)? {
        set_session_group_tx(tx, &session_id, None)?;
    }
    tx.execute("DELETE FROM quests WHERE id = ?1", [quest_id])?;
    Ok(())
}

fn group_sessions(conn: &Connection, quest_id: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT id FROM sessions WHERE quest_id = ?1")?;
    let rows = stmt.query_map([quest_id], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn delete_archived_group(tx: &Transaction<'_>, quest_id: &str) -> Result<()> {
    delete_sessions_tx(tx, &group_sessions(tx, quest_id)?)?;
    tx.execute("DELETE FROM quests WHERE id = ?1", [quest_id])?;
    Ok(())
}
