use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension};
pub use same_ext_api::{
    CapabilityGrant, ExtensionDescriptor, ExtensionId, ExtensionKind, ExtensionLogEntry,
    ExtensionLogLevel, ExtensionManifest, ExtensionRuntimeStatus, LocalizedText,
    OFFICIAL_EXTENSION_NAMESPACE,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

use crate::events::{EventBus, SameEvent};
use crate::storage::Storage;

/// Persisted enable/disable state row from SQLite `extensions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionState {
    pub id: String,
    pub enabled: bool,
    pub updated_at: DateTime<Utc>,
}

/// Combined descriptor + effective enabled state for Settings → Extensions UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionEntry {
    pub descriptor: ExtensionDescriptor,
    pub enabled: bool,
}

/// Minimal Phase 1 registry of built-in extensions backed by SQLite `extensions`.
#[derive(Debug, Clone)]
pub struct ExtensionRegistry {
    descriptors: Vec<ExtensionDescriptor>,
}

impl ExtensionRegistry {
    /// Constructs a registry from validated descriptors, rejecting duplicate IDs.
    pub fn from_descriptors(descriptors: Vec<ExtensionDescriptor>) -> Result<Self> {
        let mut seen = HashSet::with_capacity(descriptors.len());
        for desc in &descriptors {
            desc.validate()?;
            if !seen.insert(desc.id.clone()) {
                bail!("duplicate extension id {:?}", desc.id);
            }
        }
        Ok(Self { descriptors })
    }

    pub fn get(&self, id: &str) -> Option<&ExtensionDescriptor> {
        self.descriptors.iter().find(|d| d.id.as_str() == id)
    }

    /// Returns whether `id` is currently enabled, consulting SQLite `extensions` first and
    /// falling back to `descriptor.default_enabled` if no row exists yet. Unknown IDs return `false`.
    pub fn is_enabled(&self, storage: &Storage, id: &str) -> Result<bool> {
        if let Some(enabled) = storage.get_extension_enabled(id)? {
            return Ok(enabled);
        }
        Ok(self.get(id).map(|d| d.default_enabled).unwrap_or(false))
    }

    /// Lists all registered extensions with their effective enabled state from SQLite.
    pub fn list(&self, storage: &Storage) -> Result<Vec<ExtensionEntry>> {
        let states: HashMap<String, bool> = storage
            .list_extension_states()?
            .into_iter()
            .map(|s| (s.id, s.enabled))
            .collect();
        Ok(self
            .descriptors
            .iter()
            .cloned()
            .map(|descriptor| {
                let enabled = states
                    .get(descriptor.id.as_str())
                    .copied()
                    .unwrap_or(descriptor.default_enabled);
                ExtensionEntry {
                    descriptor,
                    enabled,
                }
            })
            .collect())
    }

    /// Persists the enabled state for a registered extension and emits
    /// [`SameEvent::ExtensionStateChanged`] when `events` is provided.
    pub fn set_enabled(
        &self,
        storage: &Storage,
        events: Option<&EventBus>,
        id: &str,
        enabled: bool,
    ) -> Result<()> {
        let desc = self
            .get(id)
            .ok_or_else(|| anyhow!("unknown extension id {:?}", id))?;
        storage.set_extension_enabled(desc.id.as_str(), enabled)?;
        if let Some(bus) = events {
            bus.publish(SameEvent::ExtensionStateChanged {
                extension_id: desc.id.as_str().to_string(),
                enabled,
            });
        }
        Ok(())
    }
}

