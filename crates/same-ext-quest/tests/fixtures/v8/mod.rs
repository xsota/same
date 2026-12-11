use rusqlite::Connection;
use std::path::PathBuf;

pub struct Fixture {
    pub path: PathBuf,
    dir: PathBuf,
}

impl Fixture {
    pub fn new() -> anyhow::Result<Self> {
        let dir = std::env::temp_dir().join(format!("same-v8-fixture-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir)?;
        let fixture = Self {
            path: dir.join("fixture.db"),
            dir,
        };
        fixture.connect()?.execute_batch(concat!(
            include_str!("schema.sql"),
            "BEGIN;",
            include_str!("seed.sql"),
            "COMMIT;",
        ))?;
        Ok(fixture)
    }

    pub fn connect(&self) -> rusqlite::Result<Connection> {
        let conn = Connection::open(&self.path)?;
        conn.pragma_update(None, "foreign_keys", true)?;
        Ok(conn)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
