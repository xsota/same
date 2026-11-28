//! High-level registry for managing MCP servers, assignments, tool rules,
//! credentials, and JSON import/export.

use crate::credentials;
use anyhow::Result;
use chrono::Utc;
use same_core::{
    export_mcp_servers_json, parse_mcp_servers_json, EventBus, McpAuthType, McpPermissionMode,
    McpScope, McpServerAssignment, McpServerConfig, McpToolRule, SameEvent, Storage,
};
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone)]
pub struct McpRegistry {
    storage: Arc<Storage>,
    events: EventBus,
}

impl McpRegistry {
    pub fn new(storage: Arc<Storage>, events: EventBus) -> Self {
        Self { storage, events }
    }

    pub fn list_servers(&self) -> Result<Vec<McpServerConfig>> {
        self.storage.list_mcp_servers()
    }

    pub fn get_server(&self, id: &str) -> Result<Option<McpServerConfig>> {
        self.storage.get_mcp_server(id)
    }

    pub fn save_server(
        &self,
        mut server: McpServerConfig,
        secret: Option<&str>,
    ) -> Result<McpServerConfig> {
        let existing = self.storage.get_mcp_server(&server.id)?;
        let is_new = existing.is_none();
        let prev_cred_ref = existing.as_ref().and_then(|e| e.credential_ref.clone());
        server.updated_at = Utc::now();

        // If an existing server's upstream command/URL/transport/launch context
        // changed, revoke prior Read Only approvals and stale per-tool rules so
        // the replacement server cannot silently inherit approval.
        let upstream_changed = existing.as_ref().is_some_and(|prev| {
            prev.transport != server.transport
                || prev.command != server.command
                || prev.args != server.args
                || prev.url != server.url
                || prev.exec_mode != server.exec_mode
                || prev.env != server.env
                || prev.headers != server.headers
        });
        if upstream_changed {
            server.read_only_allowed = false;
        }

        // Never silently forward an existing stored credential to a changed
        // destination endpoint unless the caller explicitly supplied a new secret.
        let destination_changed = existing.as_ref().is_some_and(|prev| {
            prev.transport != server.transport
                || prev.command != server.command
                || prev.args != server.args
                || prev.url != server.url
        });
        let has_new_secret = secret.is_some_and(|s| !s.is_empty());
        if destination_changed && !has_new_secret {
            server.credential_ref = None;
        }

        // Stage any replacement secret under a fresh key so a failed SQLite
        // save never corrupts the existing server's stored credential.
        let mut staged_key: Option<String> = None;
        if let Some(sec) = secret.filter(|s| !s.is_empty()) {
            let new_key = credentials::new_credential_key(&server.id);
            credentials::store_secret(&new_key, sec)?;
            server.credential_ref = Some(new_key.clone());
            staged_key = Some(new_key);
        }

        // Atomically commit the server upsert and (if needed) clear old tool rules.
        if let Err(err) = self
            .storage
            .upsert_mcp_server_and_clear_rules(&server, upstream_changed)
        {
            if let Some(key) = staged_key.as_deref() {
                let _ = credentials::delete_secret(key);
            }
            return Err(err);
        }

        // Delete superseded credential only after the DB transaction committed.
        if let Some(old_key) = prev_cred_ref.as_deref() {
            if server.credential_ref.as_deref() != Some(old_key) {
                let _ = credentials::delete_secret(old_key);
            }
        }

        if is_new {
            self.events.publish(SameEvent::McpServerCreated {
                server_id: server.id.clone(),
            });
        } else {
            self.events.publish(SameEvent::McpServerUpdated {
                server_id: server.id.clone(),
            });
        }
        self.events.publish(SameEvent::McpConfigChanged);
        Ok(server)
    }

    pub fn delete_server(&self, id: &str) -> Result<()> {
        if let Some(srv) = self.storage.get_mcp_server(id)? {
            if let Some(cred_ref) = srv.credential_ref.as_deref() {
                let _ = credentials::delete_secret(cred_ref);
            }
        }
        self.storage.delete_mcp_server(id)?;
        self.events.publish(SameEvent::McpServerDeleted {
            server_id: id.to_string(),
        });
        self.events.publish(SameEvent::McpConfigChanged);
        Ok(())
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        self.storage.set_mcp_server_enabled(id, enabled)?;
        self.events.publish(SameEvent::McpServerUpdated {
            server_id: id.to_string(),
        });
        self.events.publish(SameEvent::McpConfigChanged);
        Ok(())
    }

