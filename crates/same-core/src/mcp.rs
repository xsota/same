use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use uuid::Uuid;

pub const DEFAULT_MCP_TIMEOUT_SECS: u64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransportKind {
    #[default]
    Stdio,
    StreamableHttp,
}

impl McpTransportKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::StreamableHttp => "streamable_http",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "streamable_http" | "streamable-http" | "http" => Self::StreamableHttp,
            _ => Self::Stdio,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::StreamableHttp => "Streamable HTTP",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "distro")]
pub enum McpExecMode {
    #[default]
    Auto,
    Host,
    Wsl(Option<String>),
}

impl McpExecMode {
    pub fn encode(&self) -> String {
        match self {
            Self::Auto => "auto".to_string(),
            Self::Host => "host".to_string(),
            Self::Wsl(None) => "wsl".to_string(),
            Self::Wsl(Some(d)) if d.trim().is_empty() => "wsl".to_string(),
            Self::Wsl(Some(d)) => format!("wsl:{}", d.trim()),
        }
    }

    pub fn decode(s: &str) -> Self {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("host") {
            Self::Host
        } else if trimmed.eq_ignore_ascii_case("wsl") {
            Self::Wsl(None)
        } else if let Some(rest) = trimmed
            .strip_prefix("wsl:")
            .or_else(|| trimmed.strip_prefix("WSL:"))
        {
            let d = rest.trim();
            if d.is_empty() {
                Self::Wsl(None)
            } else {
                Self::Wsl(Some(d.to_string()))
            }
        } else {
            Self::Auto
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Auto => "Auto".to_string(),
            Self::Host => "Host".to_string(),
            Self::Wsl(None) => "WSL".to_string(),
            Self::Wsl(Some(d)) => format!("WSL ({d})"),
        }
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum McpScope {
    #[default]
    Global,
    Workspace,
    Project,
    Quest,
    Session,
}

impl McpScope {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Workspace => "workspace",
            Self::Project => "project",
            Self::Quest => "quest",
            Self::Session => "session",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "workspace" => Self::Workspace,
            "project" => Self::Project,
            "quest" => Self::Quest,
            "session" => Self::Session,
            _ => Self::Global,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpPermissionMode {
    #[default]
    Allow,
    Ask,
    Deny,
}

impl McpPermissionMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "ask" => Self::Ask,
            "deny" => Self::Deny,
            _ => Self::Allow,
        }
    }

    /// Combines a parent-scope permission with a child-scope override.
    /// A `Deny` from an upper scope can NEVER be relaxed by a lower scope.
    pub fn merge_with_override(parent: Self, child: Option<Self>) -> Self {
        if parent == Self::Deny {
            return Self::Deny;
        }
        child.unwrap_or(parent)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpAuthType {
    #[default]
    None,
    Env,
    ApiKey,
    BearerToken,
    CustomHeaders,
    OAuth2,
}

impl McpAuthType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Env => "env",
            Self::ApiKey => "api_key",
            Self::BearerToken => "bearer_token",
            Self::CustomHeaders => "custom_headers",
            Self::OAuth2 => "oauth2",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "env" => Self::Env,
            "api_key" => Self::ApiKey,
            "bearer_token" | "bearer" => Self::BearerToken,
            "custom_headers" => Self::CustomHeaders,
            "oauth2" | "oauth" => Self::OAuth2,
            _ => Self::None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub transport: McpTransportKind,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub auth_type: McpAuthType,
    #[serde(default)]
    pub auth_header: Option<String>,
    #[serde(default)]
    pub credential_ref: Option<String>,
    #[serde(default)]
    pub exec_mode: McpExecMode,
    #[serde(default)]
    pub scope: McpScope,
    #[serde(default)]
    pub scope_id: Option<String>,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub default_permission: McpPermissionMode,
    /// Must be explicitly enabled by the user for tools on this server to be
    /// eligible in Read Only mode (unless a per-tool rule marks a tool safe).
    #[serde(default)]
    pub read_only_allowed: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

fn default_timeout_secs() -> u64 {
    DEFAULT_MCP_TIMEOUT_SECS
}

fn default_true() -> bool {
    true
}

impl McpServerConfig {
    pub fn new_stdio(
        name: impl Into<String>,
        command: impl Into<String>,
        args: Vec<String>,
    ) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4().to_string(),
            name: name.into(),
            description: String::new(),
            transport: McpTransportKind::Stdio,
            command: command.into(),
            args,
            env: BTreeMap::new(),
            url: String::new(),
            headers: BTreeMap::new(),
            auth_type: McpAuthType::None,
            auth_header: None,
            credential_ref: None,
            exec_mode: McpExecMode::Auto,
            scope: McpScope::Global,
            scope_id: None,
            timeout_secs: DEFAULT_MCP_TIMEOUT_SECS,
            enabled: true,
            default_permission: McpPermissionMode::Allow,
            read_only_allowed: false,
            created_at: now,
            updated_at: now,
        }
    }

