//! Upstream MCP client transports (stdio via Host/WSL and Streamable HTTP)
//! powered by the official Rust MCP SDK (`rmcp`).

use crate::credentials;
use anyhow::{anyhow, Context, Result};
use http::{HeaderName, HeaderValue};
use rmcp::model::{ClientCapabilities, ClientConfig, Implementation};
use rmcp::service::{NotificationContext, RoleClient, RunningService, ServiceExt};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::ClientHandler;
use same_acp::exec::{build_command, ExecPreference, ExecTarget};
use same_core::{McpAuthType, McpExecMode, McpServerConfig, McpTransportKind};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;

/// Client handler for an upstream MCP server connection.
#[derive(Clone)]
pub struct UpstreamClientHandler {
    pub server_id: String,
    pub list_changed_tx: Option<mpsc::UnboundedSender<String>>,
}

impl ClientHandler for UpstreamClientHandler {
    fn get_info(&self) -> ClientConfig {
        let mut info = ClientConfig::default();
        info.capabilities = ClientCapabilities::default();
        info.client_info = Implementation::new("same-mcp-gateway", env!("CARGO_PKG_VERSION"));
        info
    }

    async fn on_tool_list_changed(&self, _context: NotificationContext<RoleClient>) {
        if let Some(tx) = &self.list_changed_tx {
            let _ = tx.send(self.server_id.clone());
        }
    }
}

pub type UpstreamService = RunningService<RoleClient, UpstreamClientHandler>;

/// Resolves the [`ExecTarget`] for a stdio MCP server given its `McpExecMode`
/// and the agent's current [`ExecTarget`].
pub async fn resolve_server_target(
    exec_mode: &McpExecMode,
    agent_target: &ExecTarget,
    cwd: &Path,
) -> Result<ExecTarget> {
    if !cfg!(windows) {
        return Ok(ExecTarget::Host);
    }
    match exec_mode {
        McpExecMode::Auto => Ok(agent_target.clone()),
        McpExecMode::Host => Ok(ExecTarget::Host),
        McpExecMode::Wsl(Some(distro)) if !distro.trim().is_empty() => Ok(ExecTarget::Wsl {
            distro: distro.trim().to_string(),
        }),
        McpExecMode::Wsl(_) => {
            match same_acp::exec::resolve_target(ExecPreference::Wsl, cwd).await {
                wsl @ ExecTarget::Wsl { .. } => Ok(wsl),
                ExecTarget::Host => Err(anyhow!(
                    "WSL execution was explicitly requested, but no default WSL distribution is available"
                )),
            }
        }
    }
}

