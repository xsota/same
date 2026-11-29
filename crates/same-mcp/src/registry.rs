//! High-level registry for managing MCP servers, assignments, tool rules,
//! credentials, and JSON import/export.

use crate::credentials;
use anyhow::Result;
use chrono::Utc;
use same_core::{
    export_mcp_servers_json, parse_mcp_servers_json, EventBus, McpAuthType, McpPermissionMode,
    McpScope, McpSecretBundle, McpServerAssignment, McpServerConfig, McpToolRule, SameEvent,
    Storage,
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
        secrets: Option<&McpSecretBundle>,
    ) -> Result<McpServerConfig> {
        let existing = self.storage.get_mcp_server(&server.id)?;
        let is_new = existing.is_none();
        let prev_cred_ref = existing.as_ref().and_then(|e| e.credential_ref.clone());
        server.updated_at = Utc::now();

        let has_new_secret = secrets.is_some_and(|b| !b.is_empty());

        // If an existing server's upstream command/URL/transport/launch context
        // or authentication changed, revoke prior Read Only approvals and stale
        // per-tool rules so the replacement context cannot silently inherit approval.
        let upstream_changed = existing.as_ref().is_some_and(|prev| {
            prev.transport != server.transport
                || prev.command != server.command
                || prev.args != server.args
                || prev.url != server.url
                || prev.exec_mode != server.exec_mode
                || prev.env != server.env
                || prev.headers != server.headers
                || prev.auth_type != server.auth_type
                || prev.auth_header != server.auth_header
                || has_new_secret
        });
        if upstream_changed {
            server.read_only_allowed = false;
        }

        // Never silently forward an existing stored credential to a changed
        // destination endpoint unless the caller explicitly supplied new secrets.
        let destination_changed = existing.as_ref().is_some_and(|prev| {
            prev.transport != server.transport
                || prev.command != server.command
                || prev.args != server.args
                || prev.url != server.url
                || prev.exec_mode != server.exec_mode
        });
        if destination_changed && !has_new_secret {
            server.credential_ref = None;
        }

        // Stage any replacement secret bundle under a fresh key so a failed
        // SQLite save never corrupts the existing server's stored credentials.
        // When updating the same destination, merge partial updates with any
        // existing bundle so users can update e.g. `CF-Access-Client-Secret`
        // without retyping their Bearer token (or vice versa).
        let mut staged_key: Option<String> = None;
        if let Some(new_bundle) = secrets.filter(|b| !b.is_empty()) {
            let mut effective = if !destination_changed {
                prev_cred_ref
                    .as_deref()
                    .and_then(|k| credentials::load_secret_bundle(k).ok().flatten())
                    .unwrap_or_default()
            } else {
                McpSecretBundle::default()
            };
            effective.merge_from(new_bundle);
            let new_key = credentials::new_credential_key(&server.id);
            credentials::store_secret_bundle(&new_key, &effective)?;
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
        let cred_ref = self
            .storage
            .get_mcp_server(id)?
            .and_then(|srv| srv.credential_ref);
        self.storage.delete_mcp_server(id)?;
        if let Some(key) = cred_ref.as_deref() {
            let _ = credentials::delete_secret(key);
        }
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
        let now = Utc::now();

        struct PreparedImport {
            config: McpServerConfig,
            is_new: bool,
            upstream_changed: bool,
            prev_cred_ref: Option<String>,
            secrets: Option<McpSecretBundle>,
        }

        // 1. Pre-validate all entries for scope conflicts before writing anything.
        let mut prepared = Vec::with_capacity(imported.len());
        for item in imported.drain(..) {
            let mut cfg = item.config;
            cfg.enabled = enable_on_confirm;
            cfg.updated_at = now;
            let secrets = (!item.extracted_secrets.is_empty()).then_some(item.extracted_secrets);
            let has_new_secret = secrets.is_some();

            let existing = self.storage.get_mcp_server_by_name(&cfg.name)?;
            let is_new = existing.is_none();
            let prev_cred_ref = existing.as_ref().and_then(|e| e.credential_ref.clone());
            let mut upstream_changed = false;

            if let Some(existing) = existing {
                if existing.scope != scope || existing.scope_id != scope_id {
                    anyhow::bail!(
                        "MCP server '{}' already exists in a different scope ({}); rename it or import into the same scope",
                        cfg.name,
                        existing.scope.as_str()
                    );
                }
                cfg.id = existing.id.clone();
                cfg.created_at = existing.created_at;
                cfg.default_permission = existing.default_permission;
                cfg.read_only_allowed = existing.read_only_allowed;

                let same_endpoint = existing.transport == cfg.transport
                    && existing.command == cfg.command
                    && existing.args == cfg.args
                    && existing.url == cfg.url
                    && existing.exec_mode == cfg.exec_mode;
                if same_endpoint && cfg.auth_type == McpAuthType::None && !has_new_secret {
                    cfg.auth_type = existing.auth_type;
                    cfg.auth_header = existing.auth_header.clone();
                    cfg.credential_ref = existing.credential_ref.clone();
                }

                upstream_changed = !same_endpoint
                    || existing.exec_mode != cfg.exec_mode
                    || existing.env != cfg.env
                    || existing.headers != cfg.headers
                    || existing.auth_type != cfg.auth_type
                    || existing.auth_header != cfg.auth_header
                    || has_new_secret;
                if upstream_changed {
                    cfg.read_only_allowed = false;
                }
                if !same_endpoint && !has_new_secret {
                    cfg.credential_ref = None;
                }
            }

            prepared.push(PreparedImport {
                config: cfg,
                is_new,
                upstream_changed,
                prev_cred_ref,
                secrets,
            });
        }

        // 2. Stage all replacement secret bundles in the OS keyring before touching SQLite.
        let mut staged_keys: Vec<String> = Vec::new();
        for item in &mut prepared {
            if let Some(bundle) = item.secrets.as_ref() {
                let new_key = credentials::new_credential_key(&item.config.id);
                if let Err(err) = credentials::store_secret_bundle(&new_key, bundle) {
                    for k in &staged_keys {
                        let _ = credentials::delete_secret(k);
                    }
                    return Err(err);
                }
                item.config.credential_ref = Some(new_key.clone());
                staged_keys.push(new_key);
            }
        }

        // 3. Commit all servers, rule resets, and assignment clears atomically.
        let clear_enabled = !enable_on_confirm;
        let batch_ops: Vec<(McpServerConfig, bool, bool)> = prepared
            .iter()
            .map(|p| (p.config.clone(), p.upstream_changed, clear_enabled))
            .collect();
        if let Err(err) = self.storage.apply_mcp_server_batch(&batch_ops) {
            for k in &staged_keys {
                let _ = credentials::delete_secret(k);
            }
            return Err(err);
        }

        // 4. Clean up superseded credentials and publish events.
        let mut saved = Vec::with_capacity(prepared.len());
        for p in prepared {
            if let Some(old_key) = p.prev_cred_ref.as_deref() {
                if p.config.credential_ref.as_deref() != Some(old_key) {
                    let _ = credentials::delete_secret(old_key);
                }
            }
            if p.is_new {
                self.events.publish(SameEvent::McpServerCreated {
                    server_id: p.config.id.clone(),
                });
            } else {
                self.events.publish(SameEvent::McpServerUpdated {
                    server_id: p.config.id.clone(),
                });
            }
            saved.push(p.config);
        }
        self.events.publish(SameEvent::McpConfigChanged);
        Ok(saved)
    }

    /// Exports all registered servers as standard `{"mcpServers": {...}}` JSON
    /// (excluding credentials by default).
    pub fn export_json(&self) -> Result<Value> {
        let servers = self.storage.list_mcp_servers()?;
        Ok(export_mcp_servers_json(&servers))
    }
}
