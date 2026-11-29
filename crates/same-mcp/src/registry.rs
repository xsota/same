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
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

/// Lease duration (in seconds) before a staged credential key is considered
/// abandoned by another process sharing `same.db`. On normal commit the row is
/// removed atomically; on error it is marked ready for immediate cleanup.
const STAGING_DELETE_LEASE_SECS: i64 = 300;
/// Lease duration (in seconds) for an active keyring deletion attempt so a
/// crashed deleter is automatically recovered on retry.
const DELETE_CLAIM_LEASE_SECS: i64 = 60;

#[derive(Debug, Clone)]
pub struct McpSaveOutcome {
    pub server: McpServerConfig,
    /// Present when the server configuration was committed and any previous
    /// credentials are no longer active, but deleting the old OS keyring
    /// entries failed and has been persisted for automatic retry.
    pub cleanup_warning: Option<String>,
}

#[derive(Clone)]
pub struct McpRegistry {
    storage: Arc<Storage>,
    events: EventBus,
    /// Keys currently being staged by an in-progress `save_server` call so a
    /// concurrent background drain never deletes a key before SQLite commits.
    in_flight_staged_keys: Arc<Mutex<HashSet<String>>>,
}

impl McpRegistry {
    pub fn new(storage: Arc<Storage>, events: EventBus) -> Self {
        let registry = Self {
            storage,
            events,
            in_flight_staged_keys: Arc::new(Mutex::new(HashSet::new())),
        };
        registry.spawn_pending_secret_delete_drain();
        if registry
            .storage
            .next_pending_mcp_secret_delete_ready_at()
            .is_ok_and(|next| next.is_some())
        {
            let bg = registry.clone();
            std::thread::spawn(move || {
                while let Ok(Some(next_ready_at)) =
                    bg.storage.next_pending_mcp_secret_delete_ready_at()
                {
                    let delay = (next_ready_at - Utc::now())
                        .to_std()
                        .unwrap_or_default()
                        .min(std::time::Duration::from_secs(
                            (STAGING_DELETE_LEASE_SECS + 5) as u64,
                        ));
                    if !delay.is_zero() {
                        std::thread::sleep(delay);
                    }
                    bg.drain_pending_secret_deletes();
                }
            });
        }
        registry
    }

    fn spawn_pending_secret_delete_drain(&self) {
        let has_work = self
            .storage
            .list_pending_mcp_secret_deletes()
            .is_ok_and(|keys| {
                let in_flight = self.in_flight_staged_keys.lock().ok();
                keys.iter()
                    .any(|k| in_flight.as_ref().is_none_or(|set| !set.contains(k)))
            });
        if has_work {
            let bg = self.clone();
            std::thread::spawn(move || {
                bg.drain_pending_secret_deletes();
            });
        }
    }

    fn delete_pending_key(&self, key: &str) -> Result<()> {
        // Atomically transition to `'deleting'` with a recovery lease so a
        // concurrent writer cannot promote `key` and a crashed deleter is
        // recovered automatically once the lease expires.
        if !self
            .storage
            .claim_pending_mcp_secret_delete(key, DELETE_CLAIM_LEASE_SECS)?
        {
            return Ok(());
        }
        if let Err(err) = credentials::delete_secret(key) {
            let _ = self.storage.release_pending_mcp_secret_delete(key);
            return Err(err);
        }
        if let Err(err) = self.storage.remove_pending_mcp_secret_delete(key) {
            tracing::warn!(
                error = %err,
                "Failed to remove completed MCP credential deletion record"
            );
        }
        Ok(())
    }

