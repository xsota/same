//! SAME MCP Gateway server (`same mcp serve --profile <profile-id>`).
//!
//! Acts as an MCP Server over stdio to AI agents (Claude Code, Codex, OpenCode,
//! Antigravity, Custom ACP) while routing tool discovery and execution to
//! external MCP servers via [`UpstreamPool`].

use crate::lifecycle::UpstreamPool;
use crate::native::{
    call_native_tool, NativeMcpPolicy, NativeToolRegistry, NATIVE_SERVER_ID, NATIVE_SERVER_NAME,
};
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
use same_core::{ContextManager, McpCallLog, Storage};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Mutex, RwLock};
use uuid::Uuid;

const PAGE_SIZE: usize = 100;
const FAILED_DISCOVERY_RETRY_BACKOFF: Duration = Duration::from_secs(5);
/// Maximum time `refresh_tools` blocks waiting for slow upstreams before
/// returning already-discovered healthy tools and letting slower servers
/// finish in the background (emitting `notifications/tools/list_changed`).
const DISCOVERY_WAIT_BUDGET: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct McpGatewayServer {
    inner: Arc<GatewayInner>,
}

struct GatewayInner {
    profile_id: String,
    session_id: Option<String>,
    read_only: bool,
    native: NativeMcpPolicy,
    tools: NativeToolRegistry,
    pool: UpstreamPool,
    router: RwLock<ToolRouter>,
    /// Per-server discovered raw tools so background completions merge cleanly
    /// without dropping already-ready servers.
    tools_by_server: RwLock<HashMap<String, (String, Vec<Tool>)>>,
    /// `(catalog_version, exposed_tools)` stored under one lock so paginated
    /// reads always see a consistent tools slice and cursor version.
    cached_tools: RwLock<(u64, Vec<Tool>)>,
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
        Self::with_native_tools(
            profile_id,
            session_id,
            policy,
            cwd,
            agent_target,
            storage,
            list_changed_tx,
            NativeToolRegistry::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_native_tools(
        profile_id: String,
        session_id: Option<String>,
        policy: ResolvedMcpPolicy,
        cwd: PathBuf,
        agent_target: ExecTarget,
        storage: Option<Arc<Storage>>,
        list_changed_tx: Option<mpsc::UnboundedSender<String>>,
        tools: NativeToolRegistry,
    ) -> Self {
        let read_only = policy.read_only;
        let native = policy.native;
        let pool = UpstreamPool::new(policy.servers, cwd, agent_target, list_changed_tx);
        Self {
            inner: Arc::new(GatewayInner {
                profile_id,
                session_id,
                read_only,
                native,
                tools,
                pool,
                router: RwLock::new(ToolRouter::new()),
                tools_by_server: RwLock::new(HashMap::new()),
                cached_tools: RwLock::new((0, Vec::new())),
                discovered_once: AtomicBool::new(false),
                failed_servers: RwLock::new(HashMap::new()),
                storage,
                downstream_peer: Mutex::new(None),
            }),
        }
    }

    async fn rebuild_exposed_tools(inner: &GatewayInner) -> (u64, Vec<Tool>) {
        let mut collected: Vec<(String, String, Vec<Tool>)> = {
            let map = inner.tools_by_server.read().await;
            map.iter()
                .map(|(sid, (sname, tools))| (sid.clone(), sname.clone(), tools.clone()))
                .collect()
        };
        collected.sort_by(|a, b| a.1.cmp(&b.1));

        // Preserve existing `ToolRouter` bindings across refreshes so a missing
        // server can never cause another tool to hijack an already-exposed name.
        let mut router = inner.router.write().await;
        let mut exposed_tools = inner.tools.list_tools(&inner.native, inner.read_only);

        for (server_id, server_name, tools) in collected {
            let Some(entry) = inner.pool.get_entry(&server_id) else {
                continue;
            };
            for mut tool in tools {
                let original_name = tool.name.to_string();
                let decision =
                    evaluate_tool_permission(&entry.policy, &original_name, inner.read_only);
                if matches!(decision, ToolDecision::Deny(_)) {
                    continue;
                }
                let exposed_name = router.register(&server_id, &server_name, &original_name);
                tool.name = exposed_name.into();
                let prefix = format!("[MCP: {server_name}] ");
                tool.description = Some(match tool.description {
                    Some(desc) if !desc.is_empty() => format!("{prefix}{desc}").into(),
                    _ => format!("{prefix}{original_name}").into(),
                });
                exposed_tools.push(tool);
            }
        }
        drop(router);

        let mut cache = inner.cached_tools.write().await;
        cache.0 += 1;
        cache.1 = exposed_tools.clone();
        (cache.0, exposed_tools)
    }

    /// Discovers tools from all active upstream servers in parallel within
    /// [`DISCOVERY_WAIT_BUDGET`]. Slow upstreams finish in the background and
    /// emit `notifications/tools/list_changed` once ready so they never block
    /// healthy servers during downstream client startup.
    pub async fn refresh_tools(&self) -> (u64, Vec<Tool>) {
        let entries: Vec<(String, String)> = self
            .inner
            .pool
            .server_entries()
            .into_iter()
            .map(|e| (e.config.id.clone(), e.config.name.clone()))
            .collect();

        if entries.is_empty() {
            let exposed = Self::rebuild_exposed_tools(&self.inner).await;
            self.inner.discovered_once.store(true, Ordering::Release);
            return exposed;
        }

        let total = entries.len();
        let (tx, mut rx) = mpsc::unbounded_channel();
        for (server_id, server_name) in entries {
            let inner = self.inner.clone();
            let tx = tx.clone();
            tokio::spawn(async move {
                let res = inner.pool.list_tools(&server_id).await;
                let _ = tx.send((server_id, server_name, res));
            });
        }
        drop(tx);

        let deadline = tokio::time::Instant::now() + DISCOVERY_WAIT_BUDGET;
        let mut received = 0usize;
        while received < total {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, rx.recv()).await {
                Ok(Some((sid, sname, Ok(tools)))) => {
                    received += 1;
                    self.inner
                        .tools_by_server
                        .write()
                        .await
                        .insert(sid.clone(), (sname, tools));
                    self.inner.failed_servers.write().await.remove(&sid);
                }
                Ok(Some((sid, sname, Err(err)))) => {
                    received += 1;
                    tracing::warn!(mcp_server = %sname, "Skipping unavailable MCP server: {err:#}");
                    self.inner.tools_by_server.write().await.remove(&sid);
                    self.inner
                        .failed_servers
                        .write()
                        .await
                        .insert(sid, Instant::now());
                }
                Ok(None) | Err(_) => break,
            }
        }

        let exposed_tools = Self::rebuild_exposed_tools(&self.inner).await;
        self.inner.discovered_once.store(true, Ordering::Release);

        // Let any slower upstreams complete asynchronously and notify downstream.
        if received < total {
            let inner = self.inner.clone();
            tokio::spawn(async move {
                while let Some((sid, sname, res)) = rx.recv().await {
                    match res {
                        Ok(tools) => {
                            inner
                                .tools_by_server
                                .write()
                                .await
                                .insert(sid.clone(), (sname, tools));
                            inner.failed_servers.write().await.remove(&sid);
                            let _ = Self::rebuild_exposed_tools(&inner).await;
                            let peer = inner.downstream_peer.lock().await.clone();
                            if let Some(peer) = peer {
                                let _ = peer.notify_tool_list_changed().await;
                            }
                        }
                        Err(err) => {
                            tracing::warn!(mcp_server = %sname, "Background MCP discovery failed: {err:#}");
                            let removed =
                                inner.tools_by_server.write().await.remove(&sid).is_some();
                            inner
                                .failed_servers
                                .write()
                                .await
                                .insert(sid, Instant::now());
                            if removed {
                                let _ = Self::rebuild_exposed_tools(&inner).await;
                                let peer = inner.downstream_peer.lock().await.clone();
                                if let Some(peer) = peer {
                                    let _ = peer.notify_tool_list_changed().await;
                                }
                            }
                        }
                    }
                }
            });
        }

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

    async fn is_extension_live_enabled(&self, extension_id: &'static str) -> bool {
        let Some(storage) = self.inner.storage.clone() else {
            return true;
        };
        match tokio::task::spawn_blocking(move || storage.is_extension_enabled(extension_id)).await
        {
            Ok(Ok(enabled)) => enabled,
            Ok(Err(err)) => {
                tracing::warn!(
                    "Failed to query live '{}' extension state during tools/list; failing closed: {err:#}",
                    extension_id
                );
                false
            }
            Err(join_err) => {
                tracing::warn!(
                    "Worker panicked while querying live '{}' extension state; failing closed: {join_err}",
                    extension_id
                );
                false
            }
        }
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
            error: error.map(|e| ContextManager::sanitize_text(&e)),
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
            && (!self.inner.pool.server_entries().is_empty()
                || self.inner.tools.has_any_tools_with_storage(
                    &self.inner.native,
                    self.inner.read_only,
                    self.inner.storage.as_deref(),
                ));
        let should_retry_failed = {
            let failed = self.inner.failed_servers.read().await;
            failed
                .values()
                .any(|ts| ts.elapsed() >= FAILED_DISCOVERY_RETRY_BACKOFF)
        };
        let (version, mut all_tools) = if needs_initial || should_retry_failed {
            self.refresh_tools().await
        } else {
            self.inner.cached_tools.read().await.clone()
        };

        for id in self.inner.tools.extension_ids() {
            if !self.is_extension_live_enabled(id).await {
                all_tools.retain(|tool| self.inner.tools.extension_for(&tool.name) != Some(id));
            }
        }
        // Append live dynamic tools from enabled sandboxed extensions.
        let dynamic_tools = self
            .inner
            .tools
            .list_dynamic_tools(self.inner.read_only, self.inner.storage.as_deref());
        for tool in dynamic_tools {
            if !all_tools.iter().any(|existing| existing.name == tool.name) {
                all_tools.push(tool);
            }
        }

        let offset: usize = match request.and_then(|p| p.cursor) {
            None => 0,
            Some(cursor) => {
                let Some((ver_str, off_str)) = cursor.split_once(':') else {
                    return Err(McpError::invalid_params("Invalid pagination cursor", None));
                };
                let Ok(cursor_ver) = ver_str.parse::<u64>() else {
                    return Err(McpError::invalid_params("Invalid pagination cursor", None));
                };
                let Ok(off) = off_str.parse::<usize>() else {
                    return Err(McpError::invalid_params("Invalid pagination cursor", None));
                };
                if cursor_ver != version {
                    return Err(McpError::invalid_params(
                        "Tool catalog changed; restart pagination without cursor",
                        None,
                    ));
                }
                off
            }
        };

        if offset >= all_tools.len() {
            return Ok(ListToolsResult::default());
        }

        let end = (offset + PAGE_SIZE).min(all_tools.len());
        let mut res = ListToolsResult::default();
        res.tools = all_tools[offset..end].to_vec();
        res.next_cursor = if end < all_tools.len() {
            Some(format!("{version}:{end}"))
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

        if self
            .inner
            .tools
            .contains_with_storage(&exposed_name, self.inner.storage.as_deref())
        {
            let started = Instant::now();
            let (result, status, err_msg) = call_native_tool(
                &self.inner.tools,
                &exposed_name,
                request.arguments,
                &self.inner.native,
                self.inner.read_only,
                self.inner.storage.clone(),
            )
            .await;
            self.record_log(
                NATIVE_SERVER_ID,
                NATIVE_SERVER_NAME,
                &exposed_name,
                status,
                started.elapsed().as_millis() as i64,
                err_msg,
            );
            return Ok(CallToolResponse::Complete(result));
        }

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
pub async fn serve_profile_stdio(
    profile_id: &str,
    storage: Arc<Storage>,
    tools: NativeToolRegistry,
) -> Result<()> {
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
    let gateway = McpGatewayServer::with_native_tools(
        profile.id.clone(),
        profile.session_id.clone(),
        policy,
        cwd,
        agent_target,
        Some(storage),
        Some(list_changed_tx),
        tools,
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
