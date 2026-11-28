//! Lifecycle and connection pool management for upstream MCP servers.
//!
//! - Connections are initialized lazily on demand (or when listing tools).
//! - Failures are isolated per server so one broken server never takes down
//!   the rest of the Gateway.
//! - Reconnects happen cleanly if a server previously crashed, but in-flight
//!   tool calls are NEVER auto-retried to prevent double execution of write tools.

use crate::resolver::ResolvedServerEntry;
use crate::transport::{connect_upstream, UpstreamService};
use anyhow::{anyhow, Result};
use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CallToolResult, CancelledNotificationParam,
    ClientRequest, ServerResult, Tool,
};
use rmcp::service::PeerRequestOptions;
use same_acp::exec::ExecTarget;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;

struct ManagedServer {
    entry: ResolvedServerEntry,
    service: Mutex<Option<Arc<UpstreamService>>>,
}

pub struct UpstreamPool {
    servers: HashMap<String, Arc<ManagedServer>>,
    order: Vec<String>,
    cwd: PathBuf,
    agent_target: ExecTarget,
    list_changed_tx: Option<mpsc::UnboundedSender<String>>,
}

impl UpstreamPool {
    pub fn new(
        entries: Vec<ResolvedServerEntry>,
        cwd: PathBuf,
        agent_target: ExecTarget,
        list_changed_tx: Option<mpsc::UnboundedSender<String>>,
    ) -> Self {
        let mut servers = HashMap::with_capacity(entries.len());
        let mut order = Vec::with_capacity(entries.len());
        for entry in entries {
            let id = entry.config.id.clone();
            order.push(id.clone());
            servers.insert(
                id,
                Arc::new(ManagedServer {
                    entry,
                    service: Mutex::new(None),
                }),
            );
        }
        Self {
            servers,
            order,
            cwd,
            agent_target,
            list_changed_tx,
        }
    }

    pub fn server_entries(&self) -> Vec<&ResolvedServerEntry> {
        self.order
            .iter()
            .filter_map(|id| self.servers.get(id).map(|m| &m.entry))
            .collect()
    }

    pub fn get_entry(&self, server_id: &str) -> Option<&ResolvedServerEntry> {
        self.servers.get(server_id).map(|m| &m.entry)
    }

    /// Returns a live upstream service for `server_id`, connecting lazily (or
    /// reconnecting if the previous connection closed).
    async fn ensure_connected(&self, server_id: &str) -> Result<Arc<UpstreamService>> {
        let managed = self
            .servers
            .get(server_id)
            .ok_or_else(|| anyhow!("Unknown MCP server id '{server_id}'"))?;

        let mut guard = managed.service.lock().await;
        if let Some(svc) = guard.as_ref() {
            if !svc.is_closed() {
                return Ok(svc.clone());
            }
            tracing::warn!(
                mcp_server = %managed.entry.config.name,
                "Upstream MCP server connection closed; reconnecting"
            );
            *guard = None;
        }

        let svc = connect_upstream(
            &managed.entry.config,
            &self.cwd,
            &self.agent_target,
            self.list_changed_tx.clone(),
        )
        .await?;
        let arc = Arc::new(svc);
        *guard = Some(arc.clone());
        Ok(arc)
    }

    /// Lists all tools from `server_id` (handling upstream pagination).
    pub async fn list_tools(&self, server_id: &str) -> Result<Vec<Tool>> {
        let managed = self
            .servers
            .get(server_id)
            .ok_or_else(|| anyhow!("Unknown MCP server id '{server_id}'"))?;
        let timeout = Duration::from_secs(managed.entry.config.timeout_secs.max(1));
        let svc = self.ensure_connected(server_id).await?;

        match tokio::time::timeout(timeout, svc.peer().list_all_tools()).await {
            Ok(Ok(tools)) => Ok(tools),
            Ok(Err(err)) => {
                // Drop broken connection so a subsequent call can reconnect.
                let mut guard = managed.service.lock().await;
                if guard.as_ref().is_some_and(|s| Arc::ptr_eq(s, &svc)) {
                    *guard = None;
                }
                Err(anyhow!(
                    "Failed to list tools from MCP server '{}': {err}",
                    managed.entry.config.name
                ))
            }
            Err(_) => {
                // Drop unresponsive connection so the next discovery retry reconnects.
                let mut guard = managed.service.lock().await;
                if guard.as_ref().is_some_and(|s| Arc::ptr_eq(s, &svc)) {
                    *guard = None;
                }
                Err(anyhow!(
                    "Timed out listing tools from MCP server '{}'",
                    managed.entry.config.name
                ))
            }
        }
    }

    /// Invokes a tool on `server_id` with timeout and cancellation support.
    /// Does NOT auto-retry on failure to avoid duplicate side effects.
    pub async fn call_tool(
        &self,
        server_id: &str,
        params: CallToolRequestParams,
        cancel: CancellationToken,
    ) -> Result<CallToolResult> {
        if cancel.is_cancelled() {
            return Err(anyhow!("Tool call cancelled"));
        }
        let managed = self
            .servers
            .get(server_id)
            .ok_or_else(|| anyhow!("Unknown MCP server id '{server_id}'"))?;
        let timeout = Duration::from_secs(managed.entry.config.timeout_secs.max(1));
        let svc = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(anyhow!("Tool call cancelled")),
            res = self.ensure_connected(server_id) => res?,
        };
        if cancel.is_cancelled() {
            return Err(anyhow!("Tool call cancelled"));
        }

        let peer = svc.peer().clone();
        let handle = peer
            .send_cancellable_request(
                ClientRequest::CallToolRequest(CallToolRequest::new(params)),
                PeerRequestOptions::with_timeout(timeout),
            )
            .await
            .map_err(|err| anyhow!("Upstream MCP error: {err}"))?;
        let req_id = handle.id.clone();

        let outcome = tokio::select! {
            _ = cancel.cancelled() => {
                let _ = peer
                    .notify_cancelled(CancelledNotificationParam::new(
                        Some(req_id),
                        Some("cancelled by client".to_string()),
                    ))
                    .await;
                return Err(anyhow!("Tool call cancelled"));
            }
            res = handle.await_response() => res,
        };

        match outcome {
            Ok(ServerResult::CallToolResult(result)) => Ok(result),
            Ok(other) => Err(anyhow!("Unexpected upstream MCP response: {other:?}")),
            Err(rmcp::service::ServiceError::Timeout { .. }) => Err(anyhow!(
                "MCP tool call timed out after {}s",
                managed.entry.config.timeout_secs
            )),
            Err(err) => {
                if svc.is_closed() {
                    let mut guard = managed.service.lock().await;
                    if guard.as_ref().is_some_and(|s| Arc::ptr_eq(s, &svc)) {
                        *guard = None;
                    }
                }
                Err(anyhow!("Upstream MCP error: {err}"))
            }
        }
    }

    /// Gracefully shuts down all connected upstream MCP servers.
    pub async fn shutdown_all(&self) {
        for managed in self.servers.values() {
            let svc = managed.service.lock().await.take();
            if let Some(svc) = svc {
                // If we hold the last Arc, cancel gracefully; otherwise drop.
                if let Ok(owned) = Arc::try_unwrap(svc) {
                    let _ = tokio::time::timeout(Duration::from_secs(3), owned.cancel()).await;
                }
            }
        }
    }
}