    pub fn set_project_assignment(
        &self,
        server_id: &str,
        project_id: &str,
        enabled: Option<bool>,
        permission_override: Option<McpPermissionMode>,
    ) -> Result<()> {
        if enabled.is_none() && permission_override.is_none() {
            self.storage
                .delete_mcp_assignment(server_id, McpScope::Project, project_id)?;
        } else {
            self.storage.upsert_mcp_assignment(&McpServerAssignment {
                server_id: server_id.to_string(),
                scope: McpScope::Project,
                scope_id: project_id.to_string(),
                enabled,
                permission_override,
            })?;
        }
        self.events.publish(SameEvent::McpAssignmentChanged {
            server_id: server_id.to_string(),
            scope_id: project_id.to_string(),
        });
        self.events.publish(SameEvent::McpConfigChanged);
        Ok(())
    }

    pub fn list_assignments(&self) -> Result<Vec<McpServerAssignment>> {
        self.storage.list_mcp_assignments()
    }

    pub fn set_tool_rule(&self, rule: &McpToolRule) -> Result<()> {
        self.storage.upsert_mcp_tool_rule(rule)?;
        self.events.publish(SameEvent::McpConfigChanged);
        Ok(())
    }

    pub fn list_tool_rules(&self, server_id: Option<&str>) -> Result<Vec<McpToolRule>> {
        self.storage.list_mcp_tool_rules(server_id)
    }

    /// Imports one or more MCP servers from standard JSON.
    /// `enable_on_confirm` should only be `true` when the user has explicitly
    /// confirmed the import.
    pub fn import_json(
        &self,
        raw: &str,
        scope: McpScope,
        scope_id: Option<String>,
        enable_on_confirm: bool,
    ) -> Result<Vec<McpServerConfig>> {
        let mut imported = parse_mcp_servers_json(raw, scope, scope_id.clone())?;

        // Pre-validate the entire batch for cross-scope conflicts before
        // writing any servers or credentials.
        for item in &mut imported {
            item.config.enabled = enable_on_confirm;
            if let Some(existing) = self.storage.get_mcp_server_by_name(&item.config.name)? {
                if existing.scope != scope || existing.scope_id != scope_id {
                    anyhow::bail!(
                        "MCP server '{}' already exists in a different scope ({}); rename it or import into the same scope",
                        item.config.name,
                        existing.scope.as_str()
                    );
                }
                item.config.id = existing.id.clone();
                item.config.created_at = existing.created_at;
                // Preserve existing permission policy (Ask / Deny / Allow) and
                // Read Only opt-in; `save_server` will revoke Read Only if the
                // upstream command/URL changed.
                item.config.default_permission = existing.default_permission;
                item.config.read_only_allowed = existing.read_only_allowed;

                // Preserve existing keyring authentication when re-importing a
                // credential-free export for the same upstream endpoint.
                let same_endpoint = existing.transport == item.config.transport
                    && existing.command == item.config.command
                    && existing.args == item.config.args
                    && existing.url == item.config.url;
                if same_endpoint
                    && item.config.auth_type == McpAuthType::None
                    && item.extracted_secret.is_none()
                {
                    item.config.auth_type = existing.auth_type;
                    item.config.auth_header = existing.auth_header;
                    item.config.credential_ref = existing.credential_ref;
                }
            }
        }

        let mut saved = Vec::with_capacity(imported.len());
        for item in imported {
            let server_id = item.config.id.clone();
            let cfg = self.save_server(item.config, item.extracted_secret.as_deref())?;
            if !enable_on_confirm {
                // Ensure existing project-level `enabled = true` overrides
                // cannot activate an unconfirmed/disabled re-import.
                self.storage
                    .clear_enabled_mcp_assignments_for_server(&server_id)?;
            }
            saved.push(cfg);
        }
        Ok(saved)
    }

    /// Exports all registered servers as standard `{"mcpServers": {...}}` JSON
    /// (excluding credentials by default).
    pub fn export_json(&self) -> Result<Value> {
        let servers = self.storage.list_mcp_servers()?;
        Ok(export_mcp_servers_json(&servers))
    }
}
