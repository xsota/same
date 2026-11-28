//! Tool namespacing and routing table between Gateway-exposed tool names and
//! upstream `(server_id, original_tool_name)` pairs.
//!
//! Exposed names follow `<server_slug>__<tool_slug>` (e.g.
//! `github__search_repositories`) while respecting provider constraints:
//! - ASCII alphanumeric, `_`, `-` only
//! - Maximum length of 64 characters (compatible with OpenAI/Codex, Claude, Gemini)
//! - Deterministic hash suffix on truncation or collision so two servers can
//!   never overwrite each other's tools.

use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// Maximum exposed tool name length across supported providers.
pub const MAX_TOOL_NAME_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRoute {
    pub server_id: String,
    pub server_name: String,
    pub original_name: String,
    pub exposed_name: String,
}

#[derive(Debug, Default, Clone)]
pub struct ToolRouter {
    /// `exposed_name -> ToolRoute` (preserved across refreshes so a disappearing
    /// tool never causes another upstream tool to hijack its exposed name).
    by_exposed: HashMap<String, ToolRoute>,
    /// `(server_id, original_name) -> exposed_name`
    by_upstream: HashMap<(String, String), String>,
}

impl ToolRouter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a tool from `server_id`/`server_name` and returns its stable,
    /// unique Gateway-exposed name.
    pub fn register(&mut self, server_id: &str, server_name: &str, original_name: &str) -> String {
        let key = (server_id.to_string(), original_name.to_string());
        if let Some(existing_exposed) = self.by_upstream.get(&key) {
            return existing_exposed.clone();
        }

        let base = format_namespaced_tool(server_name, original_name);
        let mut candidate = base.clone();

        if let Some(existing) = self.by_exposed.get(&candidate) {
            if existing.server_id == server_id && existing.original_name == original_name {
                return candidate;
            }
            candidate = disambiguate(&base, server_id, original_name);
        }

        // Ultra-rare fallback if even the hash suffix collided.
        let mut counter = 2u32;
        while let Some(existing) = self.by_exposed.get(&candidate) {
            if existing.server_id == server_id && existing.original_name == original_name {
                return candidate;
            }
            let suffix = format!("_{counter}");
            let prefix_len = MAX_TOOL_NAME_LEN.saturating_sub(suffix.len());
            candidate = format!("{}{}", &base[..base.len().min(prefix_len)], suffix);
            counter += 1;
        }

        self.by_upstream.insert(key, candidate.clone());
        self.by_exposed.insert(
            candidate.clone(),
            ToolRoute {
                server_id: server_id.to_string(),
                server_name: server_name.to_string(),
                original_name: original_name.to_string(),
                exposed_name: candidate.clone(),
            },
        );
        candidate
    }

    pub fn resolve(&self, exposed_name: &str) -> Option<&ToolRoute> {
        self.by_exposed.get(exposed_name)
    }

    pub fn clear(&mut self) {
        self.by_exposed.clear();
        self.by_upstream.clear();
    }

    pub fn len(&self) -> usize {
        self.by_exposed.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_exposed.is_empty()
    }
}

/// Sanitizes a server or tool identifier to `[a-zA-Z0-9_-]`.
pub fn sanitize_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_sep = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        "tool".to_string()
    } else {
        out
    }
}

/// Formats `<server_slug>__<tool_slug>` within [`MAX_TOOL_NAME_LEN`].
pub fn format_namespaced_tool(server_name: &str, tool_name: &str) -> String {
    let srv = sanitize_segment(server_name).to_ascii_lowercase();
    let tool = sanitize_segment(tool_name);
    let combined = format!("{srv}__{tool}");
    if combined.len() <= MAX_TOOL_NAME_LEN {
        combined
    } else {
        disambiguate(&combined, server_name, tool_name)
    }
}

fn disambiguate(base: &str, server_key: &str, tool_name: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(server_key.as_bytes());
    hasher.update(b"\0");
    hasher.update(tool_name.as_bytes());
    let digest = hasher.finalize();
    let hash = format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    );
    let suffix = format!("_{hash}");
    let max_prefix = MAX_TOOL_NAME_LEN.saturating_sub(suffix.len());
    let prefix = &base[..base.len().min(max_prefix)];
    format!("{prefix}{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespaces_and_resolves_tools() {
        let mut router = ToolRouter::new();
        let n1 = router.register("s1", "GitHub", "search_repositories");
        let n2 = router.register("s2", "MySQL", "query");
        assert_eq!(n1, "github__search_repositories");
        assert_eq!(n2, "mysql__query");
        let route = router.resolve(&n1).unwrap();
        assert_eq!(route.server_id, "s1");
        assert_eq!(route.original_name, "search_repositories");
    }

    #[test]
    fn avoids_collisions_between_servers() {
        let mut router = ToolRouter::new();
        let n1 = router.register("s1", "my-srv", "query");
        let n2 = router.register("s2", "my-srv", "query");
        assert_ne!(n1, n2);
        assert!(n1.len() <= MAX_TOOL_NAME_LEN);
        assert!(n2.len() <= MAX_TOOL_NAME_LEN);
    }

    #[test]
    fn truncates_overlong_tool_names_within_limit() {
        let long_tool = "a".repeat(80);
        let exposed = format_namespaced_tool("very_long_server_name", &long_tool);
        assert!(exposed.len() <= MAX_TOOL_NAME_LEN);
        assert!(exposed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
    }
}
