use crate::Storage;
use anyhow::{bail, Result};
use rusqlite::{params, Connection, OptionalExtension};
use same_ext_api::MAX_CHAT_INLINE_STATE_BYTES;
use serde_json::{Map, Value};

pub(crate) fn ensure_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(&format!(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_session_id ON messages(session_id, id);
         CREATE TABLE IF NOT EXISTS chat_inline_state (
             session_id TEXT NOT NULL,
             message_id TEXT NOT NULL,
             block_index INTEGER NOT NULL CHECK(block_index BETWEEN 0 AND 4294967295),
             state_json TEXT NOT NULL CHECK(length(CAST(state_json AS BLOB)) <= {MAX_CHAT_INLINE_STATE_BYTES}),
             PRIMARY KEY(session_id, message_id, block_index),
             FOREIGN KEY(session_id, message_id) REFERENCES messages(session_id, id) ON DELETE CASCADE
         ) WITHOUT ROWID;"
    ))?;
    Ok(())
}

impl Storage {
    pub fn save_chat_inline_state(
        &self,
        session_id: &str,
        message_id: &str,
        block_index: u32,
        state: &Map<String, Value>,
    ) -> Result<()> {
        let json = serde_json::to_string(state)?;
        if json.len() > MAX_CHAT_INLINE_STATE_BYTES {
            bail!("chat inline state exceeds byte limit");
        }
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO chat_inline_state VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(session_id, message_id, block_index)
                 DO UPDATE SET state_json = excluded.state_json",
                params![session_id, message_id, block_index, json],
            )?;
            Ok(())
        })
    }

    pub fn load_chat_inline_state(
        &self,
        session_id: &str,
        message_id: &str,
        block_index: u32,
    ) -> Result<Option<Map<String, Value>>> {
        self.with_conn(|conn| {
            let json: Option<String> = conn
                .query_row(
                    "SELECT state_json FROM chat_inline_state
                     WHERE session_id = ?1 AND message_id = ?2 AND block_index = ?3",
                    params![session_id, message_id, block_index],
                    |row| row.get(0),
                )
                .optional()?;
            json.map(|json| serde_json::from_str(&json))
                .transpose()
                .map_err(Into::into)
        })
    }

    pub fn delete_chat_inline_state(
        &self,
        session_id: &str,
        message_id: &str,
        block_index: u32,
    ) -> Result<bool> {
        self.with_conn(|conn| {
            Ok(conn.execute(
                "DELETE FROM chat_inline_state
                 WHERE session_id = ?1 AND message_id = ?2 AND block_index = ?3",
                params![session_id, message_id, block_index],
            )? != 0)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Message, MessageRole};

    #[test]
    fn state_is_block_scoped_bounded_and_cascades() -> Result<()> {
        let db = Storage::open_in_memory()?;
        let workspace = db.create_workspace("workspace")?;
        let project = db.create_project(&workspace.id, "project", "/tmp", "")?;
        let session = db.create_session(&project.id, None, "chat", "test", None)?;
        let other = db.create_session(&project.id, None, "other", "test", None)?;
        let message = Message {
            id: "message".into(),
            session_id: session.id.clone(),
            role: MessageRole::Assistant,
            content: "```same-ui\noriginal\n```".into(),
            thinking: None,
            tool_calls: Vec::new(),
            provider_id: None,
            model: None,
            created_at: chrono::Utc::now(),
        };
        db.append_message(&message)?;
        let sid = &session.id;
        let mid = &message.id;
        let state = Map::from_iter([("count".into(), Value::from(3))]);
        db.save_chat_inline_state(sid, mid, 0, &state)?;
        db.save_chat_inline_state(sid, mid, 1, &state)?;
        let updated = Map::from_iter([("count".into(), Value::from(4))]);
        db.save_chat_inline_state(sid, mid, 0, &updated)?;
        assert!(db
            .save_chat_inline_state(&other.id, mid, 0, &state)
            .is_err());
        let oversized = Map::from_iter([(
            "x".into(),
            Value::from("日".repeat(MAX_CHAT_INLINE_STATE_BYTES / 3)),
        )]);
        assert!(db.save_chat_inline_state(sid, mid, 0, &oversized).is_err());
        assert_eq!(db.load_chat_inline_state(sid, mid, 0)?, Some(updated));
        assert!(db.delete_chat_inline_state(sid, mid, 0)?);
        assert!(!db.delete_chat_inline_state(sid, mid, 0)?);
        assert_eq!(db.load_chat_inline_state(sid, mid, 1)?, Some(state));
        assert_eq!(db.list_messages(sid)?[0].content, message.content);
        db.with_conn(|conn| {
            conn.execute("DELETE FROM messages WHERE id = ?1", [mid])?;
            Ok(())
        })?;
        assert!(db.load_chat_inline_state(sid, mid, 1)?.is_none());
        Ok(())
    }
}