/// Connects to an upstream MCP server (stdio or Streamable HTTP) with timeout.
pub async fn connect_upstream(
    server: &McpServerConfig,
    cwd: &Path,
    agent_target: &ExecTarget,
    list_changed_tx: Option<mpsc::UnboundedSender<String>>,
) -> Result<UpstreamService> {
    let timeout = Duration::from_secs(server.timeout_secs.max(1));
    let handler = UpstreamClientHandler {
        server_id: server.id.clone(),
        list_changed_tx,
    };

    let fut = async move {
        let secret_bundle = match server.credential_ref.as_deref() {
            Some(key) => {
                let key_owned = key.to_string();
                match tokio::task::spawn_blocking(move || {
                    credentials::load_secret_bundle(&key_owned)
                })
                .await
                {
                    Ok(Ok(s)) => s,
                    Ok(Err(err)) => {
                        tracing::warn!(server = %server.name, "Failed to read credential from keyring: {err:#}");
                        None
                    }
                    Err(err) => {
                        tracing::warn!(server = %server.name, "Keyring lookup task failed: {err}");
                        None
                    }
                }
            }
            None => None,
        };

        match server.transport {
            McpTransportKind::Stdio => {
                let target = resolve_server_target(&server.exec_mode, agent_target, cwd).await?;
                let mut env: BTreeMap<String, String> = server.env.clone();
                if let Some(bundle) = secret_bundle.as_ref() {
                    if let (
                        McpAuthType::Env | McpAuthType::ApiKey | McpAuthType::BearerToken,
                        Some(sec),
                    ) = (server.auth_type, bundle.primary.as_deref())
                    {
                        if let Some(var_name) = server
                            .auth_header
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                        {
                            env.insert(var_name.trim().to_string(), sec.to_string());
                        }
                    }
                    for (k, v) in &bundle.env {
                        env.insert(k.clone(), v.clone());
                    }
                }
                let cmd = build_command(&target, &server.command, &server.args, cwd, &env).await;
                let (transport, stderr) = TokioChildProcess::builder(cmd)
                    .stderr(Stdio::piped())
                    .spawn()
                    .with_context(|| {
                        format!(
                            "Failed to spawn stdio MCP server '{}' ({})",
                            server.name, server.command
                        )
                    })?;

                if let Some(stderr) = stderr {
                    let srv_name = server.name.clone();
                    tokio::spawn(async move {
                        let mut lines = BufReader::new(stderr).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            tracing::debug!(mcp_server = %srv_name, "stderr: {line}");
                        }
                    });
                }

                handler
                    .serve(transport)
                    .await
                    .map_err(|e| anyhow!("MCP stdio handshake failed for '{}': {e}", server.name))
            }
            McpTransportKind::StreamableHttp => {
                let mut cfg = StreamableHttpClientTransportConfig::with_uri(server.url.as_str());
                let mut custom_headers: HashMap<HeaderName, HeaderValue> = HashMap::new();

                for (k, v) in &server.headers {
                    if let (Ok(name), Ok(val)) = (
                        HeaderName::from_bytes(k.trim().as_bytes()),
                        HeaderValue::from_str(v),
                    ) {
                        custom_headers.insert(name, val);
                    }
                }

                if let Some(bundle) = secret_bundle.as_ref() {
                    if let Some(sec) = bundle.primary.as_deref().filter(|s| !s.is_empty()) {
                        match server.auth_type {
                            McpAuthType::BearerToken => {
                                let token = sec
                                    .strip_prefix("Bearer ")
                                    .or_else(|| sec.strip_prefix("bearer "))
                                    .unwrap_or(sec);
                                cfg = cfg.auth_header(token.to_string());
                            }
                            McpAuthType::ApiKey => {
                                let hdr = server
                                    .auth_header
                                    .as_deref()
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or("X-API-Key");
                                if let (Ok(name), Ok(val)) = (
                                    HeaderName::from_bytes(hdr.trim().as_bytes()),
                                    HeaderValue::from_str(sec),
                                ) {
                                    custom_headers.insert(name, val);
                                }
                            }
                            McpAuthType::CustomHeaders => {
                                if let Some(hdr) = server
                                    .auth_header
                                    .as_deref()
                                    .filter(|s| !s.trim().is_empty())
                                {
                                    if let (Ok(name), Ok(val)) = (
                                        HeaderName::from_bytes(hdr.trim().as_bytes()),
                                        HeaderValue::from_str(sec),
                                    ) {
                                        custom_headers.insert(name, val);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }

                    // Apply all additional secret headers (e.g. `CF-Access-Client-Secret`,
                    // `X-API-Key`, etc.) alongside Bearer or other primary auth.
                    for (k, v) in &bundle.headers {
                        if let (Ok(name), Ok(val)) = (
                            HeaderName::from_bytes(k.trim().as_bytes()),
                            HeaderValue::from_str(v),
                        ) {
                            custom_headers.insert(name, val);
                        }
                    }
                }

                if !custom_headers.is_empty() {
                    cfg = cfg.custom_headers(custom_headers);
                }

                let transport = StreamableHttpClientTransport::from_config(cfg);
                handler
                    .serve(transport)
                    .await
                    .map_err(|e| anyhow!("MCP HTTP handshake failed for '{}': {e}", server.name))
            }
        }
    };

    tokio::time::timeout(timeout, fut).await.map_err(|_| {
        anyhow!(
            "Timed out connecting to MCP server '{}' ({}s)",
            server.name,
            server.timeout_secs
        )
    })?
}
