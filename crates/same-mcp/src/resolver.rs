//! Scope resolution for MCP servers across SAME's hierarchy:
//! `Global -> Workspace -> Project -> Quest -> Session`.

use crate::native::{NativeMcpPolicy, NativeMcpRole};
use crate::permissions::{ResolvedServerPolicy, ResolvedToolPolicy};
use anyhow::Result;
use same_core::{
    McpPermissionMode, McpScope, McpServerAssignment, McpServerConfig, McpToolRule, Storage,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Context identifying the active scope chain for MCP resolution.
#[derive(Debug, Clone)]
pub struct McpScopeContext {
    pub workspace_id: Option<String>,
    pub project_id: Option<String>,
    pub quest_id: Option<String>,
    pub session_id: Option<String>,
    pub read_only: bool,
    /// Enable SAME Native MCP built-in tools (`memory_*`, etc.).
    pub native_mcp_enabled: bool,
    /// When true, suppresses Project Memory access in Native MCP while keeping
    /// `project_id` active for external project-scoped MCP servers.
    pub disable_project_memory: bool,
    /// Explicitly permit Personal/Global Memory reads via Native MCP tools.
    pub allow_personal_memory_read: bool,
    /// Session role for server-side Native MCP authorization.
    pub native_role: NativeMcpRole,
    /// Permits Party Leader planning mutations (`quest_*`) even when `read_only`
    /// is enabled to lock down workspace writes and external MCP mutations before plan approval.
    pub allow_quest_planning_mutations: bool,
    /// Server-bound active task ID for `PartyMember` sessions (never AI-supplied).
    pub task_id: Option<String>,
    /// Server-bound active attempt ID for `PartyMember` sessions (blocks stale reports).
    pub attempt_id: Option<String>,
    /// Permits Read Only `PartyMember` sessions to report progress/completion/blockers
    /// strictly on their own active task while workspace and external tools stay Read Only.
    pub allow_task_reporting_in_read_only: bool,
    /// Whether the `same.quest` Native Extension is enabled.
    /// When false, `McpScope::Quest` is skipped and all Quest/Party/Task native tools are disabled.
    pub quest_extension_enabled: bool,
}

impl Default for McpScopeContext {
    fn default() -> Self {
        Self {
            workspace_id: None,
            project_id: None,
            quest_id: None,
            session_id: None,
            read_only: false,
            native_mcp_enabled: false,
            disable_project_memory: false,
            allow_personal_memory_read: false,
            native_role: NativeMcpRole::StandardSession,
            allow_quest_planning_mutations: false,
            task_id: None,
            attempt_id: None,
            allow_task_reporting_in_read_only: false,
            quest_extension_enabled: true,
        }
    }
}

/// Complete, immutable policy snapshot stored inside an `McpProfile`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResolvedMcpPolicy {
    pub read_only: bool,
    /// Encoded agent execution target (`"host"` or `"wsl:<distro>"`) so that
    /// `McpExecMode::Auto` upstream servers run in the same target as the agent
    /// even when a Windows `same.exe` Gateway is spawned from WSL.
    #[serde(default)]
    pub agent_target: Option<String>,
    #[serde(default)]
    pub native: NativeMcpPolicy,
    pub servers: Vec<ResolvedServerEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedServerEntry {
    pub config: McpServerConfig,
    pub policy: ResolvedServerPolicy,
}

impl ResolvedMcpPolicy {
    /// Deterministic digest used to detect MCP config, read-only, or target
    /// changes so pooled agent processes restart cleanly.
    pub fn fingerprint(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(if self.read_only { b"ro:1\0" } else { b"ro:0\0" });
        if let Some(t) = &self.agent_target {
            hasher.update(t.as_bytes());
        }
        hasher.update(b"\0");
        if let Ok(json) = serde_json::to_vec(&self.native) {
            hasher.update(&json);
        }
        hasher.update(b"\0");
        for entry in &self.servers {
            if let Ok(json) = serde_json::to_vec(&entry.config) {
                hasher.update(&json);
            }
            if let Ok(json) = serde_json::to_vec(&entry.policy) {
                hasher.update(&json);
            }
            hasher.update(b"\0");
        }
        format!("{:x}", hasher.finalize())
    }
}

pub fn encode_exec_target(target: &same_acp::exec::ExecTarget) -> String {
    match target {
        same_acp::exec::ExecTarget::Host => "host".to_string(),
        same_acp::exec::ExecTarget::Wsl { distro } => format!("wsl:{distro}"),
    }
}

pub fn decode_exec_target(raw: Option<&str>) -> same_acp::exec::ExecTarget {
    if !cfg!(windows) {
        return same_acp::exec::ExecTarget::Host;
    }
    match raw.and_then(|s| s.strip_prefix("wsl:")) {
        Some(distro) if !distro.trim().is_empty() => same_acp::exec::ExecTarget::Wsl {
            distro: distro.trim().to_string(),
        },
        _ => same_acp::exec::ExecTarget::Host,
    }
}

/// Resolves which MCP servers are active and what permissions apply for `ctx`.
pub fn resolve_mcp_policy(storage: &Storage, ctx: &McpScopeContext) -> Result<ResolvedMcpPolicy> {
    let (servers, assignments, all_rules) = storage.snapshot_mcp_policy_inputs()?;
    Ok(resolve_from_parts(&servers, &assignments, &all_rules, ctx))
}

pub fn resolve_from_parts(
    servers: &[McpServerConfig],
    assignments: &[McpServerAssignment],
    all_rules: &[McpToolRule],
    ctx: &McpScopeContext,
) -> ResolvedMcpPolicy {
    let scope_chain: Vec<(McpScope, &str)> = [
        ctx.workspace_id
            .as_deref()
            .map(|id| (McpScope::Workspace, id)),
        ctx.project_id.as_deref().map(|id| (McpScope::Project, id)),
        if ctx.quest_extension_enabled {
            ctx.quest_id.as_deref().map(|id| (McpScope::Quest, id))
        } else {
            None
        },
        ctx.session_id.as_deref().map(|id| (McpScope::Session, id)),
    ]
    .into_iter()
    .flatten()
    .collect();

    let mut resolved = Vec::new();

    for server in servers {
        // Check if this server's defining scope applies to `ctx`.
        let in_scope = match server.scope {
            McpScope::Global => true,
            McpScope::Workspace => {
                server.scope_id.as_deref() == ctx.workspace_id.as_deref()
                    && ctx.workspace_id.is_some()
            }
            McpScope::Project => {
                server.scope_id.as_deref() == ctx.project_id.as_deref() && ctx.project_id.is_some()
            }
            McpScope::Quest => {
                ctx.quest_extension_enabled
                    && server.scope_id.as_deref() == ctx.quest_id.as_deref()
                    && ctx.quest_id.is_some()
            }
            McpScope::Session => {
                server.scope_id.as_deref() == ctx.session_id.as_deref() && ctx.session_id.is_some()
            }
        };
        if !in_scope {
            continue;
        }

        let mut enabled = server.enabled;
        let mut effective_perm = server.default_permission;

        // Apply lower-scope overrides in hierarchy order.
        // Security invariant: if an upper scope explicitly sets Deny, no lower
        // scope can relax it back to Allow or Ask.
        for &(scope, scope_id) in &scope_chain {
            if scope <= server.scope {
                continue;
            }
            if let Some(assign) = assignments
                .iter()
                .find(|a| a.server_id == server.id && a.scope == scope && a.scope_id == scope_id)
            {
                if let Some(en) = assign.enabled {
                    enabled = en;
                }
                effective_perm = McpPermissionMode::merge_with_override(
                    effective_perm,
                    assign.permission_override,
                );
            }
        }

        if !enabled || effective_perm == McpPermissionMode::Deny {
            continue;
        }

        let mut tool_rules = BTreeMap::new();
        for rule in all_rules.iter().filter(|r| r.server_id == server.id) {
            tool_rules.insert(
                rule.tool_name.clone(),
                ResolvedToolPolicy {
                    permission: McpPermissionMode::merge_with_override(
                        effective_perm,
                        Some(rule.permission),
                    ),
                    read_only_safe: rule.read_only_safe,
                },
            );
        }

        // In Read Only mode, skip servers that have neither `read_only_allowed`
        // nor any explicitly `read_only_safe` tool rule.
        if ctx.read_only
            && !server.read_only_allowed
            && !tool_rules
                .values()
                .any(|r| r.read_only_safe && r.permission != McpPermissionMode::Deny)
        {
            continue;
        }

        resolved.push(ResolvedServerEntry {
            config: server.clone(),
            policy: ResolvedServerPolicy {
                server_id: server.id.clone(),
                server_name: server.name.clone(),
                default_permission: effective_perm,
                read_only_allowed: server.read_only_allowed,
                tool_rules,
            },
        });
    }

    let native = NativeMcpPolicy {
        enabled: ctx.native_mcp_enabled,
        project_id: ctx.project_id.clone(),
        quest_id: if ctx.quest_extension_enabled {
            ctx.quest_id.clone()
        } else {
            None
        },
        session_id: ctx.session_id.clone(),
        task_id: if ctx.quest_extension_enabled {
            ctx.task_id.clone()
        } else {
            None
        },
        attempt_id: if ctx.quest_extension_enabled {
            ctx.attempt_id.clone()
        } else {
            None
        },
        role: if ctx.quest_extension_enabled {
            ctx.native_role
        } else {
            NativeMcpRole::StandardSession
        },
        allow_personal_read: ctx.allow_personal_memory_read,
        allow_memory_read: ctx.native_mcp_enabled
            && ((!ctx.disable_project_memory && ctx.project_id.is_some())
                || ctx.allow_personal_memory_read),
        allow_memory_propose: ctx.native_mcp_enabled
            && !ctx.read_only
            && !ctx.disable_project_memory
            && ctx.project_id.is_some()
            && ctx.native_role != NativeMcpRole::PartyMember,
        allow_project_memory: !ctx.disable_project_memory,
        allow_quest_mutations_in_read_only: ctx.quest_extension_enabled
            && ctx.allow_quest_planning_mutations
            && ctx.native_role == NativeMcpRole::PartyLeader,
        allow_task_reporting_in_read_only: ctx.quest_extension_enabled
            && ctx.allow_task_reporting_in_read_only
            && ctx.native_role == NativeMcpRole::PartyMember,
        quest_extension_enabled: ctx.quest_extension_enabled,
    };

    ResolvedMcpPolicy {
        read_only: ctx.read_only,
        agent_target: None,
        native,
        servers: resolved,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_override_enables_or_disables_global_server() {
        let s = McpServerConfig::new_stdio("github", "npx", vec!["gh".into()]);
        let assign = McpServerAssignment {
            server_id: s.id.clone(),
            scope: McpScope::Project,
            scope_id: "p1".into(),
            enabled: Some(false),
            permission_override: None,
        };
        let p1_ctx = McpScopeContext {
            project_id: Some("p1".into()),
            ..Default::default()
        };
        let p2_ctx = McpScopeContext {
            project_id: Some("p2".into()),
            ..Default::default()
        };
        assert!(
            resolve_from_parts(&[s.clone()], &[assign.clone()], &[], &p1_ctx)
                .servers
                .is_empty()
        );
        assert_eq!(
            resolve_from_parts(&[s], &[assign], &[], &p2_ctx)
                .servers
                .len(),
            1
        );
    }

    #[test]
    fn read_only_excludes_unapproved_servers() {
        let s = McpServerConfig::new_stdio("shell", "sh", vec![]);
        let ro_ctx = McpScopeContext {
            read_only: true,
            ..Default::default()
        };
        assert!(resolve_from_parts(&[s], &[], &[], &ro_ctx)
            .servers
            .is_empty());
    }

    #[test]
    fn quest_scope_skipped_and_fingerprint_changes_when_quest_extension_disabled() {
        let global_srv = McpServerConfig::new_stdio("global-gh", "npx", vec!["gh".into()]);
        let mut quest_srv = McpServerConfig::new_stdio("quest-only", "npx", vec!["q".into()]);
        quest_srv.scope = McpScope::Quest;
        quest_srv.scope_id = Some("q1".into());

        // Quest-level override disabling the global server.
        let quest_disable_global = McpServerAssignment {
            server_id: global_srv.id.clone(),
            scope: McpScope::Quest,
            scope_id: "q1".into(),
            enabled: Some(false),
            permission_override: None,
        };

        let enabled_ctx = McpScopeContext {
            project_id: Some("p1".into()),
            quest_id: Some("q1".into()),
            session_id: Some("s1".into()),
            native_mcp_enabled: true,
            native_role: NativeMcpRole::PartyLeader,
            allow_quest_planning_mutations: true,
            quest_extension_enabled: true,
            ..Default::default()
        };
        let disabled_ctx = McpScopeContext {
            quest_extension_enabled: false,
            ..enabled_ctx.clone()
        };

        let pol_enabled = resolve_from_parts(
            &[global_srv.clone(), quest_srv.clone()],
            std::slice::from_ref(&quest_disable_global),
            &[],
            &enabled_ctx,
        );
        let pol_disabled = resolve_from_parts(
            &[global_srv.clone(), quest_srv.clone()],
            &[quest_disable_global],
            &[],
            &disabled_ctx,
        );

        // When enabled: quest_srv is in scope, and quest override disables global_srv.
        assert_eq!(pol_enabled.servers.len(), 1);
        assert_eq!(pol_enabled.servers[0].config.id, quest_srv.id);
        assert!(pol_enabled.native.quest_extension_enabled);
        assert!(pol_enabled.native.has_quest_tools());

        // When disabled: McpScope::Quest is skipped (quest_srv excluded, quest override ignored so global_srv stays enabled).
        assert_eq!(pol_disabled.servers.len(), 1);
        assert_eq!(pol_disabled.servers[0].config.id, global_srv.id);
        assert!(!pol_disabled.native.quest_extension_enabled);
        assert!(!pol_disabled.native.has_quest_tools());
        assert!(!pol_disabled.native.has_task_tools());
        // Kernel memory_* permissions remain intact.
        assert!(pol_disabled.native.allow_memory_read);
        assert!(pol_disabled.native.allow_memory_propose);

        // Fingerprint must differ even with identical server lists.
        let only_native_enabled = resolve_from_parts(&[], &[], &[], &enabled_ctx);
        let only_native_disabled = resolve_from_parts(&[], &[], &[], &disabled_ctx);
        assert_ne!(
            only_native_enabled.fingerprint(),
            only_native_disabled.fingerprint()
        );
    }
}