impl Storage {
    /// Returns the persisted `enabled` flag for `id`, or `None` if no row exists.
    pub fn get_extension_enabled(&self, id: &str) -> Result<Option<bool>> {
        let conn = self.conn.lock().unwrap();
        let enabled: Option<i64> = conn
            .query_row(
                "SELECT enabled FROM extensions WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(enabled.map(|v| v != 0))
    }

    /// Returns whether `id` is enabled in SQLite `extensions` (Fail-Closed: missing row -> `false`).
    pub fn is_extension_enabled(&self, id: &str) -> Result<bool> {
        Ok(self.get_extension_enabled(id)?.unwrap_or(false))
    }

    /// Inserts or updates the persisted `enabled` state for `id` in SQLite `extensions`.
    pub fn set_extension_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let now_str = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO extensions (id, enabled, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET enabled = excluded.enabled, updated_at = excluded.updated_at",
            params![id, if enabled { 1_i64 } else { 0_i64 }, now_str],
        )?;
        Ok(())
    }

    /// Lists all persisted extension states from SQLite `extensions`, ordered by ID.
    pub fn list_extension_states(&self) -> Result<Vec<ExtensionState>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt =
            conn.prepare("SELECT id, enabled, updated_at FROM extensions ORDER BY id ASC")?;
        let rows = stmt.query_map([], |r| {
            let id: String = r.get(0)?;
            let enabled: i64 = r.get(1)?;
            let updated_at_raw: String = r.get(2)?;
            let updated_at = DateTime::parse_from_rfc3339(&updated_at_raw)
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            Ok(ExtensionState {
                id,
                enabled: enabled != 0,
                updated_at,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_id_validates_syntax_and_namespaces() {
        let sample = ExtensionId::parse("same.sample").unwrap();
        assert_eq!(sample.as_str(), "same.sample");
        assert_eq!(sample.namespace(), "same");
        assert!(sample.is_official_namespace());

        let third_party = ExtensionId::parse("dev.example.mini-game2").unwrap();
        assert_eq!(third_party.namespace(), "dev");
        assert!(!third_party.is_official_namespace());

        let four_segs = ExtensionId::parse("aa.bb.cc.dd").unwrap();
        assert_eq!(four_segs.as_str(), "aa.bb.cc.dd");

        for invalid in [
            "",
            "same",
            "a.b",                               // too short (< 5) & 1-char segments
            "same.q",                            // segment < 2 chars
            "Same.sample",                       // uppercase
            "same.sample_1",                     // underscore not allowed
            "same.sample/evil",                  // path separator
            "same..sample",                      // empty segment
            ".same.sample",                      // leading dot
            "same.sample.",                      // trailing dot
            "1same.sample",                      // starts with digit
            "same.1quest",                       // segment starts with digit
            "aa.bb.cc.dd.ee",                    // > 4 segments
            &format!("same.{}", "a".repeat(33)), // segment > 32 chars
            &format!("{}.{}.{}", "a".repeat(22), "b".repeat(22), "c".repeat(22)), // > 64 chars
        ] {
            assert!(
                ExtensionId::parse(invalid).is_err(),
                "expected {:?} to be rejected",
                invalid
            );
        }
    }

    #[test]
    fn manifest_parser_enforces_reserved_same_namespace_and_required_fields() {
        let valid_toml = r#"
id = "local.sample-tool"
version = "0.1.0"
kind = "native"
official = false

[name]
ja = "サンプル"
en = "Sample"

[description]
ja = "説明"
en = "Description"
"#;
        let parsed = ExtensionDescriptor::from_toml_str(valid_toml).unwrap();
        assert_eq!(parsed.id.as_str(), "local.sample-tool");
        assert!(parsed.default_enabled);

        // Non-official spoofing `same.*` must fail.
        let spoofed = valid_toml.replace("local.sample-tool", "same.spoof");
        assert!(ExtensionDescriptor::from_toml_str(&spoofed).is_err());

        // Official using non-`same.*` namespace must fail.
        let bad_official = valid_toml.replace("official = false", "official = true");
        assert!(ExtensionDescriptor::from_toml_str(&bad_official).is_err());

        // Empty localized text must fail.
        let empty_name = valid_toml.replace("en = \"Sample\"", "en = \"   \"");
        assert!(ExtensionDescriptor::from_toml_str(&empty_name).is_err());
    }
}
