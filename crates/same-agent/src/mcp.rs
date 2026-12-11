//! Prepares per-turn MCP Gateway delivery plans for Claude Code, Codex, and ACP
//! agents (OpenCode, Antigravity, Custom ACP).

use anyhow::{anyhow, bail, Result};
use chrono::Utc;
use same_acp::exec::{build_command, ExecTarget};
use same_acp::AcpMcpServer;
use same_core::{McpProfile, ProviderConfig, ProviderKind, Storage};
use same_mcp::{resolve_mcp_policy, McpScopeContext};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

const CODEX_MCP_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const CODEX_GATEWAY_BASE_NAME: &str = "same_mcp_gateway";

/// Context passed on [`crate::PromptRequest`] so [`crate::AgentManager`] can
/// resolve active MCP servers and mint an immutable Gateway launch profile.
#[derive(Clone)]
pub struct PromptMcpContext {
    pub storage: Arc<Storage>,
    pub db_path: PathBuf,
    pub workspace_id: Option<String>,
    pub project_id: Option<String>,
    pub quest_id: Option<String>,
    /// Enable SAME Native MCP built-in tools (`memory_*`).
    pub native_mcp_enabled: bool,
    /// Enable Project Memory access via Native MCP (when false, external project MCP servers still work).
    pub allow_project_memory: bool,
    /// Explicitly allow Global/Personal Memory reads via Native MCP tools.
    pub allow_personal_memory_read: bool,
    /// Session role for server-side Native MCP authorization (StandardSession vs PartyLeader vs PartyMember).
    pub native_role: same_mcp::NativeMcpRole,
    /// Server-bound active task ID for `PartyMember` sessions.
    pub task_id: Option<String>,
    /// Server-bound active attempt ID for `PartyMember` sessions.
    pub attempt_id: Option<String>,
    /// Whether the `same.quest` Native Extension is enabled for this turn.
    pub quest_extension_enabled: bool,
}

impl std::fmt::Debug for PromptMcpContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PromptMcpContext")
            .field("db_path", &self.db_path)
            .field("workspace_id", &self.workspace_id)
            .field("project_id", &self.project_id)
            .field("quest_id", &self.quest_id)
            .field("native_mcp_enabled", &self.native_mcp_enabled)
            .field("allow_project_memory", &self.allow_project_memory)
            .field(
                "allow_personal_memory_read",
                &self.allow_personal_memory_read,
            )
            .field("native_role", &self.native_role)
            .field("task_id", &self.task_id)
            .field("attempt_id", &self.attempt_id)
            .field("quest_extension_enabled", &self.quest_extension_enabled)
            .finish()
    }
}

/// Provider-ready MCP Gateway launch configuration for one session turn.
#[derive(Debug, Clone, Default)]
pub struct McpDeliveryPlan {
    pub profile_id: Option<String>,
    /// Deterministic hash of the resolved MCP policy + native policy.
    pub mcp_hash: String,
    pub active_server_count: usize,
    pub native_tools_enabled: bool,
    /// Args to pass to Claude Code (`--mcp-config <json> --strict-mcp-config`).
    pub claude_args: Vec<String>,
    /// `-c ...` config override args to pass to `codex app-server`.
    pub codex_args: Vec<String>,
    /// `mcpServers` list to pass to ACP `session/new` and `session/load`.
    pub acp_mcp_servers: Vec<AcpMcpServer>,
}

impl McpDeliveryPlan {
    /// Tool-free MCP lockdown used strictly by internal isolated oneshot inference
    /// (Memory Consolidation, AI skill drafting, Party Leader permission triage).
    pub(crate) async fn read_only_lockdown(
        provider: &ProviderConfig,
        cwd: &Path,
        target: &ExecTarget,
    ) -> Result<Self> {
        let codex_args = if provider.kind == ProviderKind::CodexCli {
            let native_names = list_effective_codex_mcp_servers(provider, cwd, target).await?;
            codex_disable_args(&native_names)
        } else {
            Vec::new()
        };
        Ok(Self {
            profile_id: None,
            mcp_hash: "oneshot-lockdown".to_string(),
            active_server_count: 0,
            native_tools_enabled: false,
            claude_args: vec![
                "--mcp-config".to_string(),
                r#"{"mcpServers":{}}"#.to_string(),
                "--strict-mcp-config".to_string(),
            ],
            codex_args,
            acp_mcp_servers: Vec::new(),
        })
    }
}

