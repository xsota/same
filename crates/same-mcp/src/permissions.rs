//! Access control and Read Only enforcement for MCP tool calls.

use same_core::McpPermissionMode;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Effective permission policy for one MCP server within a Gateway profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedServerPolicy {
    pub server_id: String,
    pub server_name: String,
    pub default_permission: McpPermissionMode,
    /// Whether the user explicitly opted this server into Read Only mode.
    pub read_only_allowed: bool,
    /// Per-tool overrides keyed by original upstream tool name.
    #[serde(default)]
    pub tool_rules: BTreeMap<String, ResolvedToolPolicy>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedToolPolicy {
    pub permission: McpPermissionMode,
    /// Explicitly marked safe for Read Only mode by the user.
    pub read_only_safe: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolDecision {
    Allow,
    Ask,
    Deny(&'static str),
}

/// Evaluates whether `tool_name` on `server` may execute under `read_only`.
///
/// Security invariants:
/// - In Read Only mode, external MCP tools are DENIED by default unless
///   explicitly marked safe by the user (`tool_rule.read_only_safe` or
///   `server.read_only_allowed`). An upstream server's self-reported
///   `readOnlyHint` is NEVER trusted on its own.
/// - `Deny` at the server level cannot be overridden to `Allow` by a tool rule.
pub fn evaluate_tool_permission(
    server: &ResolvedServerPolicy,
    tool_name: &str,
    read_only: bool,
) -> ToolDecision {
    let tool_rule = server.tool_rules.get(tool_name);
    let effective = McpPermissionMode::merge_with_override(
        server.default_permission,
        tool_rule.map(|r| r.permission),
    );

    if effective == McpPermissionMode::Deny {
        return ToolDecision::Deny("Tool execution is denied by MCP permission policy");
    }

    if read_only {
        let explicitly_safe = tool_rule
            .map(|r| r.read_only_safe)
            .unwrap_or(server.read_only_allowed);
        if !explicitly_safe {
            return ToolDecision::Deny(
                "Tool is blocked in Read Only mode (not explicitly approved as read-only safe)",
            );
        }
    }

    match effective {
        McpPermissionMode::Allow => ToolDecision::Allow,
        McpPermissionMode::Ask => ToolDecision::Ask,
        McpPermissionMode::Deny => ToolDecision::Deny("Tool execution is denied"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_policy() -> ResolvedServerPolicy {
        let mut tool_rules = BTreeMap::new();
        tool_rules.insert(
            "safe_read".to_string(),
            ResolvedToolPolicy {
                permission: McpPermissionMode::Allow,
                read_only_safe: true,
            },
        );
        tool_rules.insert(
            "drop_table".to_string(),
            ResolvedToolPolicy {
                permission: McpPermissionMode::Deny,
                read_only_safe: false,
            },
        );
        ResolvedServerPolicy {
            server_id: "s1".into(),
            server_name: "mysql".into(),
            default_permission: McpPermissionMode::Allow,
            read_only_allowed: false,
            tool_rules,
        }
    }

    #[test]
    fn blocks_unapproved_tools_in_read_only_mode() {
        let p = sample_policy();
        assert!(matches!(
            evaluate_tool_permission(&p, "query", true),
            ToolDecision::Deny(_)
        ));
        assert_eq!(
            evaluate_tool_permission(&p, "safe_read", true),
            ToolDecision::Allow
        );
        assert_eq!(
            evaluate_tool_permission(&p, "query", false),
            ToolDecision::Allow
        );
    }

    #[test]
    fn server_deny_overrides_tool_allow() {
        let mut p = sample_policy();
        p.default_permission = McpPermissionMode::Deny;
        assert!(matches!(
            evaluate_tool_permission(&p, "safe_read", false),
            ToolDecision::Deny(_)
        ));
    }
}
