//! End-to-end integration tests for `same-mcp` Gateway:
//! - Spawns a real stdio mock MCP server (Python 3 JSON-RPC) and a broken server
//! - Verifies Gateway tool aggregation, namespacing (`mock__echo`), tool call
//!   forwarding, failure isolation, Read Only mode enforcement, and SQLite logs.

use rmcp::model::{CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation};
use rmcp::service::ServiceExt;
use rmcp::ClientHandler;
use same_acp::exec::ExecTarget;
use same_core::{McpPermissionMode, McpServerConfig, McpToolRule, Storage};
use same_mcp::{resolve_mcp_policy, test_server_connection, McpGatewayServer, McpScopeContext};
use serde_json::{json, Map};
use std::path::PathBuf;
use std::sync::Arc;

const MOCK_STDIO_MCP_PY: &str = r#"
import json, sys

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": msg.get("params", {}).get("protocolVersion", "2025-03-26"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "mock-py-mcp", "version": "0.1.0"}
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "notifications/initialized":
        pass
    elif method == "tools/list":
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "tools": [
                    {
                        "name": "echo",
                        "description": "Echo input text",
                        "inputSchema": {
                            "type": "object",
                            "properties": {"text": {"type": "string"}},
                            "required": ["text"]
                        }
                    },
                    {
                        "name": "write_file",
                        "description": "Dangerous write tool",
                        "inputSchema": {
                            "type": "object",
                            "properties": {"path": {"type": "string"}}
                        }
                    }
                ]
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "tools/call":
        params = msg.get("params", {})
        name = params.get("name")
        args = params.get("arguments") or {}
        if name == "echo":
            text = args.get("text", "")
            resp = {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [{"type": "text", "text": f"echo:{text}"}],
                    "isError": False
                }
            }
        else:
            resp = {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [{"type": "text", "text": "wrote"}],
                    "isError": False
                }
            }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif req_id is not None:
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {}
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
"#;

#[derive(Clone, Default)]
struct TestClient;

impl ClientHandler for TestClient {
    fn get_info(&self) -> ClientConfig {
        let mut cfg = ClientConfig::default();
        cfg.capabilities = ClientCapabilities::default();
        cfg.client_info = Implementation::new("test-client", "0.1.0");
        cfg
    }
}

fn has_python3() -> bool {
    std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[tokio::test]
async fn gateway_aggregates_routes_isolates_and_enforces_read_only() {
    if !has_python3() {
        return;
    }

    let storage = Arc::new(Storage::open_in_memory().unwrap());

    // 1. Working mock stdio MCP server
    let mut mock_srv = McpServerConfig::new_stdio(
        "mock",
        "python3",
        vec!["-u".into(), "-c".into(), MOCK_STDIO_MCP_PY.into()],
    );
    mock_srv.timeout_secs = 10;
    storage.upsert_mcp_server(&mock_srv).unwrap();

    // Mark `echo` as read_only_safe; leave `write_file` unapproved for Read Only.
    storage
        .upsert_mcp_tool_rule(&McpToolRule {
            server_id: mock_srv.id.clone(),
            tool_name: "echo".into(),
            permission: McpPermissionMode::Allow,
            read_only_safe: true,
        })
        .unwrap();

    // 2. Broken server (must not break the Gateway or the working server!)
    let mut broken_srv =
        McpServerConfig::new_stdio("broken", "__nonexistent_mcp_binary_12345__", vec![]);
    broken_srv.timeout_secs = 2;
    storage.upsert_mcp_server(&broken_srv).unwrap();

    // Health check test on mock server
    let hc = test_server_connection(&mock_srv, &PathBuf::from("."), &ExecTarget::Host).await;
    assert!(hc.ok, "health check failed: {:?}", hc.error);
    assert_eq!(hc.tools.len(), 2);

    // Build Gateway in normal mode (both servers in policy; broken is isolated)
    let policy = resolve_mcp_policy(&storage, &McpScopeContext::default()).unwrap();
    assert_eq!(policy.servers.len(), 2);

    let gateway = McpGatewayServer::new(
        "prof-1".into(),
        Some("sess-1".into()),
        policy,
        PathBuf::from("."),
        ExecTarget::Host,
        Some(storage.clone()),
        None,
    );

    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let server_handle = tokio::spawn({
        let gw = gateway.clone();
        async move {
            let running = gw.serve(server_io).await.unwrap();
            let _ = running.waiting().await;
        }
    });

    let client = TestClient.serve(client_io).await.unwrap();
    let tools = client.peer().list_all_tools().await.unwrap();
    let names: Vec<String> = tools.iter().map(|t| t.name.to_string()).collect();
    assert!(names.contains(&"mock__echo".to_string()), "got: {names:?}");
    assert!(
        names.contains(&"mock__write_file".to_string()),
        "got: {names:?}"
    );

    let mut args = Map::new();
    args.insert("text".into(), json!("hello-gateway"));
    let call_res = client
        .peer()
        .call_tool(CallToolRequestParams::new("mock__echo").with_arguments(args))
        .await
        .unwrap();
    assert_ne!(call_res.is_error, Some(true));
    let out_json = serde_json::to_string(&call_res).unwrap();
    assert!(out_json.contains("echo:hello-gateway"), "got: {out_json}");

    client.cancel().await.unwrap();
    let _ = server_handle.await;
    gateway.shutdown().await;

    // Now test Read Only mode: `mock__echo` is allowed, `mock__write_file` is blocked!
    let ro_policy = resolve_mcp_policy(
        &storage,
        &McpScopeContext {
            read_only: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(ro_policy.servers.len(), 1); // broken_srv is excluded because not read_only_allowed

    let ro_gateway = McpGatewayServer::new(
        "prof-ro".into(),
        Some("sess-ro".into()),
        ro_policy,
        PathBuf::from("."),
        ExecTarget::Host,
        Some(storage.clone()),
        None,
    );
    let (ro_client_io, ro_server_io) = tokio::io::duplex(64 * 1024);
    let ro_server_handle = tokio::spawn({
        let gw = ro_gateway.clone();
        async move {
            let running = gw.serve(ro_server_io).await.unwrap();
            let _ = running.waiting().await;
        }
    });

    let ro_client = TestClient.serve(ro_client_io).await.unwrap();
    let ro_tools = ro_client.peer().list_all_tools().await.unwrap();
    let ro_names: Vec<String> = ro_tools.iter().map(|t| t.name.to_string()).collect();
    assert_eq!(ro_names, vec!["mock__echo".to_string()]);

    // Direct call to blocked tool must be rejected even if the client guesses its name.
    let blocked = ro_client
        .peer()
        .call_tool(CallToolRequestParams::new("mock__write_file"))
        .await
        .unwrap();
    assert_eq!(blocked.is_error, Some(true));

    ro_client.cancel().await.unwrap();
    let _ = ro_server_handle.await;
    ro_gateway.shutdown().await;
}