/// Queries Codex itself (`codex mcp list --json`) in the actual execution
/// target and provider environment so EVERY effective native MCP server across
/// all Codex config layers (system, user, `CODEX_HOME`, workspace, WSL) is
/// discovered accurately. Fails closed if Codex cannot be queried.
async fn list_effective_codex_mcp_servers(
    provider: &ProviderConfig,
    cwd: &Path,
    target: &ExecTarget,
) -> Result<BTreeSet<String>> {
    let mut args = provider.args.clone();
    args.push("mcp".to_string());
    args.push("list".to_string());
    args.push("--json".to_string());

    let mut cmd = build_command(target, &provider.command, &args, cwd, &provider.env).await;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let out = tokio::time::timeout(CODEX_MCP_PROBE_TIMEOUT, cmd.output())
        .await
        .map_err(|_| anyhow!("Timed out querying Codex effective MCP configuration"))?
        .map_err(|e| anyhow!("Failed to run '{} mcp list --json': {e}", provider.command))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        bail!(
            "Failed to query Codex effective MCP configuration (exit {:?}): {stderr}",
            out.status.code()
        );
    }

    let val: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| anyhow!("Invalid JSON from `codex mcp list --json`: {e}"))?;
    let arr = val
        .as_array()
        .ok_or_else(|| anyhow!("Unexpected non-array JSON from `codex mcp list --json`"))?;

    let mut names = BTreeSet::new();
    for item in arr {
        if let Some(name) = item.get("name").and_then(Value::as_str) {
            if !name.trim().is_empty() {
                names.insert(name.to_string());
            }
        }
    }
    Ok(names)
}

fn codex_disable_args(names: &BTreeSet<String>) -> Vec<String> {
    let mut args = Vec::with_capacity(names.len() * 2);
    for name in names {
        let key = toml_key_segment(name);
        args.push("-c".to_string());
        args.push(format!("mcp_servers.{key}.enabled=false"));
    }
    args
}

fn toml_key_segment(name: &str) -> String {
    if !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        name.to_string()
    } else {
        toml_string(name)
    }
}

/// Picks a Codex MCP server key that does not collide with any existing entry
/// in `existing`, avoiding merge conflicts with user-configured entries.
fn pick_codex_gateway_name(existing: &BTreeSet<String>) -> String {
    if !existing.contains(CODEX_GATEWAY_BASE_NAME) {
        return CODEX_GATEWAY_BASE_NAME.to_string();
    }
    for n in 2u32..1000 {
        let candidate = format!("{CODEX_GATEWAY_BASE_NAME}_{n}");
        if !existing.contains(&candidate) {
            return candidate;
        }
    }
    format!("{CODEX_GATEWAY_BASE_NAME}_gw")
}

