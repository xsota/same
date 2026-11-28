//! SAME MCP Gateway server (`same mcp serve --profile <profile-id>`).
//!
//! Acts as an MCP Server over stdio to AI agents (Claude Code, Codex, OpenCode,
//! Antigravity, Custom ACP) while routing tool discovery and execution to
//! external MCP servers via [`UpstreamPool`].

use crate::lifecycle::UpstreamPool;
use crate::permissions::{evaluate_tool_permission, ToolDecision};
use crate::resolver::{decode_exec_target, ResolvedMcpPolicy};
use crate::router::ToolRouter;
use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData as McpError,
    Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
    Tool, ToolsCapability,
};
use rmcp::service::{NotificationContext, Peer, RequestContext, RoleServer, ServiceExt};
use rmcp::ServerHandler;
use same_acp::exec::ExecTarget;
use same_core::{McpCallLog, Storage};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Mutex, RwLock};
use uuid::Uuid;

const PAGE_SIZE: usize = 100;
const FAILED_DISCOVERY_RETRY_BACKOFF: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct McpGatewayServer {
    inner: Arc<GatewayInner>,
}

struct GatewayInner {
    profile_id: String,
    session_id: Option<String>,
    read_only: bool,
    pool: UpstreamPool,
    router: RwLock<ToolRouter>,
    cached_tools: RwLock<Vec<Tool>>,
    discovered_once: AtomicBool,
    /// Tracks upstream servers that failed during discovery so subsequent
    /// `tools/list` requests retry them after a bounded backoff.
    failed_servers: RwLock<HashMap<String, Instant>>,
    storage: Option<Arc<Storage>>,
    downstream_peer: Mutex<Option<Peer<RoleServer>>>,
}

impl McpGatewayServer {
    pub fn new(
        profile_id: String,
        session_id: Option<String>,
        policy: ResolvedMcpPolicy,
        cwd: PathBuf,
        agent_target: ExecTarget,
        storage: Option<Arc<Storage>>,
        list_changed_tx: Option<mpsc::UnboundedSender<String>>,
    ) -> Self {
        let read_only = policy.read_only;
        let pool = UpstreamPool::new(policy.servers, cwd, agent_target, list_changed_tx);
        Self {
            inner: Arc::new(GatewayInner {
                profile_id,
                session_id,
                read_only,
                pool,
                router: RwLock::new(ToolRouter::new()),
                cached_tools: RwLock::new(Vec::new()),
                discovered_once: AtomicBool::new(false),
                failed_servers: RwLock::new(HashMap::new()),
                storage,
                downstream_peer: Mutex::new(None),
            }),
        }
    }

    /// Discovers tools from all active upstream servers in parallel, isolates
    /// per-server errors, preserves established tool name bindings, and applies
    /// permission filtering.
    pub async fn refresh_tools(&self) -> Vec<Tool> {
        let entries: Vec<(String, String)> = self
            .inner
            .pool
            .server_entries()
            .into_iter()
            .map(|e| (e.config.id.clone(), e.config.name.clone()))
            .collect();

        let mut join_set = tokio::task::JoinSet::new();
        for (server_id, server_name) in entries {
            let inner = self.inner.clone();
            join_set.spawn(async move {
                let res = inner.pool.list_tools(&server_id).await;
                (server_id, server_name, res)
            });
        }

        let mut collected: Vec<(String, String, Vec<Tool>)> = Vec::new();
        let mut failed_now: HashMap<String, Instant> = HashMap::new();
        while let Some(joined) = join_set.join_next().await {
            match joined {
                Ok((sid, sname, Ok(tools))) => collected.push((sid, sname, tools)),
                Ok((sid, sname, Err(err))) => {
                    tracing::warn!(mcp_server = %sname, "Skipping unavailable MCP server: {err:#}");
                    failed_now.insert(sid, Instant::now());
                }
                Err(err) => {
                    tracing::warn!("Upstream tool discovery task failed: {err}");
                }
            }
        }
        // Keep deterministic order by server name.
        collected.sort_by(|a, b| a.1.cmp(&b.1));

        // Preserve existing `ToolRouter` bindings across refreshes so a missing
        // server can never cause another tool to hijack an already-exposed name.
        let mut router = self.inner.router.write().await;
        let mut exposed_tools = Vec::new();

        for (server_id, server_name, tools) in collected {
            let Some(entry) = self.inner.pool.get_entry(&server_id) else {
                continue;
            };
            for mut tool in tools {
                let original_name = tool.name.to_string();
                let decision =
                    evaluate_tool_permission(&entry.policy, &original_name, self.inner.read_only);
                if matches!(decision, ToolDecision::Deny(_)) {
                    continue;
                }
                let exposed_name = router.register(&server_id, &server_name, &original_name);
                tool.name = exposed_name.into();
                // Prefix description with server name so the agent knows its origin.
                let prefix = format!("[MCP: {server_name}] ");
                tool.description = Some(match tool.description {
                    Some(desc) if !desc.is_empty() => format!("{prefix}{desc}").into(),
                    _ => format!("{prefix}{original_name}").into(),
                });
                exposed_tools.push(tool);
            }
        }
        drop(router);

        *self.inner.failed_servers.write().await = failed_now;
        *self.inner.cached_tools.write().await = exposed_tools.clone();
        self.inner.discovered_once.store(true, Ordering::Release);
        exposed_tools
    }