    fn drain_pending_secret_deletes(&self) {
        let keys = match self.storage.list_pending_mcp_secret_deletes() {
            Ok(keys) => keys,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "Failed to list pending MCP credential deletions"
                );
                return;
            }
        };
        for key in keys {
            if self
                .in_flight_staged_keys
                .lock()
                .is_ok_and(|set| set.contains(&key))
            {
                continue;
            }
            if let Err(err) = self.delete_pending_key(&key) {
                tracing::warn!(
                    error = %err,
                    "Failed to delete pending MCP credential entry; retained for retry"
                );
            }
        }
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
        clear_stored_secrets: bool,
    ) -> Result<McpSaveOutcome> {
        let existing = self.storage.get_mcp_server(&server.id)?;
        let is_new = existing.is_none();
        let prev_cred_ref = existing.as_ref().and_then(|e| e.credential_ref.clone());
        // Always derive the baseline credential_ref from the current DB row
        // rather than the caller's form snapshot so a stale edit form can never
        // restore a credential that another window/instance already cleared.
        server.credential_ref = prev_cred_ref.clone();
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
                || clear_stored_secrets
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
        if (destination_changed || clear_stored_secrets) && !has_new_secret {
            server.credential_ref = None;
        }

        // Stage any replacement secret bundle under a fresh key so a failed
        // SQLite save never corrupts the existing server's stored credentials.
        // Record the staged key in `mcp_pending_secret_deletes` BEFORE writing
        // to the OS keyring so a crash mid-stage is recoverable on next startup;
        // `upsert_mcp_server_and_clear_rules` atomically removes it on commit.
        let mut staged_key: Option<String> = None;
        if let Some(new_bundle) = secrets.filter(|b| !b.is_empty()) {
            let mut effective = if !destination_changed && !clear_stored_secrets {
                match prev_cred_ref.as_deref() {
                    Some(k) => credentials::load_secret_bundle(k)?.unwrap_or_default(),
                    None => McpSecretBundle::default(),
                }
            } else {
                McpSecretBundle::default()
            };
            effective.merge_from(new_bundle);
            let new_key = credentials::new_credential_key(&server.id);
            if let Ok(mut set) = self.in_flight_staged_keys.lock() {
                set.insert(new_key.clone());
            }
            if let Err(err) = self
                .storage
                .add_staged_mcp_secret_delete(&new_key, STAGING_DELETE_LEASE_SECS)
            {
                if let Ok(mut set) = self.in_flight_staged_keys.lock() {
                    set.remove(&new_key);
                }
                return Err(err);
            }
            if let Err(err) = credentials::store_secret_bundle(&new_key, &effective) {
                let _ = self.storage.mark_pending_mcp_secret_delete_ready(&new_key);
                if let Ok(mut set) = self.in_flight_staged_keys.lock() {
                    set.remove(&new_key);
                }
                self.spawn_pending_secret_delete_drain();
                return Err(err);
            }
            server.credential_ref = Some(new_key.clone());
            staged_key = Some(new_key);
        }

        // Atomically commit the server upsert, optional tool-rule clear,
        // staged-key promotion, and persistent cleanup record for any
        // superseded credential key.
        let superseded_cred_ref = prev_cred_ref
            .as_deref()
            .filter(|old| server.credential_ref.as_deref() != Some(*old));
        let commit_res = self.storage.upsert_mcp_server_and_clear_rules(
            &server,
            upstream_changed,
            (!is_new).then_some(prev_cred_ref.as_deref()),
            staged_key.as_deref(),
            superseded_cred_ref,
        );
        if commit_res.is_err() {
            if let Some(key) = staged_key.as_deref() {
                let _ = self.storage.mark_pending_mcp_secret_delete_ready(key);
            }
        }
        if let Some(key) = staged_key.as_deref() {
            if let Ok(mut set) = self.in_flight_staged_keys.lock() {
                set.remove(key);
            }
        }
        if let Err(err) = commit_res {
            if staged_key.is_some() {
                self.spawn_pending_secret_delete_drain();
            }
            return Err(err);
        }

        // Publish events as soon as the DB transaction committed so UI and
        // gateway immediately stop using any superseded credential reference.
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

        // When the caller explicitly cleared stored secrets, attempt only the
        // just-superseded key inline so we can immediately report a cleanup
        // warning if the OS keyring rejects deletion; retry any remaining
        // backlog off the UI thread so unrelated failures never freeze the form.
        let cleanup_warning = if clear_stored_secrets {
            match superseded_cred_ref {
                Some(old_key) => match self.delete_pending_key(old_key) {
                    Ok(()) => None,
                    Err(err) => {
                        tracing::warn!(
                            server_id = %server.id,
                            error = %err,
                            "Failed to delete cleared MCP credential entry; retained for retry"
                        );
                        Some(format!(
                            "Server settings were saved and previous credentials are no longer active, but deleting the old OS credential entries failed (will retry on next restart or MCP update): {err:#}"
                        ))
                    }
                },
                None => None,
            }
        } else {
            None
        };
        self.spawn_pending_secret_delete_drain();

        Ok(McpSaveOutcome {
            server,
            cleanup_warning,
        })
    }

    pub fn delete_server(&self, id: &str) -> Result<()> {
        self.storage.delete_mcp_server(id)?;
        self.events.publish(SameEvent::McpServerDeleted {
            server_id: id.to_string(),
        });
        self.events.publish(SameEvent::McpConfigChanged);
        self.spawn_pending_secret_delete_drain();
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

        // 2. Stage all replacement secret bundles in the OS keyring before touching SQLite,
        //    registering each new key in the persistent cleanup outbox first so partial
        //    writes or crashes remain recoverable on startup.
        let mut staged_keys: Vec<String> = Vec::new();
        for item in &mut prepared {
            if let Some(bundle) = item.secrets.as_ref() {
                let new_key = credentials::new_credential_key(&item.config.id);
                if let Ok(mut set) = self.in_flight_staged_keys.lock() {
                    set.insert(new_key.clone());
                }
                if let Err(err) = self
                    .storage
                    .add_staged_mcp_secret_delete(&new_key, STAGING_DELETE_LEASE_SECS)
                {
                    for k in &staged_keys {
                        let _ = self.storage.mark_pending_mcp_secret_delete_ready(k);
                    }
                    if let Ok(mut set) = self.in_flight_staged_keys.lock() {
                        set.remove(&new_key);
                        for k in &staged_keys {
                            set.remove(k);
                        }
                    }
                    if !staged_keys.is_empty() {
                        self.spawn_pending_secret_delete_drain();
                    }
                    return Err(err);
                }
                staged_keys.push(new_key.clone());
                if let Err(err) = credentials::store_secret_bundle(&new_key, bundle) {
                    for k in &staged_keys {
                        let _ = self.storage.mark_pending_mcp_secret_delete_ready(k);
                    }
                    if let Ok(mut set) = self.in_flight_staged_keys.lock() {
                        for k in &staged_keys {
                            set.remove(k);
                        }
                    }
                    self.spawn_pending_secret_delete_drain();
                    return Err(err);
                }
                item.config.credential_ref = Some(new_key);
            }
        }

        // 3. Commit all servers, rule resets, assignment clears, staged-key
        //    promotions, and superseded-key outbox records atomically.
        let clear_enabled = !enable_on_confirm;
        let batch_ops: Vec<(McpServerConfig, bool, bool, Option<Option<String>>)> = prepared
            .iter()
            .map(|p| {
                (
                    p.config.clone(),
                    p.upstream_changed,
                    clear_enabled,
                    (!p.is_new).then(|| p.prev_cred_ref.clone()),
                )
            })
            .collect();
        let superseded_refs: Vec<String> = prepared
            .iter()
            .filter_map(|p| {
                p.prev_cred_ref
                    .as_deref()
                    .filter(|old| p.config.credential_ref.as_deref() != Some(*old))
                    .map(str::to_string)
            })
            .collect();
        let commit_res =
            self.storage
                .apply_mcp_server_batch(&batch_ops, &staged_keys, &superseded_refs);
        if commit_res.is_err() {
            for k in &staged_keys {
                let _ = self.storage.mark_pending_mcp_secret_delete_ready(k);
            }
        }
        if !staged_keys.is_empty() {
            if let Ok(mut set) = self.in_flight_staged_keys.lock() {
                for k in &staged_keys {
                    set.remove(k);
                }
            }
        }
        if let Err(err) = commit_res {
            if !staged_keys.is_empty() {
                self.spawn_pending_secret_delete_drain();
            }
            return Err(err);
        }

        // 4. Publish events and drain superseded credentials in the background.
        let mut saved = Vec::with_capacity(prepared.len());
        for p in prepared {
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
        self.spawn_pending_secret_delete_drain();
        Ok(saved)
    }

    /// Exports all registered servers as standard `{"mcpServers": {...}}` JSON
    /// (excluding credentials by default).
    pub fn export_json(&self) -> Result<Value> {
        let servers = self.storage.list_mcp_servers()?;
        Ok(export_mcp_servers_json(&servers))
    }
}
