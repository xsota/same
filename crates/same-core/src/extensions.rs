use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;

use crate::events::{EventBus, SameEvent};
use crate::storage::Storage;

/// Official bundled Native Extension ID for Quest orchestration.
pub const QUEST_EXTENSION_ID: &str = "same.quest";

/// Reserved namespace prefix for official built-in SAME extensions.
pub const OFFICIAL_EXTENSION_NAMESPACE: &str = "same";

const BUNDLED_QUEST_MANIFEST_TOML: &str = concat!(
    "id = \"same.quest\"\n",
    "version = \"",
    env!("CARGO_PKG_VERSION"),
    "\"\n",
    "kind = \"native\"\n",
    "official = true\n",
    "default_enabled = true\n",
    "\n",
    "[name]\n",
    "ja = \"クエスト\"\n",
    "en = \"Quest\"\n",
    "\n",
    "[description]\n",
    "ja = \"Party Leader と Party Member による自律タスク実行・計画承認・ワークツリー管理\"\n",
    "en = \"Autonomous multi-agent task orchestration with plan approval and worktree management\"\n",
);

/// Validated extension identifier following `DESIGN.md` §5.1:
/// `^[a-z][a-z0-9-]{1,31}(\.[a-z][a-z0-9-]{1,31}){1,3}$` with total length 5..=64.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ExtensionId(String);

impl ExtensionId {
    pub fn parse(raw: &str) -> Result<Self> {
        validate_extension_id(raw)?;
        Ok(Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the leading namespace segment (e.g. `"same"` for `"same.quest"`).
    pub fn namespace(&self) -> &str {
        self.0.split('.').next().unwrap_or("")
    }

    /// Returns true if this ID is in the reserved `same.*` official namespace.
    pub fn is_official_namespace(&self) -> bool {
        self.namespace() == OFFICIAL_EXTENSION_NAMESPACE
    }
}

impl fmt::Display for ExtensionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for ExtensionId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ExtensionId {
    type Error = anyhow::Error;

    fn try_from(value: String) -> Result<Self> {
        validate_extension_id(&value)?;
        Ok(Self(value))
    }
}

impl From<ExtensionId> for String {
    fn from(id: ExtensionId) -> Self {
        id.0
    }
}

fn validate_extension_id(raw: &str) -> Result<()> {
    let len = raw.len();
    if !(5..=64).contains(&len) {
        bail!(
            "invalid extension id {:?}: length must be between 5 and 64 characters",
            raw
        );
    }
    if !raw.is_ascii() {
        bail!("invalid extension id {:?}: must be ASCII", raw);
    }
    let segments: Vec<&str> = raw.split('.').collect();
    if !(2..=4).contains(&segments.len()) {
        bail!(
            "invalid extension id {:?}: must contain 2 to 4 dot-separated segments",
            raw
        );
    }
    for seg in segments {
        if !(2..=32).contains(&seg.len()) {
            bail!(
                "invalid extension id {:?}: segment {:?} length must be between 2 and 32 characters",
                raw,
                seg
            );
        }
        let mut chars = seg.chars();
        let first = chars.next().unwrap();
        if !first.is_ascii_lowercase() {
            bail!(
                "invalid extension id {:?}: segment {:?} must start with a lowercase ASCII letter",
                raw,
                seg
            );
        }
        if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
            bail!(
                "invalid extension id {:?}: segment {:?} contains invalid characters (allowed: a-z, 0-9, '-')",
                raw,
                seg
            );
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionKind {
    /// Official Native Extension statically linked into SAME.
    Native,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalizedText {
    pub ja: String,
    pub en: String,
}

fn default_true() -> bool {
    true
}

/// Minimal extension manifest / descriptor used for bundled Native Extensions in Phase 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionDescriptor {
    pub id: ExtensionId,
    pub name: LocalizedText,
    pub description: LocalizedText,
    pub version: String,
    pub kind: ExtensionKind,
    pub official: bool,
    #[serde(default = "default_true")]
    pub default_enabled: bool,
}

impl ExtensionDescriptor {
    /// Parses and validates an extension descriptor from TOML.
    pub fn from_toml_str(input: &str) -> Result<Self> {
        let desc: Self =
            toml::from_str(input).context("failed to parse extension manifest TOML")?;
        desc.validate()?;
        Ok(desc)
    }

    pub fn validate(&self) -> Result<()> {
        if self.official && !self.id.is_official_namespace() {
            bail!(
                "official extension {:?} must use the reserved '{}.*' namespace",
                self.id,
                OFFICIAL_EXTENSION_NAMESPACE
            );
        }
        if !self.official && self.id.is_official_namespace() {
            bail!(
                "non-official extension {:?} cannot use the reserved '{}.*' namespace",
                self.id,
                OFFICIAL_EXTENSION_NAMESPACE
            );
        }
        if self.version.trim().is_empty() {
            bail!("extension {:?} version must not be empty", self.id);
        }
        if self.name.ja.trim().is_empty() || self.name.en.trim().is_empty() {
            bail!(
                "extension {:?} name must provide non-empty 'ja' and 'en' strings",
                self.id
            );
        }
        if self.description.ja.trim().is_empty() || self.description.en.trim().is_empty() {
            bail!(
                "extension {:?} description must provide non-empty 'ja' and 'en' strings",
                self.id
            );
        }
        Ok(())
    }
}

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
    /// Constructs the built-in registry containing official bundled extensions (`same.quest`).
    pub fn builtin() -> Self {
        let quest = ExtensionDescriptor::from_toml_str(BUNDLED_QUEST_MANIFEST_TOML)
            .expect("bundled same.quest manifest TOML must be valid");
        Self::from_descriptors(vec![quest]).expect("bundled extension descriptors must be unique")
    }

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
        let quest = ExtensionId::parse("same.quest").unwrap();
        assert_eq!(quest.as_str(), "same.quest");
        assert_eq!(quest.namespace(), "same");
        assert!(quest.is_official_namespace());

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
            "Same.quest",                        // uppercase
            "same.quest_1",                      // underscore not allowed
            "same.quest/evil",                   // path separator
            "same..quest",                       // empty segment
            ".same.quest",                       // leading dot
            "same.quest.",                       // trailing dot
            "1same.quest",                       // starts with digit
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

    #[test]
    fn builtin_registry_registers_same_quest_with_package_version() {
        let registry = ExtensionRegistry::builtin();
        let quest = registry
            .get(QUEST_EXTENSION_ID)
            .expect("same.quest missing");
        assert_eq!(quest.id.as_str(), QUEST_EXTENSION_ID);
        assert_eq!(quest.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(quest.kind, ExtensionKind::Native);
        assert!(quest.official);
        assert!(quest.default_enabled);
        assert!(!quest.name.ja.is_empty());
        assert!(!quest.name.en.is_empty());
    }

    #[test]
    fn from_descriptors_rejects_duplicate_ids() {
        let registry = ExtensionRegistry::builtin();
        let quest = registry.get(QUEST_EXTENSION_ID).unwrap().clone();
        assert!(ExtensionRegistry::from_descriptors(vec![quest.clone(), quest]).is_err());
    }
}