    pub async fn notify_tools_changed(&self) {
        let _ = self.refresh_tools().await;
        let peer = self.inner.downstream_peer.lock().await.clone();
        if let Some(peer) = peer {
            if let Err(err) = peer.notify_tool_list_changed().await {
                tracing::debug!("Failed to send notifications/tools/list_changed: {err}");
            }
        }
    }

    pub async fn shutdown(&self) {
        tracing::info!(profile_id = %self.inner.profile_id, "Shutting down MCP Gateway");
        self.inner.pool.shutdown_all().await;
    }

    fn record_log(
        &self,
        server_id: &str,
        server_name: &str,
        tool_name: &str,
        status: &str,
        duration_ms: i64,
        error: Option<String>,
    ) {
        let Some(storage) = self.inner.storage.clone() else {
            return;
        };
        let log = McpCallLog {
            id: Uuid::new_v4().to_string(),
            session_id: self.inner.session_id.clone(),
            server_id: server_id.to_string(),
            server_name: server_name.to_string(),
            tool_name: tool_name.to_string(),
            status: status.to_string(),
            duration_ms,
            error,
            created_at: Utc::now(),
        };
        tokio::task::spawn_blocking(move || {
            if let Err(err) = storage.insert_mcp_call_log(&log) {
                tracing::debug!("Failed to record MCP call log: {err:#}");
            }
        });
    }
}

impl ServerHandler for McpGatewayServer {
    fn get_info(&self) -> ServerConfig {
        let mut caps = ServerCapabilities::default();
        // Only advertise tools (with listChanged). Do NOT advertise resources,
        // prompts, sampling, or elicitation until implemented.
        let mut tools_cap = ToolsCapability::default();
        tools_cap.list_changed = Some(true);
        caps.tools = Some(tools_cap);
        let mut cfg = ServerConfig::default();
        cfg.capabilities = caps;
        cfg.server_info = Implementation::new("same-mcp-gateway", env!("CARGO_PKG_VERSION"));
        cfg
    }

    async fn on_initialized(&self, context: NotificationContext<RoleServer>) {
        *self.inner.downstream_peer.lock().await = Some(context.peer);
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let needs_initial = !self.inner.discovered_once.load(Ordering::Acquire)
            && !self.inner.pool.server_entries().is_empty();
        let should_retry_failed = {
            let failed = self.inner.failed_servers.read().await;
            failed
                .values()
                .any(|ts| ts.elapsed() >= FAILED_DISCOVERY_RETRY_BACKOFF)
        };
        let all_tools = if needs_initial || should_retry_failed {
            self.refresh_tools().await
        } else {
            self.inner.cached_tools.read().await.clone()
        };

        let offset: usize = request
            .and_then(|p| p.cursor)
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(0);

        if offset >= all_tools.len() {
            return Ok(ListToolsResult::default());
        }

        let end = (offset + PAGE_SIZE).min(all_tools.len());
        let mut res = ListToolsResult::default();
        res.tools = all_tools[offset..end].to_vec();
        res.next_cursor = if end < all_tools.len() {
            Some(end.to_string())
        } else {
            None
        };
        Ok(res)
    }