/// Resolves MCP servers for the current turn, persists an immutable
/// [`McpProfile`] when needed, and builds provider-specific launch arguments.
pub async fn prepare_mcp_delivery(
    ctx: &PromptMcpContext,
    provider: &ProviderConfig,
    session_id: &str,
    cwd: &Path,
    target: &ExecTarget,
) -> Result<McpDeliveryPlan> {
    let scope_ctx = McpScopeContext {
        workspace_id: ctx.workspace_id.clone(),
        project_id: ctx.project_id.clone(),
        quest_id: ctx.quest_id.clone(),
        session_id: Some(session_id.to_string()),
        read_only: false,
        native_mcp_enabled: ctx.native_mcp_enabled,
        disable_project_memory: !ctx.allow_project_memory,
        allow_personal_memory_read: ctx.allow_personal_memory_read,
        native_role: ctx.native_role,
        allow_quest_planning_mutations: false,
        task_id: ctx.task_id.clone(),
        attempt_id: ctx.attempt_id.clone(),
        allow_task_reporting_in_read_only: false,
        quest_extension_enabled: ctx.quest_extension_enabled,
    };
    let mut policy = resolve_mcp_policy(&ctx.storage, &scope_ctx)?;
    policy.agent_target = Some(same_mcp::encode_exec_target(target));
    let mcp_hash = policy.fingerprint();
    let active_server_count = policy.servers.len();
    let native_tools_enabled = policy.native.has_any_tools(false);

    if active_server_count == 0 && !native_tools_enabled {
        return Ok(McpDeliveryPlan {
            profile_id: None,
            mcp_hash,
            active_server_count: 0,
            native_tools_enabled: false,
            claude_args: Vec::new(),
            codex_args: Vec::new(),
            acp_mcp_servers: Vec::new(),
        });
    }

    // Deterministic profile ID per `(session_id, mcp_hash)` so reused provider
    // processes keep referencing the same profile and each turn refreshes its
    // timestamp instead of evicting still-referenced profiles during pruning.
    let hash_prefix: String = mcp_hash.chars().take(16).collect();
    let profile_id = format!("prof-{session_id}-{hash_prefix}");
    let policy_json = serde_json::to_string(&policy)?;
    let profile = McpProfile {
        id: profile_id.clone(),
        project_id: ctx.project_id.clone(),
        session_id: Some(session_id.to_string()),
        workdir: cwd.to_string_lossy().to_string(),
        read_only: false,
        policy_json,
        created_at: Utc::now(),
    };
    ctx.storage.insert_mcp_profile(&profile)?;
    let _ = ctx.storage.prune_old_mcp_profiles(64);

    let exe_path = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("same"));
    // Translate the executable path for the agent's target (e.g. `C:\...\same.exe`
    // -> `/mnt/c/.../same.exe` when the agent runs inside WSL).
    let gateway_command = target.to_target_path(&exe_path);
    // Keep `--db` in host path form because `same` itself is a host binary.
    let db_arg = ctx.db_path.to_string_lossy().to_string();
    let gateway_args = vec![
        "mcp".to_string(),
        "serve".to_string(),
        "--profile".to_string(),
        profile_id.clone(),
        "--db".to_string(),
        db_arg,
    ];

    let claude_args = if provider.kind == ProviderKind::ClaudeCli {
        // When merging with Claude Code's own MCP servers (native-only mode),
        // derive a session-specific name to avoid reserved names shared with user configs.
        let strict = active_server_count > 0;
        let claude_server_key = if strict {
            "same".to_string()
        } else {
            let mut hasher = DefaultHasher::new();
            profile_id.hash(&mut hasher);
            format!("same_mcp_gateway_{:016x}", hasher.finish())
        };
        let claude_cfg = json!({
            "mcpServers": {
                claude_server_key: {
                    "command": gateway_command,
                    "args": gateway_args,
                }
            }
        });
        let mut args = vec!["--mcp-config".to_string(), claude_cfg.to_string()];
        if strict {
            args.push("--strict-mcp-config".to_string());
        }
        args
    } else {
        Vec::new()
    };

    let codex_args = if provider.kind == ProviderKind::CodexCli {
        let toml_cmd = toml_string(&gateway_command);
        let toml_args = gateway_args
            .iter()
            .map(|a| toml_string(a))
            .collect::<Vec<_>>()
            .join(", ");
        // Probe best-effort to guarantee a collision-free gateway key.
        let existing_native = list_effective_codex_mcp_servers(provider, cwd, target)
            .await
            .unwrap_or_default();
        let gw_name = pick_codex_gateway_name(&existing_native);
        vec![
            "-c".to_string(),
            format!("mcp_servers.{gw_name}={{command={toml_cmd},args=[{toml_args}],enabled=true}}"),
        ]
    } else {
        Vec::new()
    };

    let acp_mcp_servers = if provider.kind == ProviderKind::Acp {
        vec![AcpMcpServer {
            name: "same".to_string(),
            command: gateway_command,
            args: gateway_args,
            env: Vec::new(),
        }]
    } else {
        Vec::new()
    };

    Ok(McpDeliveryPlan {
        profile_id: Some(profile_id),
        mcp_hash,
        active_server_count,
        native_tools_enabled,
        claude_args,
        codex_args,
        acp_mcp_servers,
    })
}

