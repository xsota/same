use anyhow::{anyhow, bail, Result};
use chrono::Utc;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use same_ext_api::{
    CapabilityGrant, ExtensionLogEntry, ExtensionLogLevel, ExtensionRuntimeStatus,
    MAX_STORAGE_QUOTA_KB,
};
use std::sync::Arc;

use crate::context::ContextManager;
use crate::storage::Storage;

pub const MAX_KV_KEY_LEN: usize = 256;
pub const MAX_LOGS_PER_EXTENSION: i64 = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledExtensionRecord {
    pub id: String,
    pub kind: String,
    pub version: String,
    pub manifest_toml: String,
    pub package_dir: String,
    pub sha256: String,
    pub runtime_status: ExtensionRuntimeStatus,
    pub fault_reason: Option<String>,
    pub installed_at: String,
    pub updated_at: String,
    pub previous_version: Option<String>,
    pub previous_backup_dir: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExtensionDataSnapshot {
    pub kv: Vec<(String, Vec<u8>, String)>,
    pub migrations: Vec<(i64, String)>,
    pub settings: Vec<(String, String, String)>,
}

/// Namespaced, quota-enforced Key-Value storage handle bound to a single `extension_id`.
/// Guests never choose the namespace and never access SQLite directly.
#[derive(Clone)]
pub struct ExtensionStorageHandle {
    storage: Arc<Storage>,
    extension_id: String,
    quota_bytes: usize,
}

impl ExtensionStorageHandle {
    pub fn new(storage: Arc<Storage>, extension_id: impl Into<String>, quota_bytes: usize) -> Self {
        let cap = MAX_STORAGE_QUOTA_KB as usize * 1024;
        Self {
            storage,
            extension_id: extension_id.into(),
            quota_bytes: quota_bytes.min(cap),
        }
    }

    pub fn extension_id(&self) -> &str {
        &self.extension_id
    }

    pub fn quota_bytes(&self) -> usize {
        self.quota_bytes
    }

    pub fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        validate_kv_key(key)?;
        let conn = self.storage.conn.lock().unwrap();
        let val: Option<Vec<u8>> = conn
            .query_row(
                "SELECT value FROM extension_kv WHERE extension_id = ?1 AND key = ?2",
                params![self.extension_id, key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(val)
    }

    pub fn get_string(&self, key: &str) -> Result<Option<String>> {
        match self.get(key)? {
            Some(bytes) => Ok(Some(String::from_utf8(bytes)?)),
            None => Ok(None),
        }
    }

    pub fn set(&self, key: &str, value: &[u8]) -> Result<()> {
        validate_kv_key(key)?;
        if value.len() > self.quota_bytes {
            bail!(
                "storage quota exceeded for {}: value size {} exceeds quota {} bytes",
                self.extension_id,
                value.len(),
                self.quota_bytes
            );
        }
        let now = Utc::now().to_rfc3339();
        let mut conn = self.storage.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let other_bytes: i64 = tx.query_row(
            "SELECT COALESCE(SUM(byte_size), 0) FROM extension_kv WHERE extension_id = ?1 AND key != ?2",
            params![self.extension_id, key],
            |r| r.get(0),
        )?;
        let next_total = (other_bytes.max(0) as usize).saturating_add(value.len());
        if next_total > self.quota_bytes {
            bail!(
                "storage quota exceeded for {}: {} bytes needed > {} bytes limit",
                self.extension_id,
                next_total,
                self.quota_bytes
            );
        }
        tx.execute(
            "INSERT INTO extension_kv (extension_id, key, value, byte_size, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(extension_id, key) DO UPDATE SET
                 value = excluded.value,
                 byte_size = excluded.byte_size,
                 updated_at = excluded.updated_at",
            params![
                self.extension_id,
                key,
                value,
                value.len() as i64,
                now
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn delete(&self, key: &str) -> Result<bool> {
        validate_kv_key(key)?;
        let conn = self.storage.conn.lock().unwrap();
        let affected = conn.execute(
            "DELETE FROM extension_kv WHERE extension_id = ?1 AND key = ?2",
            params![self.extension_id, key],
        )?;
        Ok(affected > 0)
    }

    pub fn list_keys(&self, prefix: Option<&str>) -> Result<Vec<String>> {
        if let Some(p) = prefix {
            if p.len() > MAX_KV_KEY_LEN {
                bail!("key prefix too long");
            }
        }
        let conn = self.storage.conn.lock().unwrap();
        let mut keys = Vec::new();
        if let Some(p) = prefix.filter(|s| !s.is_empty()) {
            let escaped = crate::memory::escape_like_pattern(p);
            let pattern = format!("{escaped}%");
            let mut stmt = conn.prepare(
                "SELECT key FROM extension_kv
                 WHERE extension_id = ?1 AND key LIKE ?2 ESCAPE '\\'
                 ORDER BY key ASC",
            )?;
            let rows = stmt.query_map(params![self.extension_id, pattern], |r| r.get(0))?;
            for row in rows {
                keys.push(row?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT key FROM extension_kv WHERE extension_id = ?1 ORDER BY key ASC",
            )?;
            let rows = stmt.query_map(params![self.extension_id], |r| r.get(0))?;
            for row in rows {
                keys.push(row?);
            }
        }
        Ok(keys)
    }

    pub fn usage_bytes(&self) -> Result<usize> {
        let conn = self.storage.conn.lock().unwrap();
        let total: i64 = conn.query_row(
            "SELECT COALESCE(SUM(byte_size), 0) FROM extension_kv WHERE extension_id = ?1",
            params![self.extension_id],
            |r| r.get(0),
        )?;
        Ok(total.max(0) as usize)
    }

    pub fn clear_all(&self) -> Result<()> {
        let conn = self.storage.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM extension_kv WHERE extension_id = ?1",
            params![self.extension_id],
        )?;
        Ok(())
    }
}

fn validate_kv_key(key: &str) -> Result<()> {
    if key.is_empty() || key.len() > MAX_KV_KEY_LEN {
        bail!("extension storage key length must be 1..={MAX_KV_KEY_LEN}");
    }
    if key.chars().any(|c| c.is_control()) {
        bail!("extension storage key must not contain control characters");
    }
    Ok(())
}

impl Storage {
    pub fn storage_handle_for_extension(
        self: &Arc<Self>,
        extension_id: &str,
        quota_bytes: usize,
    ) -> ExtensionStorageHandle {
        ExtensionStorageHandle::new(Arc::clone(self), extension_id, quota_bytes)
    }

    pub fn upsert_installed_extension(&self, rec: &InstalledExtensionRecord) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO installed_extensions (
                id, kind, version, manifest_toml, package_dir, sha256,
                runtime_status, fault_reason, installed_at, updated_at,
                previous_version, previous_backup_dir
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(id) DO UPDATE SET
                kind = excluded.kind,
                version = excluded.version,
                manifest_toml = excluded.manifest_toml,
                package_dir = excluded.package_dir,
                sha256 = excluded.sha256,
                runtime_status = excluded.runtime_status,
                fault_reason = excluded.fault_reason,
                updated_at = excluded.updated_at,
                previous_version = excluded.previous_version,
                previous_backup_dir = excluded.previous_backup_dir",
            params![
                rec.id,
                rec.kind,
                rec.version,
                rec.manifest_toml,
                rec.package_dir,
                rec.sha256,
                rec.runtime_status.as_str(),
                rec.fault_reason,
                rec.installed_at,
                rec.updated_at,
                rec.previous_version,
                rec.previous_backup_dir,
            ],
        )?;
        Ok(())
    }

    pub fn get_installed_extension(&self, id: &str) -> Result<Option<InstalledExtensionRecord>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, kind, version, manifest_toml, package_dir, sha256,
                    runtime_status, fault_reason, installed_at, updated_at,
                    previous_version, previous_backup_dir
             FROM installed_extensions WHERE id = ?1",
            params![id],
            row_to_installed_extension,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_installed_extensions(&self) -> Result<Vec<InstalledExtensionRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, kind, version, manifest_toml, package_dir, sha256,
                    runtime_status, fault_reason, installed_at, updated_at,
                    previous_version, previous_backup_dir
             FROM installed_extensions ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], row_to_installed_extension)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn set_extension_runtime_status(
        &self,
        id: &str,
        status: ExtensionRuntimeStatus,
        fault_reason: Option<&str>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE installed_extensions
             SET runtime_status = ?2, fault_reason = ?3, updated_at = ?4
             WHERE id = ?1",
            params![id, status.as_str(), fault_reason, now],
        )?;
        Ok(())
    }

    pub fn get_extension_runtime_status(
        &self,
        id: &str,
    ) -> Result<Option<(ExtensionRuntimeStatus, Option<String>)>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT runtime_status, fault_reason FROM installed_extensions WHERE id = ?1",
            params![id],
            |r| {
                let status: String = r.get(0)?;
                let reason: Option<String> = r.get(1)?;
                Ok((ExtensionRuntimeStatus::parse(&status), reason))
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn set_extension_capabilities(
        &self,
        extension_id: &str,
        grants: &[CapabilityGrant],
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM extension_capabilities WHERE extension_id = ?1",
            params![extension_id],
        )?;
        for grant in grants {
            tx.execute(
                "INSERT INTO extension_capabilities (extension_id, capability, scope, granted, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    extension_id,
                    grant.capability,
                    grant.scope,
                    if grant.granted { 1_i64 } else { 0_i64 },
                    now,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn set_extension_capability_granted(
        &self,
        extension_id: &str,
        capability: &str,
        scope: &str,
        granted: bool,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO extension_capabilities (extension_id, capability, scope, granted, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(extension_id, capability, scope) DO UPDATE SET
                 granted = excluded.granted,
                 updated_at = excluded.updated_at",
            params![
                extension_id,
                capability,
                scope,
                if granted { 1_i64 } else { 0_i64 },
                now,
            ],
        )?;
        Ok(())
    }

    pub fn get_extension_capabilities(&self, extension_id: &str) -> Result<Vec<CapabilityGrant>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT capability, scope, granted
             FROM extension_capabilities
             WHERE extension_id = ?1
             ORDER BY capability ASC, scope ASC",
        )?;
        let rows = stmt.query_map(params![extension_id], |r| {
            let granted: i64 = r.get(2)?;
            Ok(CapabilityGrant {
                capability: r.get(0)?,
                scope: r.get(1)?,
                granted: granted != 0,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Fail-Closed capability check: missing rows return `false`.
    pub fn has_extension_capability(
        &self,
        extension_id: &str,
        capability: &str,
        scope: &str,
    ) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let granted: Option<i64> = conn
            .query_row(
                "SELECT granted FROM extension_capabilities
                 WHERE extension_id = ?1 AND capability = ?2 AND scope = ?3",
                params![extension_id, capability, scope],
                |r| r.get(0),
            )
            .optional()?;
        Ok(granted.is_some_and(|v| v != 0))
    }

    pub fn get_extension_setting(&self, extension_id: &str, key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT value_json FROM extension_settings WHERE extension_id = ?1 AND key = ?2",
            params![extension_id, key],
            |r| r.get(0),
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn get_extension_settings(
        &self,
        extension_id: &str,
    ) -> Result<std::collections::BTreeMap<String, String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT key, value_json FROM extension_settings WHERE extension_id = ?1 ORDER BY key ASC",
        )?;
        let rows = stmt.query_map(params![extension_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut map = std::collections::BTreeMap::new();
        for row in rows {
            let (k, v) = row?;
            map.insert(k, v);
        }
        Ok(map)
    }

    pub fn set_extension_setting(
        &self,
        extension_id: &str,
        key: &str,
        value_json: &str,
    ) -> Result<()> {
        validate_kv_key(key)?;
        if value_json.len() > 16_384 {
            bail!("extension setting value exceeds 16 KiB");
        }
        serde_json::from_str::<serde_json::Value>(value_json)
            .map_err(|e| anyhow!("invalid JSON for extension setting {key:?}: {e}"))?;
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO extension_settings (extension_id, key, value_json, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(extension_id, key) DO UPDATE SET
                 value_json = excluded.value_json,
                 updated_at = excluded.updated_at",
            params![extension_id, key, value_json, now],
        )?;
        Ok(())
    }

    pub fn append_extension_log(
        &self,
        extension_id: &str,
        level: ExtensionLogLevel,
        message: &str,
    ) -> Result<()> {
        let sanitized = ContextManager::redact_secrets(message);
        let bounded: String = sanitized.chars().take(1024).collect();
        let now = Utc::now().to_rfc3339();
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO extension_logs (extension_id, level, message, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![extension_id, level.as_str(), bounded, now],
        )?;
        tx.execute(
            "DELETE FROM extension_logs
             WHERE extension_id = ?1
               AND id NOT IN (
                   SELECT id FROM extension_logs
                   WHERE extension_id = ?1
                   ORDER BY id DESC
                   LIMIT ?2
               )",
            params![extension_id, MAX_LOGS_PER_EXTENSION],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn list_extension_logs(
        &self,
        extension_id: &str,
        limit: usize,
    ) -> Result<Vec<ExtensionLogEntry>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, extension_id, level, message, created_at
             FROM extension_logs
             WHERE extension_id = ?1
             ORDER BY id DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![extension_id, limit as i64], |r| {
            let lvl: String = r.get(2)?;
            Ok(ExtensionLogEntry {
                id: r.get(0)?,
                extension_id: r.get(1)?,
                level: ExtensionLogLevel::parse(&lvl),
                message: r.get(3)?,
                created_at: r.get(4)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn clear_extension_logs(&self, extension_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM extension_logs WHERE extension_id = ?1",
            params![extension_id],
        )?;
        Ok(())
    }

    pub fn current_extension_schema_version(&self, extension_id: &str) -> Result<u32> {
        let conn = self.conn.lock().unwrap();
        let ver: Option<i64> = conn
            .query_row(
                "SELECT MAX(version) FROM extension_migrations WHERE extension_id = ?1",
                params![extension_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(ver.unwrap_or(0).max(0) as u32)
    }

    pub fn record_extension_schema_version(&self, extension_id: &str, version: u32) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO extension_migrations (extension_id, version, applied_at)
             VALUES (?1, ?2, ?3)",
            params![extension_id, version as i64, now],
        )?;
        Ok(())
    }

    /// Snapshots an extension's KV, migration, and settings rows in memory for rollback on failed updates.
    pub fn snapshot_extension_state(&self, extension_id: &str) -> Result<ExtensionDataSnapshot> {
        let conn = self.conn.lock().unwrap();
        let mut kv_stmt = conn.prepare(
            "SELECT key, value, updated_at FROM extension_kv WHERE extension_id = ?1",
        )?;
        let kv = kv_stmt
            .query_map(params![extension_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut mig_stmt = conn.prepare(
            "SELECT version, applied_at FROM extension_migrations WHERE extension_id = ?1",
        )?;
        let migrations = mig_stmt
            .query_map(params![extension_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut settings_stmt = conn.prepare(
            "SELECT key, value_json, updated_at FROM extension_settings WHERE extension_id = ?1",
        )?;
        let settings = settings_stmt
            .query_map(params![extension_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ExtensionDataSnapshot {
            kv,
            migrations,
            settings,
        })
    }

    pub fn restore_extension_state(
        &self,
        extension_id: &str,
        snapshot: &ExtensionDataSnapshot,
    ) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM extension_kv WHERE extension_id = ?1",
            params![extension_id],
        )?;
        for (key, value, updated_at) in &snapshot.kv {
            tx.execute(
                "INSERT INTO extension_kv (extension_id, key, value, byte_size, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![extension_id, key, value, value.len() as i64, updated_at],
            )?;
        }
        tx.execute(
            "DELETE FROM extension_migrations WHERE extension_id = ?1",
            params![extension_id],
        )?;
        for (version, applied_at) in &snapshot.migrations {
            tx.execute(
                "INSERT INTO extension_migrations (extension_id, version, applied_at)
                 VALUES (?1, ?2, ?3)",
                params![extension_id, version, applied_at],
            )?;
        }
        tx.execute(
            "DELETE FROM extension_settings WHERE extension_id = ?1",
            params![extension_id],
        )?;
        for (key, value_json, updated_at) in &snapshot.settings {
            tx.execute(
                "INSERT INTO extension_settings (extension_id, key, value_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![extension_id, key, value_json, updated_at],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_extension_on_uninstall(
        &self,
        extension_id: &str,
        delete_user_data: bool,
    ) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM installed_extensions WHERE id = ?1",
            params![extension_id],
        )?;
        tx.execute(
            "DELETE FROM extensions WHERE id = ?1",
            params![extension_id],
        )?;
        tx.execute(
            "DELETE FROM extension_capabilities WHERE extension_id = ?1",
            params![extension_id],
        )?;
        if delete_user_data {
            tx.execute(
                "DELETE FROM extension_kv WHERE extension_id = ?1",
                params![extension_id],
            )?;
            tx.execute(
                "DELETE FROM extension_settings WHERE extension_id = ?1",
                params![extension_id],
            )?;
            tx.execute(
                "DELETE FROM extension_migrations WHERE extension_id = ?1",
                params![extension_id],
            )?;
            tx.execute(
                "DELETE FROM extension_logs WHERE extension_id = ?1",
                params![extension_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn extension_kv_usage_bytes(&self, extension_id: &str) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let total: i64 = conn.query_row(
            "SELECT COALESCE(SUM(byte_size), 0) FROM extension_kv WHERE extension_id = ?1",
            params![extension_id],
            |r| r.get(0),
        )?;
        Ok(total.max(0) as usize)
    }
}

fn row_to_installed_extension(r: &rusqlite::Row<'_>) -> rusqlite::Result<InstalledExtensionRecord> {
    let status_raw: String = r.get(6)?;
    Ok(InstalledExtensionRecord {
        id: r.get(0)?,
        kind: r.get(1)?,
        version: r.get(2)?,
        manifest_toml: r.get(3)?,
        package_dir: r.get(4)?,
        sha256: r.get(5)?,
        runtime_status: ExtensionRuntimeStatus::parse(&status_raw),
        fault_reason: r.get(7)?,
        installed_at: r.get(8)?,
        updated_at: r.get(9)?,
        previous_version: r.get(10)?,
        previous_backup_dir: r.get(11)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kv_storage_isolates_namespaces_and_enforces_quota() -> Result<()> {
        let storage = Arc::new(Storage::open_in_memory()?);
        let ext_a = storage.storage_handle_for_extension("dev.example.alpha", 128);
        let ext_b = storage.storage_handle_for_extension("dev.example.beta", 128);

        ext_a.set("token", b"secret-a")?;
        ext_b.set("token", b"secret-b")?;

        assert_eq!(ext_a.get_string("token")?.as_deref(), Some("secret-a"));
        assert_eq!(ext_b.get_string("token")?.as_deref(), Some("secret-b"));
        assert_eq!(ext_a.list_keys(None)?, vec!["token".to_string()]);

        // Quota enforcement: > 128 bytes total must fail without altering existing keys.
        assert!(ext_a.set("big", &[b'x'; 125]).is_err());
        assert_eq!(ext_a.get_string("token")?.as_deref(), Some("secret-a"));

        // Overwriting existing key accounts for replacement size rather than double-counting.
        ext_a.set("token", &[b'y'; 120])?;
        assert_eq!(ext_a.usage_bytes()?, 120);

        // Uninstall with keep vs delete data.
        storage.delete_extension_on_uninstall("dev.example.alpha", false)?;
        assert_eq!(ext_a.usage_bytes()?, 120);
        storage.delete_extension_on_uninstall("dev.example.alpha", true)?;
        assert_eq!(ext_a.usage_bytes()?, 0);
        assert_eq!(ext_b.get_string("token")?.as_deref(), Some("secret-b"));
        Ok(())
    }

    #[test]
    fn snapshot_and_restore_extension_state_covers_kv_migrations_and_settings() -> Result<()> {
        let storage = Arc::new(Storage::open_in_memory()?);
        let ext_id = "dev.example.state";
        let other_id = "dev.example.other";
        let kv = storage.storage_handle_for_extension(ext_id, 4096);
        let other_kv = storage.storage_handle_for_extension(other_id, 4096);

        kv.set("k1", b"v1")?;
        other_kv.set("k1", b"other")?;
        storage.record_extension_schema_version(ext_id, 1)?;
        storage.set_extension_setting(ext_id, "theme", "\"dark\"")?;
        storage.set_extension_setting(other_id, "theme", "\"light\"")?;

        let snap = storage.snapshot_extension_state(ext_id)?;

        // Mutate KV, migrations, and settings (overwrite + add new key).
        kv.set("k1", b"v2")?;
        kv.set("k2", b"added")?;
        storage.record_extension_schema_version(ext_id, 2)?;
        storage.set_extension_setting(ext_id, "theme", "\"solarized\"")?;
        storage.set_extension_setting(ext_id, "new_flag", "true")?;

        storage.restore_extension_state(ext_id, &snap)?;

        assert_eq!(kv.get_string("k1")?.as_deref(), Some("v1"));
        assert_eq!(kv.get("k2")?, None);
        assert_eq!(storage.current_extension_schema_version(ext_id)?, 1);
        assert_eq!(
            storage.get_extension_setting(ext_id, "theme")?.as_deref(),
            Some("\"dark\"")
        );
        assert_eq!(storage.get_extension_setting(ext_id, "new_flag")?, None);

        // Other extension namespace is untouched.
        assert_eq!(other_kv.get_string("k1")?.as_deref(), Some("other"));
        assert_eq!(
            storage.get_extension_setting(other_id, "theme")?.as_deref(),
            Some("\"light\"")
        );
        Ok(())
    }
}