    async fn call_tool(
        &self,
        mut request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let exposed_name = request.name.to_string();

        // Ensure routing table is populated even if a client calls a tool before `tools/list`.
        let route = {
            let existing = self
                .inner
                .router
                .read()
                .await
                .resolve(&exposed_name)
                .cloned();
            match existing {
                Some(r) => Some(r),
                None => {
                    let _ = self.refresh_tools().await;
                    self.inner
                        .router
                        .read()
                        .await
                        .resolve(&exposed_name)
                        .cloned()
                }
            }
        };

        let Some(route) = route else {
            return Ok(CallToolResponse::Complete(CallToolResult::error(vec![
                ContentBlock::text(format!("Unknown MCP tool '{exposed_name}'")),
            ])));
        };

        let Some(entry) = self.inner.pool.get_entry(&route.server_id) else {
            return Ok(CallToolResponse::Complete(CallToolResult::error(vec![
                ContentBlock::text(format!(
                    "MCP server '{}' is not available in this profile",
                    route.server_name
                )),
            ])));
        };

        let started = Instant::now();
        match evaluate_tool_permission(&entry.policy, &route.original_name, self.inner.read_only) {
            ToolDecision::Allow => {}
            ToolDecision::Ask => {
                // Phase 1 MVP: Ask without live IPC approval UI falls back safely to deny.
                let msg = format!(
                    "MCP tool '{}::{}' requires explicit approval (currently blocked in non-interactive Gateway)",
                    route.server_name, route.original_name
                );
                self.record_log(
                    &route.server_id,
                    &route.server_name,
                    &route.original_name,
                    "denied",
                    started.elapsed().as_millis() as i64,
                    Some(msg.clone()),
                );
                return Ok(CallToolResponse::Complete(CallToolResult::error(vec![
                    ContentBlock::text(msg),
                ])));
            }
            ToolDecision::Deny(reason) => {
                let msg = format!(
                    "MCP tool '{}::{}' denied: {reason}",
                    route.server_name, route.original_name
                );
                self.record_log(
                    &route.server_id,
                    &route.server_name,
                    &route.original_name,
                    "denied",
                    started.elapsed().as_millis() as i64,
                    Some(msg.clone()),
                );
                return Ok(CallToolResponse::Complete(CallToolResult::error(vec![
                    ContentBlock::text(msg),
                ])));
            }
        }

        // Rewrite exposed tool name back to original upstream tool name.
        request.name = route.original_name.clone().into();

        match self
            .inner
            .pool
            .call_tool(&route.server_id, request, context.ct)
            .await
        {
            Ok(result) => {
                let status = if result.is_error == Some(true) {
                    "error"
                } else {
                    "ok"
                };
                self.record_log(
                    &route.server_id,
                    &route.server_name,
                    &route.original_name,
                    status,
                    started.elapsed().as_millis() as i64,
                    None,
                );
                Ok(CallToolResponse::Complete(result))
            }
            Err(err) => {
                let err_str = format!("{err:#}");
                let status = if err_str.contains("cancelled") {
                    "cancelled"
                } else if err_str.contains("timed out") {
                    "timeout"
                } else {
                    "error"
                };
                self.record_log(
                    &route.server_id,
                    &route.server_name,
                    &route.original_name,
                    status,
                    started.elapsed().as_millis() as i64,
                    Some(err_str.clone()),
                );
                Ok(CallToolResponse::Complete(CallToolResult::error(vec![
                    ContentBlock::text(format!(
                        "MCP server '{}' tool '{}' failed: {err_str}",
                        route.server_name, route.original_name
                    )),
                ])))
            }
        }
    }
}

/// Runs the stdio MCP Gateway for `profile_id`, loading its immutable policy
/// snapshot from the SAME SQLite database.
pub async fn serve_profile_stdio(profile_id: &str, db_path: &Path) -> Result<()> {
    let storage = Arc::new(
        Storage::open(db_path)
            .with_context(|| format!("Failed to open SAME DB at {}", db_path.display()))?,
    );
    let profile = storage
        .get_mcp_profile(profile_id)?
        .ok_or_else(|| anyhow!("MCP profile '{profile_id}' not found"))?;
    let policy: ResolvedMcpPolicy = serde_json::from_str(&profile.policy_json)
        .context("Failed to deserialize MCP profile policy")?;

    let cwd = if profile.workdir.trim().is_empty() {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    } else {
        PathBuf::from(&profile.workdir)
    };

    // Restore the resolved agent target from the profile so `McpExecMode::Auto`
    // upstream stdio servers launch in the agent's WSL distro even when a
    // Windows `same.exe` Gateway is invoked via WSL interop.
    let agent_target = decode_exec_target(policy.agent_target.as_deref());
    let (list_changed_tx, mut list_changed_rx) = mpsc::unbounded_channel();
    let gateway = McpGatewayServer::new(
        profile.id.clone(),
        profile.session_id.clone(),
        policy,
        cwd,
        agent_target,
        Some(storage),
        Some(list_changed_tx),
    );

    let gw_notif = gateway.clone();
    let notif_task = tokio::spawn(async move {
        while let Some(_server_id) = list_changed_rx.recv().await {
            gw_notif.notify_tools_changed().await;
        }
    });

    let running = gateway
        .clone()
        .serve(rmcp::transport::io::stdio())
        .await
        .map_err(|e| anyhow!("Failed to start SAME MCP Gateway over stdio: {e}"))?;

    let _ = running.waiting().await;
    notif_task.abort();
    gateway.shutdown().await;
    Ok(())
}