fn toml_string(s: &str) -> String {
    // JSON string escaping is valid for TOML basic strings.
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use same_core::McpServerConfig;
    use std::collections::BTreeMap;

    fn test_provider(kind: ProviderKind, command: &str, args: Vec<String>) -> ProviderConfig {
        ProviderConfig {
            id: "test".into(),
            name: "Test".into(),
            kind,
            enabled: true,
            command: command.into(),
            args,
            env: BTreeMap::new(),
            wsl: None,
            default_model: None,
            default_effort: None,
            models: vec![],
            description: String::new(),
        }
    }

    fn mock_codex_provider(json_payload: &str) -> ProviderConfig {
        #[cfg(windows)]
        {
            let mut provider = test_provider(
                ProviderKind::CodexCli,
                "cmd.exe",
                vec![
                    "/V:ON".into(),
                    "/C".into(),
                    "echo".into(),
                    "!SAME_MOCK_CODEX_JSON!".into(),
                    "&".into(),
                    "rem".into(),
                ],
            );
            provider
                .env
                .insert("SAME_MOCK_CODEX_JSON".into(), json_payload.into());
            provider
        }
        #[cfg(not(windows))]
        {
            test_provider(
                ProviderKind::CodexCli,
                "sh",
                vec![
                    "-c".into(),
                    format!("printf '%s' '{json_payload}'"),
                    "_".into(),
                ],
            )
        }
    }

    #[tokio::test]
    async fn active_server_builds_gateway_plan_for_all_providers() {
        let storage = Arc::new(Storage::open_in_memory().unwrap());
        let srv = McpServerConfig::new_stdio("github", "npx", vec!["gh".into()]);
        storage.upsert_mcp_server(&srv).unwrap();

        let tmp = std::env::temp_dir();
        let ctx = PromptMcpContext {
            storage: storage.clone(),
            db_path: tmp.join("test.db"),
            workspace_id: None,
            project_id: None,
            quest_id: None,
            native_mcp_enabled: false,
            allow_project_memory: false,
            allow_personal_memory_read: false,
            native_role: same_mcp::NativeMcpRole::StandardSession,
            task_id: None,
            attempt_id: None,
            quest_extension_enabled: true,
        };

        let claude = test_provider(ProviderKind::ClaudeCli, "claude", vec![]);
        let plan_claude = prepare_mcp_delivery(&ctx, &claude, "s1", &tmp, &ExecTarget::Host)
            .await
            .unwrap();
        assert_eq!(plan_claude.active_server_count, 1);
        assert!(plan_claude.profile_id.is_some());
        assert!(plan_claude
            .claude_args
            .contains(&"--mcp-config".to_string()));

        // Mock Codex having an existing `same_mcp_gateway` entry to verify collision avoidance.
        let codex = mock_codex_provider(r#"[{"name":"same_mcp_gateway","enabled":true}]"#);
        let plan_codex = prepare_mcp_delivery(&ctx, &codex, "s1", &tmp, &ExecTarget::Host)
            .await
            .unwrap();
        assert_eq!(plan_codex.codex_args.len(), 2);
        assert!(plan_codex.codex_args[1].starts_with("mcp_servers.same_mcp_gateway_2="));

        let acp = test_provider(ProviderKind::Acp, "opencode", vec!["acp".into()]);
        let plan_acp = prepare_mcp_delivery(&ctx, &acp, "s1", &tmp, &ExecTarget::Host)
            .await
            .unwrap();
        assert_eq!(plan_acp.acp_mcp_servers.len(), 1);
        assert_eq!(plan_acp.acp_mcp_servers[0].name, "same");

        // Profile is persisted in SQLite.
        let loaded = storage
            .get_mcp_profile(plan_acp.profile_id.as_deref().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(loaded.session_id.as_deref(), Some("s1"));
    }

    #[tokio::test]
    async fn native_mcp_delivers_for_claude_codex_acp_and_invalidates_on_project_switch() {
        let storage = Arc::new(Storage::open_in_memory().unwrap());
        let tmp = std::env::temp_dir();

        // Zero external MCP servers, Native MCP enabled for Project A.
        let ctx_a = PromptMcpContext {
            storage: storage.clone(),
            db_path: tmp.join("test.db"),
            workspace_id: Some("ws1".into()),
            project_id: Some("proj-a".into()),
            quest_id: None,
            native_mcp_enabled: true,
            allow_project_memory: true,
            allow_personal_memory_read: false,
            native_role: same_mcp::NativeMcpRole::StandardSession,
            task_id: None,
            attempt_id: None,
            quest_extension_enabled: true,
        };
        let ctx_b = PromptMcpContext {
            project_id: Some("proj-b".into()),
            ..ctx_a.clone()
        };

        let claude = test_provider(ProviderKind::ClaudeCli, "claude", vec![]);
        let codex = mock_codex_provider("[]");
        let acp = test_provider(ProviderKind::Acp, "opencode", vec!["acp".into()]);

        let plan_claude_a = prepare_mcp_delivery(&ctx_a, &claude, "s1", &tmp, &ExecTarget::Host)
            .await
            .unwrap();
        assert_eq!(plan_claude_a.active_server_count, 0);
        assert!(plan_claude_a.native_tools_enabled);
        assert!(plan_claude_a.profile_id.is_some());
        assert!(plan_claude_a
            .claude_args
            .contains(&"--mcp-config".to_string()));
        assert!(
            !plan_claude_a
                .claude_args
                .contains(&"--strict-mcp-config".to_string()),
            "native-only Claude session must preserve Claude's own MCP servers"
        );
        assert!(
            plan_claude_a.claude_args[1].contains("\"same_mcp_gateway_"),
            "native-only Claude session must use a non-conflicting gateway key"
        );

        let plan_codex_a = prepare_mcp_delivery(&ctx_a, &codex, "s1", &tmp, &ExecTarget::Host)
            .await
            .unwrap();
        assert!(plan_codex_a.native_tools_enabled);
        assert!(plan_codex_a
            .codex_args
            .iter()
            .any(|a| a.starts_with("mcp_servers.same_mcp_gateway=")));

        let plan_acp_a = prepare_mcp_delivery(&ctx_a, &acp, "s1", &tmp, &ExecTarget::Host)
            .await
            .unwrap();
        assert!(plan_acp_a.native_tools_enabled);
        assert_eq!(plan_acp_a.acp_mcp_servers.len(), 1);
        assert_eq!(plan_acp_a.acp_mcp_servers[0].name, "same");

        // Switching project MUST produce a different mcp_hash & profile_id so pooled
        // provider processes never reuse Project A's MCP policy for Project B.
        let plan_acp_b = prepare_mcp_delivery(&ctx_b, &acp, "s1", &tmp, &ExecTarget::Host)
            .await
            .unwrap();
        assert_ne!(plan_acp_a.mcp_hash, plan_acp_b.mcp_hash);
        assert_ne!(plan_acp_a.profile_id, plan_acp_b.profile_id);
    }

    #[tokio::test]
    async fn quest_extension_toggle_changes_delivery_hash_and_persisted_policy() {
        let storage = Arc::new(Storage::open_in_memory().unwrap());
        let tmp = std::env::temp_dir();
        let ctx_enabled = PromptMcpContext {
            storage: storage.clone(),
            db_path: tmp.join("test.db"),
            workspace_id: Some("ws1".into()),
            project_id: Some("proj-a".into()),
            quest_id: Some("quest-1".into()),
            native_mcp_enabled: true,
            allow_project_memory: true,
            allow_personal_memory_read: false,
            native_role: same_mcp::NativeMcpRole::PartyLeader,
            task_id: None,
            attempt_id: None,
            quest_extension_enabled: true,
        };
        let ctx_disabled = PromptMcpContext {
            quest_extension_enabled: false,
            ..ctx_enabled.clone()
        };

        let acp = test_provider(ProviderKind::Acp, "opencode", vec!["acp".into()]);
        let plan_on = prepare_mcp_delivery(&ctx_enabled, &acp, "s1", &tmp, &ExecTarget::Host)
            .await
            .unwrap();
        let plan_off = prepare_mcp_delivery(&ctx_disabled, &acp, "s1", &tmp, &ExecTarget::Host)
            .await
            .unwrap();

        assert_ne!(plan_on.mcp_hash, plan_off.mcp_hash);
        assert_ne!(plan_on.profile_id, plan_off.profile_id);
        // Memory tools remain enabled even when same.quest is disabled.
        assert!(plan_off.native_tools_enabled);

        let loaded = storage
            .get_mcp_profile(plan_off.profile_id.as_deref().unwrap())
            .unwrap()
            .unwrap();
        let parsed: same_mcp::ResolvedMcpPolicy =
            serde_json::from_str(&loaded.policy_json).unwrap();
        assert!(!parsed.native.quest_extension_enabled);
        assert!(!parsed.native.has_quest_tools());
        assert!(parsed.native.allow_memory_read);
    }
}