    pub fn new_http(name: impl Into<String>, url: impl Into<String>) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4().to_string(),
            name: name.into(),
            description: String::new(),
            transport: McpTransportKind::StreamableHttp,
            command: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            url: url.into(),
            headers: BTreeMap::new(),
            auth_type: McpAuthType::None,
            auth_header: None,
            credential_ref: None,
            exec_mode: McpExecMode::Auto,
            scope: McpScope::Global,
            scope_id: None,
            timeout_secs: DEFAULT_MCP_TIMEOUT_SECS,
            enabled: true,
            default_permission: McpPermissionMode::Allow,
            read_only_allowed: false,
            created_at: now,
            updated_at: now,
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() {
            bail!("MCP server name is required");
        }
        match self.transport {
            McpTransportKind::Stdio => {
                if self.command.trim().is_empty() {
                    bail!("Command is required for stdio MCP server '{}'", self.name);
                }
            }
            McpTransportKind::StreamableHttp => {
                let u = self.url.trim();
                if u.is_empty() {
                    bail!("URL is required for HTTP MCP server '{}'", self.name);
                }
                if !u.starts_with("http://") && !u.starts_with("https://") {
                    bail!(
                        "URL for MCP server '{}' must start with http:// or https://",
                        self.name
                    );
                }
            }
        }
        if self.timeout_secs == 0 {
            bail!("Timeout must be at least 1 second");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerAssignment {
    pub server_id: String,
    pub scope: McpScope,
    pub scope_id: String,
    pub enabled: Option<bool>,
    pub permission_override: Option<McpPermissionMode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolRule {
    pub server_id: String,
    pub tool_name: String,
    pub permission: McpPermissionMode,
    pub read_only_safe: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub server_id: String,
    pub server_name: String,
    pub original_name: String,
    pub exposed_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub input_schema: Value,
    #[serde(default)]
    pub read_only_hint: Option<bool>,
}

/// Immutable snapshot of resolved MCP servers and permissions for a single
/// Gateway process launch (`same mcp serve --profile <id>`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpProfile {
    pub id: String,
    pub project_id: Option<String>,
    pub session_id: Option<String>,
    pub workdir: String,
    pub read_only: bool,
    pub policy_json: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpCallLog {
    pub id: String,
    pub session_id: Option<String>,
    pub server_id: String,
    pub server_name: String,
    pub tool_name: String,
    pub status: String,
    pub duration_ms: i64,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// Secret material stored exclusively in the OS credential store (never in
/// SQLite, plaintext config files, logs, or exports).
///
/// Supports combining a primary authentication secret (e.g. Bearer token) with
/// any number of additional secret HTTP headers (e.g. `CF-Access-Client-Secret`)
/// or secret stdio environment variables.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSecretBundle {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

const SECRET_BUNDLE_PREFIX: &str = "same-mcp-bundle-v1:";

impl McpSecretBundle {
    pub fn is_empty(&self) -> bool {
        self.primary.as_deref().is_none_or(str::is_empty)
            && self.headers.is_empty()
            && self.env.is_empty()
    }

    pub fn encode(&self) -> Result<String> {
        let json = serde_json::to_string(self)?;
        Ok(format!("{SECRET_BUNDLE_PREFIX}{json}"))
    }

    /// Decodes a keyring payload, remaining backward-compatible with legacy
    /// single-secret plain strings stored before `McpSecretBundle` existed.
    pub fn decode(raw: &str) -> Self {
        if let Some(json_str) = raw.strip_prefix(SECRET_BUNDLE_PREFIX) {
            if let Ok(bundle) = serde_json::from_str::<Self>(json_str) {
                return bundle;
            }
        }
        if raw.is_empty() {
            Self::default()
        } else {
            Self {
                primary: Some(raw.to_string()),
                headers: BTreeMap::new(),
                env: BTreeMap::new(),
            }
        }
    }

    /// Merges non-empty fields from `overlay` on top of `self`.
    /// HTTP header names are matched case-insensitively so rotating a header
    /// under different casing replaces the old value instead of leaving duplicates.
    pub fn merge_from(&mut self, overlay: &Self) {
        if let Some(p) = overlay.primary.as_deref().filter(|s| !s.is_empty()) {
            self.primary = Some(p.to_string());
        }
        for (k, v) in &overlay.headers {
            self.headers.retain(|ek, _| !ek.eq_ignore_ascii_case(k));
            self.headers.insert(k.clone(), v.clone());
        }
        for (k, v) in &overlay.env {
            self.env.insert(k.clone(), v.clone());
        }
    }
}

/// Result of parsing an imported MCP server entry before persisting.
#[derive(Debug, Clone)]
pub struct McpImportedServer {
    pub config: McpServerConfig,
    /// Secrets extracted from Authorization, secret headers (e.g.
    /// `CF-Access-Client-Secret`, `X-API-Key`), or secret env vars so the
    /// caller stores them in the OS credential store rather than SQLite.
    pub extracted_secrets: McpSecretBundle,
}

/// Parses standard MCP JSON configuration (`{"mcpServers": { ... }}` or a raw
/// server map `{ "name": { ... } }`) into internal [`McpServerConfig`] entries.
///
/// Imported servers start with `enabled = false` until confirmed by the user.
pub fn parse_mcp_servers_json(
    raw: &str,
    scope: McpScope,
    scope_id: Option<String>,
) -> Result<Vec<McpImportedServer>> {
    let val: Value =
        serde_json::from_str(raw.trim()).map_err(|e| anyhow!("Invalid MCP JSON: {e}"))?;
    let root = val
        .as_object()
        .ok_or_else(|| anyhow!("MCP JSON must be a JSON object"))?;

    let servers_obj = if let Some(inner) = root.get("mcpServers").and_then(Value::as_object) {
        inner
    } else if let Some(inner) = root.get("mcp_servers").and_then(Value::as_object) {
        inner
    } else {
        root
    };

    if servers_obj.is_empty() {
        bail!("No MCP servers found in JSON");
    }

    let now = Utc::now();
    let mut out = Vec::new();

    for (name, spec) in servers_obj {
        let obj = spec
            .as_object()
            .ok_or_else(|| anyhow!("Server '{name}' configuration must be an object"))?;

        let explicit_type = obj
            .get("type")
            .or_else(|| obj.get("transport"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase());

        if matches!(explicit_type.as_deref(), Some("sse")) {
            bail!(
                "Server '{name}' uses legacy HTTP+SSE transport, which is not yet supported (use Streamable HTTP or stdio)"
            );
        }

        let url = obj
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let command = obj
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        let transport = match explicit_type.as_deref() {
            Some("http" | "streamable-http" | "streamable_http") => {
                McpTransportKind::StreamableHttp
            }
            Some("stdio") => McpTransportKind::Stdio,
            _ if !url.is_empty() && command.is_empty() => McpTransportKind::StreamableHttp,
            _ => McpTransportKind::Stdio,
        };

        let args: Vec<String> = obj
            .get("args")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();

        let mut env = BTreeMap::new();
        let mut headers = BTreeMap::new();
        let mut auth_type = McpAuthType::None;
        let mut auth_header = None;
        let mut extracted_secrets = McpSecretBundle::default();

        if let Some(raw_env) = obj.get("env").and_then(Value::as_object) {
            for (k, v) in raw_env {
                let Some(val_str) = v.as_str() else { continue };
                if looks_like_secret_key(k) {
                    extracted_secrets.env.insert(k.clone(), val_str.to_string());
                    if auth_type == McpAuthType::None {
                        auth_type = McpAuthType::Env;
                    }
                    continue;
                }
                env.insert(k.clone(), val_str.to_string());
            }
        }

        if let Some(hdrs) = obj.get("headers").and_then(Value::as_object) {
            for (k, v) in hdrs {
                let Some(val_str) = v.as_str() else { continue };
                if k.eq_ignore_ascii_case("authorization") {
                    if let Some(tok) = val_str
                        .strip_prefix("Bearer ")
                        .or_else(|| val_str.strip_prefix("bearer "))
                    {
                        auth_type = McpAuthType::BearerToken;
                        auth_header = Some("Authorization".to_string());
                        extracted_secrets.primary = Some(tok.trim().to_string());
                    } else {
                        extracted_secrets
                            .headers
                            .insert(k.clone(), val_str.trim().to_string());
                        if auth_type == McpAuthType::None {
                            auth_type = McpAuthType::CustomHeaders;
                        }
                    }
                    continue;
                }
                if looks_like_secret_key(k) {
                    extracted_secrets
                        .headers
                        .insert(k.clone(), val_str.trim().to_string());
                    if auth_type == McpAuthType::None {
                        let norm: String = k
                            .chars()
                            .filter(|c| c.is_ascii_alphanumeric())
                            .collect::<String>()
                            .to_ascii_uppercase();
                        auth_type = if norm.contains("APIKEY") {
                            McpAuthType::ApiKey
                        } else {
                            McpAuthType::CustomHeaders
                        };
                    }
                    continue;
                }
                headers.insert(k.clone(), val_str.to_string());
            }
        }

        let description = obj
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        let timeout_secs = obj
            .get("timeout")
            .or_else(|| obj.get("timeout_secs"))
            .and_then(Value::as_u64)
            .filter(|&t| t > 0)
            .unwrap_or(DEFAULT_MCP_TIMEOUT_SECS);

        let cfg = McpServerConfig {
            id: Uuid::new_v4().to_string(),
            name: name.trim().to_string(),
            description,
            transport,
            command,
            args,
            env,
            url,
            headers,
            auth_type,
            auth_header,
            credential_ref: None,
            exec_mode: McpExecMode::Auto,
            scope,
            scope_id: scope_id.clone(),
            timeout_secs,
            enabled: false,
            default_permission: McpPermissionMode::Allow,
            read_only_allowed: false,
            created_at: now,
            updated_at: now,
        };
        cfg.validate()?;
        out.push(McpImportedServer {
            config: cfg,
            extracted_secrets,
        });
    }

    Ok(out)
}

/// Exports MCP server configurations into standard `{"mcpServers": {...}}` JSON.
/// Credentials (`credential_ref`, Authorization headers, and env keys that look
/// like secrets) are excluded by default.
pub fn export_mcp_servers_json(servers: &[McpServerConfig]) -> Value {
    let mut map = Map::new();
    for s in servers {
        let mut entry = Map::new();
        match s.transport {
            McpTransportKind::Stdio => {
                entry.insert("command".into(), json!(s.command));
                if !s.args.is_empty() {
                    entry.insert("args".into(), json!(s.args));
                }
                let safe_env: BTreeMap<&String, &String> = s
                    .env
                    .iter()
                    .filter(|(k, _)| !looks_like_secret_key(k))
                    .collect();
                if !safe_env.is_empty() {
                    entry.insert("env".into(), json!(safe_env));
                }
            }
            McpTransportKind::StreamableHttp => {
                entry.insert("type".into(), json!("http"));
                entry.insert("url".into(), json!(s.url));
                let safe_headers: BTreeMap<&String, &String> = s
                    .headers
                    .iter()
                    .filter(|(k, _)| !looks_like_secret_key(k))
                    .collect();
                if !safe_headers.is_empty() {
                    entry.insert("headers".into(), json!(safe_headers));
                }
            }
        }
        if !s.description.is_empty() {
            entry.insert("description".into(), json!(s.description));
        }
        if s.timeout_secs != DEFAULT_MCP_TIMEOUT_SECS {
            entry.insert("timeout".into(), json!(s.timeout_secs));
        }
        map.insert(s.name.clone(), Value::Object(entry));
    }
    json!({ "mcpServers": Value::Object(map) })
}

pub fn looks_like_secret_key(key: &str) -> bool {
    let norm: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_uppercase();
    norm.contains("SECRET")
        || norm.contains("TOKEN")
        || norm.contains("PASSWORD")
        || norm.contains("PASSWD")
        || norm.contains("APIKEY")
        || norm.contains("AUTH")
        || norm.contains("PRIVATEKEY")
        || norm.contains("CREDENTIAL")
        || norm.contains("COOKIE")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_mcp_servers_json() {
        let raw = r#"{
            "mcpServers": {
                "playwright": {
                    "command": "npx",
                    "args": ["@playwright/mcp@latest"]
                },
                "github": {
                    "type": "http",
                    "url": "https://api.githubcopilot.com/mcp/",
                    "headers": {
                        "Authorization": "Bearer secret-tok",
                        "X-Custom": "1"
                    }
                }
            }
        }"#;
        let parsed = parse_mcp_servers_json(raw, McpScope::Global, None).unwrap();
        assert_eq!(parsed.len(), 2);
        let gh = parsed.iter().find(|p| p.config.name == "github").unwrap();
        assert_eq!(gh.config.transport, McpTransportKind::StreamableHttp);
        assert_eq!(gh.config.auth_type, McpAuthType::BearerToken);
        assert_eq!(gh.extracted_secrets.primary.as_deref(), Some("secret-tok"));
        assert!(!gh.config.headers.contains_key("Authorization"));
        assert_eq!(
            gh.config.headers.get("X-Custom").map(String::as_str),
            Some("1")
        );
        // Imported servers must not be auto-enabled without confirmation.
        assert!(!gh.config.enabled);

        let pw = parsed
            .iter()
            .find(|p| p.config.name == "playwright")
            .unwrap();
        assert_eq!(pw.config.transport, McpTransportKind::Stdio);
        assert_eq!(pw.config.command, "npx");
        assert_eq!(pw.config.args, vec!["@playwright/mcp@latest"]);
    }

    #[test]
    fn parses_bearer_with_cloudflare_access_headers() {
        let raw = r#"{
            "mcpServers": {
                "cf-mcp": {
                    "type": "http",
                    "url": "https://mcp.example.com/",
                    "headers": {
                        "Authorization": "Bearer my-bearer-token",
                        "CF-Access-Client-Id": "cf-id-123.access",
                        "CF-Access-Client-Secret": "cf-secret-xyz"
                    }
                }
            }
        }"#;
        let parsed = parse_mcp_servers_json(raw, McpScope::Global, None).unwrap();
        assert_eq!(parsed.len(), 1);
        let item = &parsed[0];
        assert_eq!(item.config.auth_type, McpAuthType::BearerToken);
        assert_eq!(
            item.extracted_secrets.primary.as_deref(),
            Some("my-bearer-token")
        );
        assert_eq!(
            item.extracted_secrets
                .headers
                .get("CF-Access-Client-Secret")
                .map(String::as_str),
            Some("cf-secret-xyz")
        );
        // Non-secret CF-Access-Client-Id stays in plaintext headers; secrets do not.
        assert_eq!(
            item.config
                .headers
                .get("CF-Access-Client-Id")
                .map(String::as_str),
            Some("cf-id-123.access")
        );
        assert!(!item.config.headers.contains_key("CF-Access-Client-Secret"));
        assert!(!item.config.headers.contains_key("Authorization"));

        // Bundle encode/decode round-trips cleanly.
        let encoded = item.extracted_secrets.encode().unwrap();
        let decoded = McpSecretBundle::decode(&encoded);
        assert_eq!(decoded, item.extracted_secrets);
    }

    #[test]
    fn export_excludes_secret_keys() {
        let mut srv = McpServerConfig::new_stdio("db", "node", vec!["server.js".into()]);
        srv.env.insert("PGHOST".into(), "localhost".into());
        srv.env.insert("PG_API_KEY".into(), "supersecret".into());
        srv.env.insert("AUTH_TOKEN".into(), "tok".into());
        let mut http_srv = McpServerConfig::new_http("api", "https://example.com/mcp");
        http_srv
            .headers
            .insert("X-API-Key".into(), "live-key".into());
        http_srv.headers.insert("X-Tenant".into(), "acme".into());
        let exported = export_mcp_servers_json(&[srv, http_srv]);
        let env = exported["mcpServers"]["db"]["env"].as_object().unwrap();
        assert!(env.contains_key("PGHOST"));
        assert!(!env.contains_key("PG_API_KEY"));
        assert!(!env.contains_key("AUTH_TOKEN"));
        let hdrs = exported["mcpServers"]["api"]["headers"]
            .as_object()
            .unwrap();
        assert!(hdrs.contains_key("X-Tenant"));
        assert!(!hdrs.contains_key("X-API-Key"));
    }

    #[test]
    fn merge_secret_bundle_deduplicates_headers_case_insensitively() {
        let mut base = McpSecretBundle::default();
        base.primary = Some("old-token".into());
        base.headers
            .insert("CF-Access-Client-Secret".into(), "old-secret".into());
        base.headers.insert("X-Other".into(), "keep".into());

        let mut updates = McpSecretBundle::default();
        updates
            .headers
            .insert("cf-access-client-secret".into(), "new-secret".into());

        base.merge_from(&updates);
        assert_eq!(base.primary.as_deref(), Some("old-token"));
        assert_eq!(base.headers.len(), 2);
        assert!(!base.headers.contains_key("CF-Access-Client-Secret"));
        assert_eq!(
            base.headers
                .get("cf-access-client-secret")
                .map(String::as_str),
            Some("new-secret")
        );
        assert_eq!(
            base.headers.get("X-Other").map(String::as_str),
            Some("keep")
        );
    }

    #[test]
    fn parent_deny_cannot_be_relaxed() {
        assert_eq!(
            McpPermissionMode::merge_with_override(
                McpPermissionMode::Deny,
                Some(McpPermissionMode::Allow)
            ),
            McpPermissionMode::Deny
        );
        assert_eq!(
            McpPermissionMode::merge_with_override(
                McpPermissionMode::Allow,
                Some(McpPermissionMode::Deny)
            ),
            McpPermissionMode::Deny
        );
    }
}
