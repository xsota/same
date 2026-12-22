use crate::capabilities::{CapabilityKey, CapabilityRequest};
use crate::events::EventTopic;
use anyhow::{anyhow, bail, Context, Result};
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::fmt;

pub const OFFICIAL_EXTENSION_NAMESPACE: &str = "same";
pub const EXTENSION_API_VERSION: &str = "1.0.0";

pub const DEFAULT_MEMORY_LIMIT_MB: u32 = 32;
pub const MAX_MEMORY_LIMIT_MB: u32 = 128;
pub const DEFAULT_TIMEOUT_MS: u64 = 500;
pub const MAX_TIMEOUT_MS: u64 = 2000;
pub const DEFAULT_FUEL_LIMIT: u64 = 5_000_000;
pub const MAX_FUEL_LIMIT: u64 = 20_000_000;
pub const DEFAULT_STORAGE_QUOTA_KB: u32 = 4096;
pub const MAX_STORAGE_QUOTA_KB: u32 = 16_384;

/// Validated extension identifier:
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

    pub fn namespace(&self) -> &str {
        self.0.split('.').next().unwrap_or("")
    }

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionKind {
    /// Official Native Extension statically linked into SAME.
    Native,
    /// Sandboxed WebAssembly Component Model extension.
    #[default]
    Wasm,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalizedText {
    pub ja: String,
    pub en: String,
}

fn default_true() -> bool {
    true
}

fn default_false() -> bool {
    false
}

/// Minimal descriptor used in ExtensionRegistry listings (for both Native and WASM extensions).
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatibilitySpec {
    #[serde(default = "default_same_version_req")]
    pub same_version: String,
    #[serde(default = "default_api_version_req")]
    pub extension_api: String,
}

fn default_same_version_req() -> String {
    ">=0.20.0".to_string()
}

fn default_api_version_req() -> String {
    "^1.0.0".to_string()
}

impl Default for CompatibilitySpec {
    fn default() -> Self {
        Self {
            same_version: default_same_version_req(),
            extension_api: default_api_version_req(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeSpec {
    #[serde(default = "default_entrypoint")]
    pub entrypoint: String,
    #[serde(default = "default_memory_limit_mb")]
    pub memory_limit_mb: u32,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_fuel_limit")]
    pub fuel_limit: u64,
    #[serde(default = "default_storage_quota_kb")]
    pub storage_quota_kb: u32,
}

fn default_entrypoint() -> String {
    "extension.wasm".to_string()
}
fn default_memory_limit_mb() -> u32 {
    DEFAULT_MEMORY_LIMIT_MB
}
fn default_timeout_ms() -> u64 {
    DEFAULT_TIMEOUT_MS
}
fn default_fuel_limit() -> u64 {
    DEFAULT_FUEL_LIMIT
}
fn default_storage_quota_kb() -> u32 {
    DEFAULT_STORAGE_QUOTA_KB
}

impl Default for RuntimeSpec {
    fn default() -> Self {
        Self {
            entrypoint: default_entrypoint(),
            memory_limit_mb: DEFAULT_MEMORY_LIMIT_MB,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            fuel_limit: DEFAULT_FUEL_LIMIT,
            storage_quota_kb: DEFAULT_STORAGE_QUOTA_KB,
        }
    }
}

impl RuntimeSpec {
    pub fn effective_memory_bytes(&self) -> usize {
        let mb = self.memory_limit_mb.clamp(1, MAX_MEMORY_LIMIT_MB) as usize;
        mb * 1024 * 1024
    }

    pub fn effective_timeout_ms(&self) -> u64 {
        self.timeout_ms.clamp(20, MAX_TIMEOUT_MS)
    }

    pub fn effective_fuel_limit(&self) -> u64 {
        self.fuel_limit.clamp(10_000, MAX_FUEL_LIMIT)
    }

    pub fn effective_storage_quota_bytes(&self) -> usize {
        let kb = self.storage_quota_kb.clamp(64, MAX_STORAGE_QUOTA_KB) as usize;
        kb * 1024
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CapabilitiesSpec {
    #[serde(default)]
    pub ui: bool,
    #[serde(default)]
    pub storage: bool,
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub mcp_tools: bool,
    #[serde(default)]
    pub session_metadata: bool,
    #[serde(default)]
    pub notifications: bool,
    #[serde(default)]
    pub settings: bool,

    // Forbidden capabilities: rejected if requested (`= true`).
    #[serde(default)]
    pub conversation_body: bool,
    #[serde(default)]
    pub filesystem: bool,
    #[serde(default)]
    pub network: bool,
    #[serde(default)]
    pub process_exec: bool,
    #[serde(default)]
    pub credentials: bool,
    #[serde(default)]
    pub approval_delegation: bool,

    #[serde(flatten)]
    pub unknown: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewContribution {
    pub id: String,
    pub label: LocalizedText,
    #[serde(default)]
    pub tooltip: Option<LocalizedText>,
    #[serde(default)]
    pub icon: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarContribution {
    pub id: String,
    pub label: LocalizedText,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelContribution {
    pub id: String,
    pub label: LocalizedText,
    #[serde(default)]
    pub icon: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandContribution {
    pub id: String,
    pub label: LocalizedText,
    #[serde(default)]
    pub hint: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpToolContribution {
    pub name: String,
    pub description: String,
    #[serde(default = "default_empty_object")]
    pub input_schema: Value,
    #[serde(default)]
    pub read_only: bool,
}

fn default_empty_object() -> Value {
    serde_json::json!({
        "type": "object",
        "properties": {},
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingFieldKind {
    Boolean,
    String,
    Integer,
    Select,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingSelectOption {
    pub value: String,
    pub label: LocalizedText,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingFieldSchema {
    pub key: String,
    pub kind: SettingFieldKind,
    pub label: LocalizedText,
    #[serde(default)]
    pub description: Option<LocalizedText>,
    #[serde(default)]
    pub default: Value,
    #[serde(default)]
    pub options: Vec<SettingSelectOption>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContributionsSpec {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chat_inline: Vec<crate::ChatInlineContribution>,
    #[serde(default)]
    pub views: Vec<ViewContribution>,
    #[serde(default)]
    pub sidebar: Vec<SidebarContribution>,
    #[serde(default)]
    pub panels: Vec<PanelContribution>,
    #[serde(default)]
    pub commands: Vec<CommandContribution>,
    #[serde(default)]
    pub mcp_tools: Vec<McpToolContribution>,
    #[serde(default)]
    pub settings: Vec<SettingFieldSchema>,
}

/// Full `extension.toml` v1 manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionManifest {
    pub id: ExtensionId,
    pub name: LocalizedText,
    pub description: LocalizedText,
    pub version: String,
    #[serde(default)]
    pub kind: ExtensionKind,
    #[serde(default = "default_false")]
    pub official: bool,
    #[serde(default = "default_false")]
    pub default_enabled: bool,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub author: AuthorInfo,
    #[serde(default)]
    pub compatibility: CompatibilitySpec,
    #[serde(default)]
    pub runtime: RuntimeSpec,
    #[serde(default)]
    pub capabilities: CapabilitiesSpec,
    #[serde(default)]
    pub contributions: ContributionsSpec,
}

impl ExtensionManifest {
    pub fn from_toml_str(input: &str) -> Result<Self> {
        let manifest: Self =
            toml::from_str(input).context("failed to parse extension.toml manifest")?;
        manifest.validate_for_version(crate::SAME_HOST_VERSION)?;
        Ok(manifest)
    }

    /// Parses and validates a third-party package manifest, enforcing that `official == false`,
    /// `kind == Wasm`, and `same.*` namespace cannot be claimed.
    pub fn from_third_party_toml_str(input: &str) -> Result<Self> {
        let manifest = Self::from_toml_str(input)?;
        if manifest.official || manifest.id.is_official_namespace() {
            bail!(
                "third-party extension cannot use official=true or reserved '{}.*' namespace ({})",
                OFFICIAL_EXTENSION_NAMESPACE,
                manifest.id
            );
        }
        if manifest.kind != ExtensionKind::Wasm {
            bail!(
                "third-party extension {} must use kind = \"wasm\"",
                manifest.id
            );
        }
        if manifest
            .license
            .as_deref()
            .is_none_or(|l| l.trim().is_empty())
        {
            bail!(
                "third-party extension {} must declare a non-empty 'license' field",
                manifest.id
            );
        }
        Ok(manifest)
    }

    pub fn validate(&self) -> Result<()> {
        self.validate_for_version(crate::SAME_HOST_VERSION)
    }

    pub fn validate_for_version(&self, host_same_version: &str) -> Result<()> {
        self.to_descriptor().validate()?;
        crate::chat_inline_routes([self])?;

        // SemVer check for extension's own version.
        Version::parse(self.version.trim()).with_context(|| {
            format!(
                "extension {} version {:?} must be valid SemVer (e.g. 0.1.0)",
                self.id, self.version
            )
        })?;

        // Compatibility checks.
        let host_ver = Version::parse(host_same_version)
            .with_context(|| format!("invalid host SAME version {host_same_version:?}"))?;
        let same_req =
            VersionReq::parse(self.compatibility.same_version.trim()).with_context(|| {
                format!(
                    "extension {} has invalid compatibility.same_version {:?}",
                    self.id, self.compatibility.same_version
                )
            })?;
        if !same_req.matches(&host_ver) {
            bail!(
                "extension {} requires SAME {}, but current SAME is {}",
                self.id,
                self.compatibility.same_version,
                host_same_version
            );
        }

        let api_ver = Version::parse(EXTENSION_API_VERSION)?;
        let api_req =
            VersionReq::parse(self.compatibility.extension_api.trim()).with_context(|| {
                format!(
                    "extension {} has invalid compatibility.extension_api {:?}",
                    self.id, self.compatibility.extension_api
                )
            })?;
        if !api_req.matches(&api_ver) {
            bail!(
                "extension {} requires Extension API {}, but current host supports {}",
                self.id,
                self.compatibility.extension_api,
                EXTENSION_API_VERSION
            );
        }

        // Runtime checks.
        if self.kind == ExtensionKind::Wasm {
            let ep = self.runtime.entrypoint.trim();
            if ep.is_empty() || ep.contains("..") || ep.starts_with('/') || ep.contains('\\') {
                bail!(
                    "extension {} has invalid runtime.entrypoint {:?}",
                    self.id,
                    self.runtime.entrypoint
                );
            }
        }

        // Forbidden capability checks (always rejected).
        for (name, flag) in [
            ("conversation_body", self.capabilities.conversation_body),
            ("filesystem", self.capabilities.filesystem),
            ("network", self.capabilities.network),
            ("process_exec", self.capabilities.process_exec),
            ("credentials", self.capabilities.credentials),
            ("approval_delegation", self.capabilities.approval_delegation),
        ] {
            if flag {
                bail!(
                    "extension {} requests forbidden capability '{}'",
                    self.id,
                    name
                );
            }
        }
        if !self.capabilities.unknown.is_empty() {
            let keys: Vec<&str> = self
                .capabilities
                .unknown
                .keys()
                .map(String::as_str)
                .collect();
            bail!(
                "extension {} declares unknown capabilities: {}",
                self.id,
                keys.join(", ")
            );
        }

        // Validate event topics.
        for topic in &self.capabilities.events {
            if EventTopic::parse(topic).is_none() {
                bail!(
                    "extension {} requests unknown event topic {:?}",
                    self.id,
                    topic
                );
            }
        }

        // Validate contributions match capabilities & have unique IDs.
        let has_ui_contrib = !self.contributions.chat_inline.is_empty()
            || !self.contributions.views.is_empty()
            || !self.contributions.sidebar.is_empty()
            || !self.contributions.panels.is_empty()
            || !self.contributions.commands.is_empty();
        if has_ui_contrib && !self.capabilities.ui {
            bail!(
                "extension {} declares UI contributions without capabilities.ui = true",
                self.id
            );
        }
        if !self.contributions.mcp_tools.is_empty() && !self.capabilities.mcp_tools {
            bail!(
                "extension {} declares MCP tools without capabilities.mcp_tools = true",
                self.id
            );
        }
        if !self.contributions.settings.is_empty() && !self.capabilities.settings {
            bail!(
                "extension {} declares settings schema without capabilities.settings = true",
                self.id
            );
        }

        validate_unique_ids(
            "view",
            self.contributions.views.iter().map(|v| v.id.as_str()),
        )?;
        validate_unique_ids(
            "sidebar",
            self.contributions.sidebar.iter().map(|s| s.id.as_str()),
        )?;
        validate_unique_ids(
            "panel",
            self.contributions.panels.iter().map(|p| p.id.as_str()),
        )?;
        validate_unique_ids(
            "command",
            self.contributions.commands.iter().map(|c| c.id.as_str()),
        )?;
        validate_unique_ids(
            "setting",
            self.contributions.settings.iter().map(|s| s.key.as_str()),
        )?;

        let mut tool_names = HashSet::new();
        for tool in &self.contributions.mcp_tools {
            validate_mcp_tool_name(&tool.name)?;
            if !tool_names.insert(tool.name.as_str()) {
                bail!(
                    "extension {} declares duplicate MCP tool {:?}",
                    self.id,
                    tool.name
                );
            }
            if !tool.input_schema.is_object() {
                bail!(
                    "extension {} MCP tool {:?} input_schema must be a JSON object",
                    self.id,
                    tool.name
                );
            }
        }

        Ok(())
    }

    pub fn to_descriptor(&self) -> ExtensionDescriptor {
        ExtensionDescriptor {
            id: self.id.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            version: self.version.clone(),
            kind: self.kind,
            official: self.official,
            default_enabled: self.default_enabled,
        }
    }

    pub fn parsed_event_topics(&self) -> Vec<EventTopic> {
        let mut out = Vec::new();
        for raw in &self.capabilities.events {
            if let Some(topic) = EventTopic::parse(raw) {
                if !out.contains(&topic) {
                    out.push(topic);
                }
            }
        }
        out
    }

    pub fn requested_capabilities(&self) -> Vec<CapabilityRequest> {
        let mut reqs = Vec::new();
        if self.capabilities.ui {
            reqs.push(CapabilityRequest::simple(CapabilityKey::Ui));
        }
        if self.capabilities.storage {
            reqs.push(CapabilityRequest::simple(CapabilityKey::Storage));
        }
        for topic in self.parsed_event_topics() {
            reqs.push(CapabilityRequest::event_topic(topic));
        }
        if self.capabilities.mcp_tools {
            reqs.push(CapabilityRequest::simple(CapabilityKey::McpTools));
        }
        if self.capabilities.session_metadata {
            reqs.push(CapabilityRequest::simple(CapabilityKey::SessionMetadata));
        }
        if self.capabilities.notifications {
            reqs.push(CapabilityRequest::simple(CapabilityKey::Notifications));
        }
        if self.capabilities.settings {
            reqs.push(CapabilityRequest::simple(CapabilityKey::Settings));
        }
        reqs
    }
}

fn validate_unique_ids<'a>(kind: &str, ids: impl Iterator<Item = &'a str>) -> Result<()> {
    let mut seen = HashSet::new();
    for id in ids {
        if id.trim().is_empty() {
            bail!("{kind} contribution id must not be empty");
        }
        if !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            bail!(
                "{kind} contribution id {:?} contains invalid characters",
                id
            );
        }
        if !seen.insert(id) {
            bail!("duplicate {kind} contribution id {:?}", id);
        }
    }
    Ok(())
}

fn validate_mcp_tool_name(name: &str) -> Result<()> {
    if name.len() < 3 || name.len() > 64 {
        bail!("MCP tool name {:?} length must be 3..=64", name);
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        bail!("MCP tool name {:?} must match ^[a-z0-9_]+$", name);
    }
    // Protect Kernel built-in tool prefixes.
    if name.starts_with("memory_") {
        bail!("MCP tool name {:?} uses reserved 'memory_' prefix", name);
    }
    Ok(())
}

pub fn parse_manifest_compat_descriptor(toml_str: &str) -> Result<ExtensionDescriptor> {
    let manifest: ExtensionManifest = toml::from_str(toml_str)
        .map_err(|e| anyhow!("failed to parse extension manifest TOML: {e}"))?;
    let desc = manifest.to_descriptor();
    desc.validate()?;
    Ok(desc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_full_third_party_manifest_and_rejects_forbidden_capabilities() {
        let toml = r#"
id = "dev.example.notes"
version = "0.1.0"
kind = "wasm"
official = false
license = "MIT"

[name]
ja = "ノート"
en = "Notes"

[description]
ja = "メモ拡張"
en = "Notes extension"

[compatibility]
same_version = ">=0.20.0"
extension_api = "^1.0.0"

[capabilities]
ui = true
storage = true
events = ["session.started", "tool.completed"]
mcp_tools = true

[[contributions.views]]
id = "main"
label = { ja = "ノート", en = "Notes" }

[[contributions.mcp_tools]]
name = "notes_add"
description = "Add a note"
"#;
        let parsed = ExtensionManifest::from_third_party_toml_str(toml).unwrap();
        assert_eq!(parsed.id.as_str(), "dev.example.notes");
        assert_eq!(parsed.requested_capabilities().len(), 5);

        // Forbidden capability must fail.
        let bad_net = format!("{toml}\n");
        let bad_net = bad_net.replace("mcp_tools = true", "mcp_tools = true\nnetwork = true");
        assert!(ExtensionManifest::from_third_party_toml_str(&bad_net).is_err());

        let bad_fs = toml.replace("mcp_tools = true", "mcp_tools = true\nfilesystem = true");
        assert!(ExtensionManifest::from_third_party_toml_str(&bad_fs).is_err());

        let bad_body = toml.replace(
            "mcp_tools = true",
            "mcp_tools = true\nconversation_body = true",
        );
        assert!(ExtensionManifest::from_third_party_toml_str(&bad_body).is_err());

        // Official namespace spoof must fail.
        let spoof = toml.replace("dev.example.notes", "same.notes");
        assert!(ExtensionManifest::from_third_party_toml_str(&spoof).is_err());

        // Incompatible API version must fail.
        let bad_api = toml.replace("^1.0.0", "^2.0.0");
        assert!(ExtensionManifest::from_third_party_toml_str(&bad_api).is_err());
    }
}
