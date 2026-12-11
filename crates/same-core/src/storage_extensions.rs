use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, Transaction, TransactionBehavior};
use std::sync::Arc;

pub struct ExtensionMigration {
    pub version: i64,
    pub description: &'static str,
    pub apply: fn(&Transaction<'_>) -> Result<()>,
}

pub struct ExtensionSchema {
    pub extension_id: &'static str,
    pub default_enabled: bool,
    pub migrations: &'static [ExtensionMigration],
}

#[derive(Default)]
pub struct StorageExtensions<'a> {
    pub schemas: &'a [ExtensionSchema],
    pub group_hooks: Vec<Arc<dyn SessionGroupHooks>>,
}

/// Maintains extension data associated with session groups. These hooks run
/// inside the kernel transaction, even when the extension is disabled.
/// Use the supplied transaction for database access.
pub trait SessionGroupHooks: Send + Sync {
    /// Repairs session links left by older clients after the extension schema is ready.
    fn clear_missing_session_groups(&self, tx: &Transaction<'_>) -> Result<()>;

    fn rebase_scratch_paths(
        &self,
        tx: &Transaction<'_>,
        project_id: &str,
        old_root: &str,
        new_root: &str,
    ) -> Result<()>;

    fn on_group_sessions_unarchived(&self, tx: &Transaction<'_>, group_id: &str) -> Result<()>;

    fn archive_groups(
        &self,
        tx: &Transaction<'_>,
        cutoff: &str,
        now: &str,
        protected: &[String],
        report: &mut crate::RetentionReport,
    ) -> Result<()>;

    fn list_archived_groups(&self, conn: &Connection) -> Result<Vec<crate::ArchivedItem>>;

    fn is_group_archived(&self, conn: &Connection, group_id: &str) -> Result<bool>;
}

pub(crate) fn migrate_extensions(conn: &mut Connection, schemas: &[ExtensionSchema]) -> Result<()> {
    for schema in schemas {
        let mut migrations: Vec<_> = schema.migrations.iter().collect();
        migrations.sort_by_key(|migration| migration.version);
        for migration in migrations {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let applied = tx
                .prepare(
                    "SELECT 1 FROM extension_migrations WHERE extension_id = ?1 AND version = ?2",
                )?
                .exists(params![schema.extension_id, migration.version])?;
            if !applied {
                (migration.apply)(&tx).with_context(|| {
                    format!(
                        "Extension {} migration {} ({}) failed",
                        schema.extension_id, migration.version, migration.description
                    )
                })?;
                tx.execute(
                    "INSERT INTO extension_migrations (extension_id, version, applied_at)
                     VALUES (?1, ?2, ?3)",
                    params![
                        schema.extension_id,
                        migration.version,
                        Utc::now().to_rfc3339()
                    ],
                )?;
            }
            tx.commit()?;
        }
        conn.execute(
            "INSERT OR IGNORE INTO extensions (id, enabled, updated_at) VALUES (?1, ?2, ?3)",
            params![
                schema.extension_id,
                schema.default_enabled,
                Utc::now().to_rfc3339()
            ],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Storage;

    const EXTENSION_ID: &str = "dev.example.sample";
    const CREATE: ExtensionMigration = ExtensionMigration {
        version: 1,
        description: "create data table",
        apply: |tx| {
            tx.execute("CREATE TABLE sample_data (value TEXT)", [])?;
            Ok(())
        },
    };
    const INSERT: ExtensionMigration = ExtensionMigration {
        version: 2,
        description: "insert data",
        apply: |tx| {
            tx.execute("INSERT INTO sample_data VALUES ('original')", [])?;
            Ok(())
        },
    };
    const FAIL: ExtensionMigration = ExtensionMigration {
        version: 3,
        description: "fail after updating data",
        apply: |tx| {
            tx.execute("UPDATE sample_data SET value = 'partial'", [])?;
            anyhow::bail!("simulated failure")
        },
    };
    const RETRY: ExtensionMigration = ExtensionMigration {
        version: 3,
        description: "retry update",
        apply: |tx| {
            tx.execute("UPDATE sample_data SET value = 'updated'", [])?;
            Ok(())
        },
    };

    #[test]
    fn migrations_are_ordered_idempotent_and_can_retry_after_rollback() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let mut conn = storage.conn.lock().unwrap();
        let mut schema = ExtensionSchema {
            extension_id: EXTENSION_ID,
            default_enabled: false,
            migrations: &[INSERT, CREATE],
        };
        migrate_extensions(&mut conn, std::slice::from_ref(&schema))?;

        // Changing the manifest default must preserve the stored setting.
        schema.default_enabled = true;
        schema.migrations = &[FAIL, INSERT, CREATE];
        let error = migrate_extensions(&mut conn, std::slice::from_ref(&schema)).unwrap_err();
        assert!(error.to_string().contains("migration 3"));

        let state = |conn: &Connection| -> Result<(String, i64, bool)> {
            Ok(conn.query_row(
                "SELECT (SELECT value FROM sample_data),
                        (SELECT count(*) FROM extension_migrations WHERE extension_id = ?1),
                        (SELECT enabled FROM extensions WHERE id = ?1)",
                [EXTENSION_ID],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?)
        };
        assert_eq!(state(&conn)?, ("original".into(), 2, false));

        schema.migrations = &[RETRY, INSERT, CREATE];
        migrate_extensions(&mut conn, &[schema])?;
        assert_eq!(state(&conn)?, ("updated".into(), 3, false));
        assert_eq!(
            conn.query_row("SELECT count(*) FROM sample_data", [], |row| row
                .get::<_, i64>(0))?,
            1
        );
        Ok(())
    }
}
