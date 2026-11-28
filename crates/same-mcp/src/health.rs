//! Connection testing and health inspection for individual MCP servers.

use crate::router::format_namespaced_tool;
use crate::transport::connect_upstream;
use same_acp::exec::ExecTarget;
use same_core::{McpServerConfig, McpToolInfo};
use serde_json::Value;
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct McpHealthCheckResult {
    pub server_id: String,
    pub ok: bool,
    pub latency_ms: u64,
    pub tools: Vec<McpToolInfo>,
    pub error: Option<String>,
}

/// Tests connectivity to a single MCP server: connects, runs MCP `initialize`,
/// fetches `tools/list`, and cleanly disconnects.
pub async fn test_server_connection(
    server: &McpServerConfig,
    cwd: &Path,
    agent_target: &ExecTarget,
) -> McpHealthCheckResult {
    let started = Instant::now();
    if let Err(err) = server.validate() {
        return McpHealthCheckResult {
            server_id: server.id.clone(),
            ok: false,
            latency_ms: started.elapsed().as_millis() as u64,
            tools: Vec::new(),
            error: Some(format!("{err:#}")),
        };
    }

    let svc = match connect_upstream(server, cwd, agent_target, None).await {
        Ok(s) => s,
        Err(err) => {
            return McpHealthCheckResult {
                server_id: server.id.clone(),
                ok: false,
                latency_ms: started.elapsed().as_millis() as u64,
                tools: Vec::new(),
                error: Some(format!("{err:#}")),
            };
        }
    };

    let timeout = Duration::from_secs(server.timeout_secs.max(1));
    let tools_res = tokio::time::timeout(timeout, svc.peer().list_all_tools()).await;
    let _ = tokio::time::timeout(Duration::from_secs(3), svc.cancel()).await;

    match tools_res {
        Ok(Ok(raw_tools)) => {
            let tools = raw_tools
                .into_iter()
                .map(|t| {
                    let original_name = t.name.to_string();
                    let exposed_name = format_namespaced_tool(&server.name, &original_name);
                    let read_only_hint = t.annotations.as_ref().and_then(|a| a.read_only_hint);
                    let input_schema = Value::Object(t.input_schema.as_ref().clone());
                    McpToolInfo {
                        server_id: server.id.clone(),
                        server_name: server.name.clone(),
                        original_name,
                        exposed_name,
                        description: t.description.map(|d| d.to_string()).unwrap_or_default(),
                        input_schema,
                        read_only_hint,
                    }
                })
                .collect();
            McpHealthCheckResult {
                server_id: server.id.clone(),
                ok: true,
                latency_ms: started.elapsed().as_millis() as u64,
                tools,
                error: None,
            }
        }
        Ok(Err(err)) => McpHealthCheckResult {
            server_id: server.id.clone(),
            ok: false,
            latency_ms: started.elapsed().as_millis() as u64,
            tools: Vec::new(),
            error: Some(format!("tools/list failed: {err}")),
        },
        Err(_) => McpHealthCheckResult {
            server_id: server.id.clone(),
            ok: false,
            latency_ms: started.elapsed().as_millis() as u64,
            tools: Vec::new(),
            error: Some(format!(
                "tools/list timed out after {}s",
                server.timeout_secs
            )),
        },
    }
}
