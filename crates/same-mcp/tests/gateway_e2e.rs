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

#[tokio::test]
async fn native_mcp_memory_tools_enforce_scope_redaction_and_read_only() {
    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let ws = storage.ensure_default_workspace().unwrap();
    let p1 = storage
        .ensure_project_for_path(&ws.id, &PathBuf::from("/tmp/native-mcp-p1"))
        .unwrap();
    let p2 = storage
        .ensure_project_for_path(&ws.id, &PathBuf::from("/tmp/native-mcp-p2"))
        .unwrap();

    let m1 = same_core::MemoryItem::new_user_active(
        same_core::MemoryScope::Project,
        Some(p1.id.clone()),
        same_core::MemoryCategory::Decision,
        "Gateway architecture".into(),
        "Use rmcp with secret token sk-1234567890abcdef1234567890abcdef redacted.".into(),
        vec!["mcp".into()],
        None,
        true,
    );
    let m2 = same_core::MemoryItem::new_user_active(
        same_core::MemoryScope::Project,
        Some(p2.id.clone()),
        same_core::MemoryCategory::Decision,
        "Project 2 secret".into(),
        "Belongs strictly to project 2.".into(),
        vec![],
        None,
        true,
    );
    let personal = same_core::MemoryItem::new_user_active(
        same_core::MemoryScope::Personal,
        None,
        same_core::MemoryCategory::Preference,
        "Personal note".into(),
        "Private personal preference.".into(),
        vec![],
        None,
        true,
    );
    storage.insert_memory(&m1).unwrap();
    storage.insert_memory(&m2).unwrap();
    storage.insert_memory(&personal).unwrap();

    // 0 external servers, Native MCP enabled for Project 1, personal read disabled.
    let policy = resolve_mcp_policy(
        &storage,
        &McpScopeContext {
            project_id: Some(p1.id.clone()),
            session_id: Some("sess-native-1".into()),
            read_only: false,
            native_mcp_enabled: true,
            allow_personal_memory_read: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(policy.servers.is_empty());
    assert!(policy.native.has_any_tools(false));

    let gateway = McpGatewayServer::new(
        "prof-native".into(),
        Some("sess-native-1".into()),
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
    for expected in [
        "memory_list",
        "memory_search",
        "memory_get",
        "memory_propose",
        "memory_update_propose",
    ] {
        assert!(
            names.contains(&expected.to_string()),
            "missing {expected} in {names:?}"
        );
    }

    // memory_get returns m1 with secret redacted and trust_notice.
    let mut get_args = Map::new();
    get_args.insert("memory_id".into(), json!(m1.id));
    let get_res = client
        .peer()
        .call_tool(CallToolRequestParams::new("memory_get").with_arguments(get_args))
        .await
        .unwrap();
    assert_ne!(get_res.is_error, Some(true));
    let get_text = serde_json::to_string(&get_res).unwrap();
    assert!(get_text.contains("Gateway architecture"));
    assert!(!get_text.contains("sk-1234567890abcdef1234567890abcdef"));
    assert!(get_text.contains("trust_notice"));

    // Cross-project memory_get is denied!
    let mut foreign_args = Map::new();
    foreign_args.insert("memory_id".into(), json!(m2.id));
    let foreign_res = client
        .peer()
        .call_tool(CallToolRequestParams::new("memory_get").with_arguments(foreign_args))
        .await
        .unwrap();
    assert_eq!(foreign_res.is_error, Some(true));

    // Personal memory is NOT returned even when caller asks for include_personal=true.
    let mut search_args = Map::new();
    search_args.insert("query".into(), json!("personal"));
    search_args.insert("include_personal".into(), json!(true));
    let search_res = client
        .peer()
        .call_tool(CallToolRequestParams::new("memory_search").with_arguments(search_args))
        .await
        .unwrap();
    let search_text = serde_json::to_string(&search_res).unwrap();
    assert!(!search_text.contains("Private personal preference"));

    // memory_propose queues a pending AI proposal (not active).
    let mut prop_args = Map::new();
    prop_args.insert("title".into(), json!("Proposed lesson"));
    prop_args.insert("content".into(), json!("Always validate revisions."));
    prop_args.insert("category".into(), json!("lesson"));
    let prop_res = client
        .peer()
        .call_tool(CallToolRequestParams::new("memory_propose").with_arguments(prop_args))
        .await
        .unwrap();
    assert_ne!(prop_res.is_error, Some(true));
    assert_eq!(
        storage
            .count_pending_memory_proposals(Some(&p1.id))
            .unwrap(),
        1
    );

    // memory_get MUST reject pending proposals (not active/approved yet).
    let pending_list = storage
        .list_memories(
            same_core::MemoryScope::Project,
            Some(&p1.id),
            Some(same_core::MemoryStatus::Proposed),
            None,
            false,
            10,
        )
        .unwrap();
    let mut get_prop_args = Map::new();
    get_prop_args.insert("memory_id".into(), json!(pending_list[0].id));
    let get_prop_res = client
        .peer()
        .call_tool(CallToolRequestParams::new("memory_get").with_arguments(get_prop_args))
        .await
        .unwrap();
    assert_eq!(get_prop_res.is_error, Some(true));

    // memory_search MUST NOT match raw redacted secret tokens.
    let mut secret_search = Map::new();
    secret_search.insert("query".into(), json!("sk-1234567890abcdef1234567890abcdef"));
    let secret_search_res = client
        .peer()
        .call_tool(CallToolRequestParams::new("memory_search").with_arguments(secret_search))
        .await
        .unwrap();
    let secret_search_text = serde_json::to_string(&secret_search_res).unwrap();
    assert!(!secret_search_text.contains("Gateway architecture"));

    // memory_update_propose rejects stale expected_revision.
    let mut stale_upd = Map::new();
    stale_upd.insert("target_memory_id".into(), json!(m1.id));
    stale_upd.insert("expected_revision".into(), json!(99));
    stale_upd.insert("title".into(), json!("Updated"));
    stale_upd.insert("content".into(), json!("Updated body"));
    let stale_res = client
        .peer()
        .call_tool(CallToolRequestParams::new("memory_update_propose").with_arguments(stale_upd))
        .await
        .unwrap();
    assert_eq!(stale_res.is_error, Some(true));

    client.cancel().await.unwrap();
    let _ = server_handle.await;
    gateway.shutdown().await;

    // Read Only mode: read tools remain exposed, write/propose tools are hidden and denied.
    let ro_policy = resolve_mcp_policy(
        &storage,
        &McpScopeContext {
            project_id: Some(p1.id.clone()),
            session_id: Some("sess-native-ro".into()),
            read_only: true,
            native_mcp_enabled: true,
            allow_personal_memory_read: false,
            ..Default::default()
        },
    )
    .unwrap();
    let ro_gw = McpGatewayServer::new(
        "prof-native-ro".into(),
        Some("sess-native-ro".into()),
        ro_policy,
        PathBuf::from("."),
        ExecTarget::Host,
        Some(storage.clone()),
        None,
    );
    let (ro_c_io, ro_s_io) = tokio::io::duplex(64 * 1024);
    let ro_handle = tokio::spawn({
        let gw = ro_gw.clone();
        async move {
            let running = gw.serve(ro_s_io).await.unwrap();
            let _ = running.waiting().await;
        }
    });
    let ro_client = TestClient.serve(ro_c_io).await.unwrap();
    let ro_names: Vec<String> = ro_client
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(ro_names.contains(&"memory_search".to_string()));
    assert!(!ro_names.contains(&"memory_propose".to_string()));

    let mut blocked_prop = Map::new();
    blocked_prop.insert("title".into(), json!("Blocked"));
    blocked_prop.insert("content".into(), json!("Should fail in RO"));
    let blocked_res = ro_client
        .peer()
        .call_tool(CallToolRequestParams::new("memory_propose").with_arguments(blocked_prop))
        .await
        .unwrap();
    assert_eq!(blocked_res.is_error, Some(true));

    ro_client.cancel().await.unwrap();
    let _ = ro_handle.await;
    ro_gw.shutdown().await;
}

#[tokio::test]
async fn party_leader_native_quest_tools_e2e_security_and_sync() {
    let db_path = std::env::temp_dir().join(format!(
        "same_quest_gateway_e2e_{}.db",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let gw_storage = Arc::new(Storage::open(&db_path).unwrap());
    // Separate connection simulating the SAME UI process reading SQLite WAL updates
    let ui_storage = Storage::open(&db_path).unwrap();

    let ws = gw_storage.create_workspace("WS").unwrap();
    let proj = gw_storage
        .create_project(&ws.id, "Proj", "/tmp/proj", "")
        .unwrap();
    let leader1 = gw_storage
        .create_session(&proj.id, None, "Leader 1", "claude", None)
        .unwrap();
    let leader2 = gw_storage
        .create_session(&proj.id, None, "Leader 2", "codex", None)
        .unwrap();
    let quest = gw_storage
        .create_quest_clarifying(&proj.id, "Quest E2E", "Build quest tools", "")
        .unwrap();
    gw_storage
        .set_quest_leader_session(&quest.id, &proj.id, &leader1.id)
        .unwrap();

    // 1. StandardSession must NOT see or execute quest_* tools
    let std_policy = resolve_mcp_policy(
        &gw_storage,
        &McpScopeContext {
            workspace_id: Some(ws.id.clone()),
            project_id: Some(proj.id.clone()),
            quest_id: Some(quest.id.clone()),
            session_id: Some(leader1.id.clone()),
            read_only: false,
            native_mcp_enabled: true,
            native_role: same_mcp::NativeMcpRole::StandardSession,
            disable_project_memory: false,
            allow_personal_memory_read: false,
            ..Default::default()
        },
    )
    .unwrap();
    let std_gw = McpGatewayServer::new(
        "prof-quest-std".into(),
        Some(leader1.id.clone()),
        std_policy,
        PathBuf::from("."),
        ExecTarget::Host,
        Some(gw_storage.clone()),
        None,
    );
    let (std_c, std_s) = tokio::io::duplex(64 * 1024);
    let std_h = tokio::spawn({
        let gw = std_gw.clone();
        async move {
            let r = gw.serve(std_s).await.unwrap();
            let _ = r.waiting().await;
        }
    });
    let std_client = TestClient.serve(std_c).await.unwrap();
    let std_names: Vec<String> = std_client
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(!std_names.contains(&"quest_get".to_string()));
    assert!(!std_names.contains(&"quest_propose_plan".to_string()));
    let denied_std = std_client
        .peer()
        .call_tool(CallToolRequestParams::new("quest_get"))
        .await
        .unwrap();
    assert_eq!(denied_std.is_error, Some(true));
    std_client.cancel().await.unwrap();
    let _ = std_h.await;
    std_gw.shutdown().await;

    // 2. PartyLeader (read_only = false) updates objective, asks question, proposes plan
    let leader_policy = resolve_mcp_policy(
        &gw_storage,
        &McpScopeContext {
            workspace_id: Some(ws.id.clone()),
            project_id: Some(proj.id.clone()),
            quest_id: Some(quest.id.clone()),
            session_id: Some(leader1.id.clone()),
            read_only: false,
            native_mcp_enabled: true,
            native_role: same_mcp::NativeMcpRole::PartyLeader,
            disable_project_memory: true, // quest tools must still work when project memory is OFF
            allow_personal_memory_read: false,
            ..Default::default()
        },
    )
    .unwrap();
    let leader_gw = McpGatewayServer::new(
        "prof-quest-leader".into(),
        Some(leader1.id.clone()),
        leader_policy,
        PathBuf::from("."),
        ExecTarget::Host,
        Some(gw_storage.clone()),
        None,
    );
    let (lc, ls) = tokio::io::duplex(64 * 1024);
    let lh = tokio::spawn({
        let gw = leader_gw.clone();
        async move {
            let r = gw.serve(ls).await.unwrap();
            let _ = r.waiting().await;
        }
    });
    let leader_client = TestClient.serve(lc).await.unwrap();
    let leader_names: Vec<String> = leader_client
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(leader_names.contains(&"quest_get".to_string()));
    assert!(leader_names.contains(&"quest_update_objective".to_string()));
    assert!(leader_names.contains(&"quest_propose_plan".to_string()));
    assert!(leader_names.contains(&"quest_request_input".to_string()));

    // quest_update_objective
    let mut upd_args = Map::new();
    upd_args.insert("goal".into(), json!("Clarified E2E goal"));
    upd_args.insert("success_criteria".into(), json!(["E2E passes"]));
    upd_args.insert("constraints".into(), json!(["No auto-execution"]));
    upd_args.insert(
        "context_sources".into(),
        json!(["crates/same-mcp/src/native.rs"]),
    );
    let upd_res = leader_client
        .peer()
        .call_tool(CallToolRequestParams::new("quest_update_objective").with_arguments(upd_args))
        .await
        .unwrap();
    assert_ne!(upd_res.is_error, Some(true));

    // quest_request_input
    let mut q_args = Map::new();
    q_args.insert("question".into(), json!("Proceed with SQLite WAL?"));
    q_args.insert("options".into(), json!(["Yes", "No"]));
    let q_res = leader_client
        .peer()
        .call_tool(CallToolRequestParams::new("quest_request_input").with_arguments(q_args))
        .await
        .unwrap();
    assert_ne!(q_res.is_error, Some(true));

    // quest_propose_plan
    let mut plan_args = Map::new();
    plan_args.insert("summary".into(), json!("Two-dev parallel plan"));
    plan_args.insert(
        "party_members".into(),
        json!([
            { "id": "dev-1", "name": "Dev A", "role": "developer", "description": "Core" },
            { "id": "dev-2", "name": "Dev B", "role": "developer", "description": "UI" }
        ]),
    );
    plan_args.insert(
        "tasks".into(),
        json!([
            { "id": "t1", "title": "Core work", "assigned_member_id": "dev-1", "depends_on": [], "can_run_parallel": true },
            { "id": "t2", "title": "UI work", "assigned_member_id": "dev-2", "depends_on": ["t1"], "can_run_parallel": false }
        ]),
    );
    let plan_res = leader_client
        .peer()
        .call_tool(CallToolRequestParams::new("quest_propose_plan").with_arguments(plan_args))
        .await
        .unwrap();
    assert_ne!(plan_res.is_error, Some(true));

    // Verify cross-connection UI read consistency immediately reflects MCP updates
    let ui_quest = ui_storage
        .get_quest_scoped(&quest.id, &proj.id)
        .unwrap()
        .unwrap();
    assert_eq!(ui_quest.goal, "Clarified E2E goal");
    assert_eq!(ui_quest.status, same_core::QuestStatus::AwaitingApproval);
    let ui_plan = ui_storage
        .get_latest_quest_plan(&quest.id, &proj.id)
        .unwrap()
        .unwrap();
    assert_eq!(ui_plan.revision, 1);
    assert_eq!(ui_plan.party_members.len(), 2);
    let ui_questions = ui_storage
        .list_quest_questions(&quest.id, &proj.id)
        .unwrap();
    assert_eq!(ui_questions.len(), 1);
    assert_eq!(ui_questions[0].question, "Proceed with SQLite WAL?");

    // 3. Handover to leader2 -> old leader1's live Gateway must be rejected on reads AND mutations
    ui_storage
        .set_quest_leader_session(&quest.id, &proj.id, &leader2.id)
        .unwrap();

    let stale_get_res = leader_client
        .peer()
        .call_tool(CallToolRequestParams::new("quest_get"))
        .await
        .unwrap();
    assert_eq!(stale_get_res.is_error, Some(true));

    let mut hijack_args = Map::new();
    hijack_args.insert("goal".into(), json!("Hijacked by old leader"));
    let hijack_res = leader_client
        .peer()
        .call_tool(CallToolRequestParams::new("quest_update_objective").with_arguments(hijack_args))
        .await
        .unwrap();
    assert_eq!(hijack_res.is_error, Some(true));

    let mut hijack_q = Map::new();
    hijack_q.insert("question".into(), json!("Old leader question?"));
    let hijack_q_res = leader_client
        .peer()
        .call_tool(CallToolRequestParams::new("quest_request_input").with_arguments(hijack_q))
        .await
        .unwrap();
    assert_eq!(hijack_q_res.is_error, Some(true));

    leader_client.cancel().await.unwrap();
    let _ = lh.await;
    leader_gw.shutdown().await;

    // 4. Read Only mode PartyLeader: quest_get allowed, mutating quest_* tools denied
    let ro_policy = resolve_mcp_policy(
        &gw_storage,
        &McpScopeContext {
            workspace_id: Some(ws.id.clone()),
            project_id: Some(proj.id.clone()),
            quest_id: Some(quest.id.clone()),
            session_id: Some(leader2.id.clone()),
            read_only: true,
            native_mcp_enabled: true,
            native_role: same_mcp::NativeMcpRole::PartyLeader,
            disable_project_memory: true,
            allow_personal_memory_read: false,
            ..Default::default()
        },
    )
    .unwrap();
    let ro_gw = McpGatewayServer::new(
        "prof-quest-ro".into(),
        Some(leader2.id.clone()),
        ro_policy,
        PathBuf::from("."),
        ExecTarget::Host,
        Some(gw_storage.clone()),
        None,
    );
    let (roc, ros) = tokio::io::duplex(64 * 1024);
    let roh = tokio::spawn({
        let gw = ro_gw.clone();
        async move {
            let r = gw.serve(ros).await.unwrap();
            let _ = r.waiting().await;
        }
    });
    let ro_client = TestClient.serve(roc).await.unwrap();
    let ro_names: Vec<String> = ro_client
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(ro_names.contains(&"quest_get".to_string()));
    assert!(!ro_names.contains(&"quest_update_objective".to_string()));
    assert!(!ro_names.contains(&"quest_propose_plan".to_string()));
    assert!(!ro_names.contains(&"quest_request_input".to_string()));

    let ro_get = ro_client
        .peer()
        .call_tool(CallToolRequestParams::new("quest_get"))
        .await
        .unwrap();
    assert_ne!(ro_get.is_error, Some(true));

    let mut ro_upd = Map::new();
    ro_upd.insert("goal".into(), json!("Blocked in RO"));
    let ro_upd_res = ro_client
        .peer()
        .call_tool(CallToolRequestParams::new("quest_update_objective").with_arguments(ro_upd))
        .await
        .unwrap();
    assert_eq!(ro_upd_res.is_error, Some(true));

    ro_client.cancel().await.unwrap();
    let _ = roh.await;
    ro_gw.shutdown().await;

    // 5. Pre-approval planning gate: read_only = true locks down external/memory writes,
    //    while allow_quest_planning_mutations = true keeps structured Quest planning tools usable.
    let gate_policy = resolve_mcp_policy(
        &gw_storage,
        &McpScopeContext {
            workspace_id: Some(ws.id.clone()),
            project_id: Some(proj.id.clone()),
            quest_id: Some(quest.id.clone()),
            session_id: Some(leader2.id.clone()),
            read_only: true,
            native_mcp_enabled: true,
            native_role: same_mcp::NativeMcpRole::PartyLeader,
            allow_quest_planning_mutations: true,
            disable_project_memory: false,
            allow_personal_memory_read: false,
            ..Default::default()
        },
    )
    .unwrap();
    let gate_gw = McpGatewayServer::new(
        "prof-quest-gate".into(),
        Some(leader2.id.clone()),
        gate_policy,
        PathBuf::from("."),
        ExecTarget::Host,
        Some(gw_storage.clone()),
        None,
    );
    let (gc, gs) = tokio::io::duplex(64 * 1024);
    let gh = tokio::spawn({
        let gw = gate_gw.clone();
        async move {
            let r = gw.serve(gs).await.unwrap();
            let _ = r.waiting().await;
        }
    });
    let gate_client = TestClient.serve(gc).await.unwrap();
    let gate_names: Vec<String> = gate_client
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(gate_names.contains(&"quest_update_objective".to_string()));
    assert!(!gate_names.contains(&"memory_propose".to_string()));

    let mut gate_upd = Map::new();
    gate_upd.insert(
        "context_summary".into(),
        json!("Gathered during planning gate"),
    );
    let gate_upd_res = gate_client
        .peer()
        .call_tool(CallToolRequestParams::new("quest_update_objective").with_arguments(gate_upd))
        .await
        .unwrap();
    assert_ne!(gate_upd_res.is_error, Some(true));

    gate_client.cancel().await.unwrap();
    let _ = gh.await;
    gate_gw.shutdown().await;
    drop(ui_storage);
    drop(gw_storage);
    let _ = std::fs::remove_file(&db_path);
}

#[tokio::test]
async fn party_member_read_only_task_reporting_and_authority_boundaries() {
    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let ws = storage.create_workspace("WS").unwrap();
    let proj = storage
        .create_project(&ws.id, "Proj", "/tmp/proj", "")
        .unwrap();
    let leader = storage
        .create_session(&proj.id, None, "Leader", "claude", None)
        .unwrap();
    let reviewer = storage
        .create_session(&proj.id, None, "Reviewer", "claude", None)
        .unwrap();
    let quest = storage
        .create_quest_clarifying(&proj.id, "Review Quest", "Audit auth module", "")
        .unwrap();
    storage
        .set_quest_leader_session(&quest.id, &proj.id, &leader.id)
        .unwrap();

    let plan = storage
        .propose_quest_plan(
            &quest.id,
            &proj.id,
            Some(&leader.id),
            "Single Read Only review task".into(),
            vec![same_core::PlannedPartyMember {
                id: "rev-1".into(),
                name: "Security Reviewer".into(),
                role: "reviewer".into(),
                description: "Read-only audit".into(),
                provider_id: Some("claude".into()),
                model: None,
                skills: vec![],
                approval_mode: Some(same_core::ApprovalMode::Plan),
                constraints: vec!["Read-only".into()],
            }],
            vec![same_core::PlannedTask {
                id: "t1".into(),
                title: "Audit auth".into(),
                description: "Inspect auth.rs".into(),
                assigned_member_id: "rev-1".into(),
                depends_on: vec![],
                can_run_parallel: false,
                acceptance_criteria: vec!["Summary produced".into()],
            }],
        )
        .unwrap();
    storage
        .approve_quest_plan(&quest.id, &proj.id, &plan.id, plan.revision, None)
        .unwrap();
    let (run, _, tasks) = storage
        .start_quest_run(&quest.id, &proj.id, &plan.id, plan.revision, None, 2, 2)
        .unwrap();
    let (task, attempt, _) = storage
        .claim_task_attempt(
            &run.id,
            &tasks[0].id,
            &reviewer.id,
            Some("/tmp/proj".into()),
            None,
            false,
        )
        .unwrap();

    // 1. Read Only PartyMember: task_* reporting tools ARE allowed on own task,
    //    while memory_propose and Leader quest_* tools are denied.
    let member_policy = resolve_mcp_policy(
        &storage,
        &McpScopeContext {
            workspace_id: Some(ws.id.clone()),
            project_id: Some(proj.id.clone()),
            quest_id: Some(quest.id.clone()),
            session_id: Some(reviewer.id.clone()),
            read_only: true,
            native_mcp_enabled: true,
            native_role: same_mcp::NativeMcpRole::PartyMember,
            task_id: Some(task.id.clone()),
            attempt_id: Some(attempt.id.clone()),
            allow_task_reporting_in_read_only: true,
            disable_project_memory: false,
            allow_personal_memory_read: false,
            allow_quest_planning_mutations: false,
            quest_extension_enabled: true,
        },
    )
    .unwrap();
    let member_gw = McpGatewayServer::new(
        "prof-member-ro".into(),
        Some(reviewer.id.clone()),
        member_policy,
        PathBuf::from("."),
        ExecTarget::Host,
        Some(storage.clone()),
        None,
    );
    let (mc, ms) = tokio::io::duplex(64 * 1024);
    let mh = tokio::spawn({
        let gw = member_gw.clone();
        async move {
            let r = gw.serve(ms).await.unwrap();
            let _ = r.waiting().await;
        }
    });
    let member_client = TestClient.serve(mc).await.unwrap();
    let member_tools: Vec<String> = member_client
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(member_tools.contains(&"task_get".to_string()));
    assert!(member_tools.contains(&"task_report_progress".to_string()));
    assert!(member_tools.contains(&"task_complete".to_string()));
    assert!(member_tools.contains(&"task_report_blocked".to_string()));
    assert!(!member_tools.contains(&"memory_propose".to_string()));
    assert!(!member_tools.contains(&"quest_propose_plan".to_string()));
    assert!(!member_tools.contains(&"quest_submit_evaluation".to_string()));

    // Read Only member can read task, report progress, and call task_complete
    let get_res = member_client
        .peer()
        .call_tool(CallToolRequestParams::new("task_get"))
        .await
        .unwrap();
    assert_ne!(get_res.is_error, Some(true));

    let mut prog_args = Map::new();
    prog_args.insert("note".into(), json!("Checked auth.rs"));
    let prog_res = member_client
        .peer()
        .call_tool(CallToolRequestParams::new("task_report_progress").with_arguments(prog_args))
        .await
        .unwrap();
    assert_ne!(prog_res.is_error, Some(true));

    let mut comp_args = Map::new();
    comp_args.insert("result_summary".into(), json!("Auth audit passed"));
    comp_args.insert(
        "artifacts".into(),
        json!([{ "kind": "text", "label": "Audit Note", "value": "No issues found" }]),
    );
    let comp_res = member_client
        .peer()
        .call_tool(CallToolRequestParams::new("task_complete").with_arguments(comp_args))
        .await
        .unwrap();
    assert_ne!(comp_res.is_error, Some(true));

    // Member calling Leader-only tool must be denied
    let denied_leader = member_client
        .peer()
        .call_tool(CallToolRequestParams::new("quest_get"))
        .await
        .unwrap();
    assert_eq!(denied_leader.is_error, Some(true));

    // Finalize turn -> task becomes Completed; subsequent stale attempt report must be denied
    storage
        .finalize_task_turn(
            &task.id,
            &attempt.id,
            same_core::TurnFinishOutcome::Succeeded,
        )
        .unwrap();
    let mut stale_prog = Map::new();
    stale_prog.insert("note".into(), json!("Late report after turn ended"));
    let stale_res = member_client
        .peer()
        .call_tool(CallToolRequestParams::new("task_report_progress").with_arguments(stale_prog))
        .await
        .unwrap();
    assert_eq!(stale_res.is_error, Some(true));

    member_client.cancel().await.unwrap();
    let _ = mh.await;
    member_gw.shutdown().await;

    // 2. PartyLeader submits evaluation -> moves Quest to AwaitingCompletion
    let leader_policy = resolve_mcp_policy(
        &storage,
        &McpScopeContext {
            workspace_id: Some(ws.id.clone()),
            project_id: Some(proj.id.clone()),
            quest_id: Some(quest.id.clone()),
            session_id: Some(leader.id.clone()),
            read_only: true,
            native_mcp_enabled: true,
            native_role: same_mcp::NativeMcpRole::PartyLeader,
            allow_quest_planning_mutations: true,
            disable_project_memory: true,
            allow_personal_memory_read: false,
            ..Default::default()
        },
    )
    .unwrap();
    let leader_gw = McpGatewayServer::new(
        "prof-leader-eval".into(),
        Some(leader.id.clone()),
        leader_policy,
        PathBuf::from("."),
        ExecTarget::Host,
        Some(storage.clone()),
        None,
    );
    let (lc, ls) = tokio::io::duplex(64 * 1024);
    let lh = tokio::spawn({
        let gw = leader_gw.clone();
        async move {
            let r = gw.serve(ls).await.unwrap();
            let _ = r.waiting().await;
        }
    });
    let leader_client = TestClient.serve(lc).await.unwrap();
    let mut eval_args = Map::new();
    eval_args.insert("summary".into(), json!("Audit complete; all criteria met."));
    eval_args.insert("ready_for_completion".into(), json!(true));
    let eval_res = leader_client
        .peer()
        .call_tool(CallToolRequestParams::new("quest_submit_evaluation").with_arguments(eval_args))
        .await
        .unwrap();
    assert_ne!(eval_res.is_error, Some(true));

    let q_final = storage
        .get_quest_scoped(&quest.id, &proj.id)
        .unwrap()
        .unwrap();
    assert_eq!(q_final.status, same_core::QuestStatus::AwaitingCompletion);

    leader_client.cancel().await.unwrap();
    let _ = lh.await;
    leader_gw.shutdown().await;
}

#[tokio::test]
async fn party_leader_dynamic_runtime_tools_and_autonomy_boundaries_e2e() {
    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let ws = storage.create_workspace("WS").unwrap();
    let proj = storage
        .create_project(&ws.id, "Proj", "/tmp/proj", "")
        .unwrap();
    let leader = storage
        .create_session(&proj.id, None, "Leader", "claude", None)
        .unwrap();
    let quest = storage
        .create_quest_clarifying(&proj.id, "Dynamic Runtime E2E", "Ship dynamic MCP", "")
        .unwrap();
    storage
        .set_quest_leader_session(&quest.id, &proj.id, &leader.id)
        .unwrap();
    storage
        .update_quest_definition(
            &quest.id,
            &proj.id,
            Some(&leader.id),
            same_core::QuestDefinitionUpdate {
                goal: Some("Approved E2E Goal".into()),
                constraints: Some(vec!["Require user approval for new members".into()]),
                ..Default::default()
            },
        )
        .unwrap();

    let plan = storage
        .propose_quest_plan(
            &quest.id,
            &proj.id,
            Some(&leader.id),
            "Approved two-member plan".into(),
            vec![
                same_core::PlannedPartyMember {
                    id: "dev-1".into(),
                    name: "Dev 1".into(),
                    role: "developer".into(),
                    description: "Core".into(),
                    provider_id: Some("claude".into()),
                    model: None,
                    skills: vec![],
                    approval_mode: Some(same_core::ApprovalMode::AcceptEdits),
                    constraints: vec![],
                },
                same_core::PlannedPartyMember {
                    id: "rev-1".into(),
                    name: "Reviewer".into(),
                    role: "reviewer".into(),
                    description: "Audit".into(),
                    provider_id: Some("claude".into()),
                    model: None,
                    skills: vec![],
                    approval_mode: Some(same_core::ApprovalMode::Plan),
                    constraints: vec!["Read-only".into()],
                },
            ],
            vec![
                same_core::PlannedTask {
                    id: "t1".into(),
                    title: "Implement feature".into(),
                    description: "".into(),
                    assigned_member_id: "dev-1".into(),
                    depends_on: vec![],
                    can_run_parallel: true,
                    acceptance_criteria: vec![],
                },
                same_core::PlannedTask {
                    id: "t2".into(),
                    title: "Review feature".into(),
                    description: "".into(),
                    assigned_member_id: "rev-1".into(),
                    depends_on: vec!["t1".into()],
                    can_run_parallel: false,
                    acceptance_criteria: vec![],
                },
            ],
        )
        .unwrap();
    storage
        .approve_quest_plan(&quest.id, &proj.id, &plan.id, plan.revision, None)
        .unwrap();
    let (run, _, _) = storage
        .start_quest_run(&quest.id, &proj.id, &plan.id, plan.revision, None, 2, 2)
        .unwrap();

    // Leader runs in read_only=true with allow_quest_planning_mutations=true (runtime coordination gate)
    let leader_policy = resolve_mcp_policy(
        &storage,
        &McpScopeContext {
            workspace_id: Some(ws.id.clone()),
            project_id: Some(proj.id.clone()),
            quest_id: Some(quest.id.clone()),
            session_id: Some(leader.id.clone()),
            read_only: true,
            native_mcp_enabled: true,
            native_role: same_mcp::NativeMcpRole::PartyLeader,
            allow_quest_planning_mutations: true,
            disable_project_memory: false,
            allow_personal_memory_read: false,
            ..Default::default()
        },
    )
    .unwrap();

    let gw = McpGatewayServer::new(
        "prof-leader-dynamic".into(),
        Some(leader.id.clone()),
        leader_policy,
        PathBuf::from("."),
        ExecTarget::Host,
        Some(storage.clone()),
        None,
    );
    let (c, s) = tokio::io::duplex(64 * 1024);
    let h = tokio::spawn({
        let gw = gw.clone();
        async move {
            let r = gw.serve(s).await.unwrap();
            let _ = r.waiting().await;
        }
    });
    let client = TestClient.serve(c).await.unwrap();

    let tool_names: Vec<String> = client
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    for expected in [
        "party_get_status",
        "task_create",
        "task_update",
        "task_cancel",
        "party_send_message",
        "party_propose_member",
    ] {
        assert!(
            tool_names.contains(&expected.to_string()),
            "missing {expected}"
        );
    }

    // 1. party_get_status
    let status_res = client
        .peer()
        .call_tool(CallToolRequestParams::new("party_get_status"))
        .await
        .unwrap();
    assert_ne!(status_res.is_error, Some(true));

    // 2. Autonomous task_create, task_update, party_send_message, task_cancel within approved scope
    let create_res = client
        .peer()
        .call_tool(
            CallToolRequestParams::new("task_create").with_arguments(
                serde_json::from_value(json!({
                    "planned_task_id": "t3",
                    "title": "Add regression test",
                    "assigned_member_id": "dev-1",
                    "depends_on": ["t1"],
                    "can_run_parallel": true
                }))
                .unwrap(),
            ),
        )
        .await
        .unwrap();
    assert_ne!(create_res.is_error, Some(true));

    let upd_res = client
        .peer()
        .call_tool(
            CallToolRequestParams::new("task_update").with_arguments(
                serde_json::from_value(json!({
                    "task_id": "t3",
                    "assigned_member_id": "rev-1",
                    "title": "Audit regression test"
                }))
                .unwrap(),
            ),
        )
        .await
        .unwrap();
    assert_ne!(upd_res.is_error, Some(true));

    let msg_res = client
        .peer()
        .call_tool(
            CallToolRequestParams::new("party_send_message").with_arguments(
                serde_json::from_value(json!({
                    "member_id": "dev-1",
                    "task_id": "t1",
                    "message": "Keep SQLite migrations backward-compatible"
                }))
                .unwrap(),
            ),
        )
        .await
        .unwrap();
    assert_ne!(msg_res.is_error, Some(true));

    let cancel_res = client
        .peer()
        .call_tool(
            CallToolRequestParams::new("task_cancel").with_arguments(
                serde_json::from_value(json!({
                    "task_id": "t3",
                    "reason": "Covered by t2"
                }))
                .unwrap(),
            ),
        )
        .await
        .unwrap();
    assert_ne!(cancel_res.is_error, Some(true));

    // 3. Autonomy boundaries: unapproved member denied; party_propose_member & objective change stay pending approval
    let denied_unapproved = client
        .peer()
        .call_tool(
            CallToolRequestParams::new("task_create").with_arguments(
                serde_json::from_value(json!({
                    "planned_task_id": "t4",
                    "title": "Unapproved member task",
                    "assigned_member_id": "ghost-1"
                }))
                .unwrap(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(denied_unapproved.is_error, Some(true));

    let prop_res = client
        .peer()
        .call_tool(
            CallToolRequestParams::new("party_propose_member").with_arguments(
                serde_json::from_value(json!({
                    "id": "qa-1",
                    "name": "QA Engineer",
                    "role": "reviewer",
                    "approval_mode": "plan",
                    "rationale": "Dedicated verification"
                }))
                .unwrap(),
            ),
        )
        .await
        .unwrap();
    assert_ne!(prop_res.is_error, Some(true));
    assert_eq!(storage.list_party_members(&run.id).unwrap().len(), 2);

    let obj_res = client
        .peer()
        .call_tool(
            CallToolRequestParams::new("quest_update_objective").with_arguments(
                serde_json::from_value(json!({
                    "goal": "Unauthorized mid-run goal pivot"
                }))
                .unwrap(),
            ),
        )
        .await
        .unwrap();
    assert_ne!(obj_res.is_error, Some(true));
    let q_now = storage
        .get_quest_scoped(&quest.id, &proj.id)
        .unwrap()
        .unwrap();
    assert_eq!(q_now.goal, "Approved E2E Goal");

    client.cancel().await.unwrap();
    let _ = h.await;
    gw.shutdown().await;
}

#[tokio::test]
async fn quest_extension_disable_hides_and_rejects_live_and_policy_while_memory_stays_ok() {
    let storage = Arc::new(Storage::open_in_memory().unwrap());
    let ws = storage.create_workspace("WS-Ext").unwrap();
    let proj = storage
        .create_project(&ws.id, "ProjExt", "/tmp/proj-ext", "")
        .unwrap();
    let leader = storage
        .create_session(&proj.id, None, "Leader Ext", "claude", None)
        .unwrap();
    let member_sess = storage
        .create_session(&proj.id, None, "Member Ext", "claude", None)
        .unwrap();
    let quest = storage
        .create_quest_clarifying(&proj.id, "Ext Gate Quest", "Test live MCP gating", "")
        .unwrap();
    storage
        .set_quest_leader_session(&quest.id, &proj.id, &leader.id)
        .unwrap();
    let plan = storage
        .propose_quest_plan(
            &quest.id,
            &proj.id,
            Some(&leader.id),
            "Plan v1".into(),
            vec![same_core::PlannedPartyMember {
                id: "dev-1".into(),
                name: "Dev 1".into(),
                role: "developer".into(),
                description: "Core".into(),
                provider_id: Some("claude".into()),
                model: None,
                skills: vec![],
                approval_mode: Some(same_core::ApprovalMode::AcceptEdits),
                constraints: vec![],
            }],
            vec![same_core::PlannedTask {
                id: "t1".into(),
                title: "Do work".into(),
                description: "".into(),
                assigned_member_id: "dev-1".into(),
                depends_on: vec![],
                can_run_parallel: true,
                acceptance_criteria: vec![],
            }],
        )
        .unwrap();
    storage
        .approve_quest_plan(&quest.id, &proj.id, &plan.id, plan.revision, None)
        .unwrap();
    let (run, _, tasks) = storage
        .start_quest_run(&quest.id, &proj.id, &plan.id, plan.revision, None, 1, 1)
        .unwrap();
    let (task, attempt, _) = storage
        .claim_task_attempt(
            &run.id,
            &tasks[0].id,
            &member_sess.id,
            Some("/tmp/proj-ext".into()),
            None,
            false,
        )
        .unwrap();

    // Part A: Policy constructed with `quest_extension_enabled = false` hides all Quest tools
    // and rejects calls while `memory_*` remains visible and callable.
    let disabled_policy = resolve_mcp_policy(
        &storage,
        &McpScopeContext {
            workspace_id: Some(ws.id.clone()),
            project_id: Some(proj.id.clone()),
            quest_id: Some(quest.id.clone()),
            session_id: Some(leader.id.clone()),
            read_only: false,
            native_mcp_enabled: true,
            native_role: same_mcp::NativeMcpRole::PartyLeader,
            allow_quest_planning_mutations: true,
            quest_extension_enabled: false,
            ..Default::default()
        },
    )
    .unwrap();
    let gw_disabled = McpGatewayServer::new(
        "prof-quest-disabled".into(),
        Some(leader.id.clone()),
        disabled_policy,
        PathBuf::from("."),
        ExecTarget::Host,
        Some(storage.clone()),
        None,
    );
    let (c_dis, s_dis) = tokio::io::duplex(64 * 1024);
    let h_dis = tokio::spawn({
        let gw = gw_disabled.clone();
        async move {
            let r = gw.serve(s_dis).await.unwrap();
            let _ = r.waiting().await;
        }
    });
    let client_dis = TestClient.serve(c_dis).await.unwrap();
    let dis_tools: Vec<String> = client_dis
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(dis_tools.contains(&"memory_list".to_string()));
    assert!(
        !dis_tools
            .iter()
            .any(|n| same_mcp::is_quest_native_tool_name(n)),
        "expected zero quest tools when policy disables same.quest, got: {dis_tools:?}"
    );
    let dis_q_call = client_dis
        .peer()
        .call_tool(CallToolRequestParams::new("quest_get"))
        .await
        .unwrap();
    assert_eq!(dis_q_call.is_error, Some(true));
    let dis_mem_call = client_dis
        .peer()
        .call_tool(CallToolRequestParams::new("memory_list"))
        .await
        .unwrap();
    assert_ne!(dis_mem_call.is_error, Some(true));
    client_dis.cancel().await.unwrap();
    let _ = h_dis.await;
    gw_disabled.shutdown().await;

    // Part B: Stale long-running PartyLeader & PartyMember gateways started while `same.quest`
    // was enabled must immediately hide and reject quest_*/party_*/task_* after live SQLite disable.
    let leader_policy = resolve_mcp_policy(
        &storage,
        &McpScopeContext {
            workspace_id: Some(ws.id.clone()),
            project_id: Some(proj.id.clone()),
            quest_id: Some(quest.id.clone()),
            session_id: Some(leader.id.clone()),
            read_only: true,
            native_mcp_enabled: true,
            native_role: same_mcp::NativeMcpRole::PartyLeader,
            allow_quest_planning_mutations: true,
            quest_extension_enabled: true,
            ..Default::default()
        },
    )
    .unwrap();
    let member_policy = resolve_mcp_policy(
        &storage,
        &McpScopeContext {
            workspace_id: Some(ws.id.clone()),
            project_id: Some(proj.id.clone()),
            quest_id: Some(quest.id.clone()),
            session_id: Some(member_sess.id.clone()),
            read_only: true,
            native_mcp_enabled: true,
            native_role: same_mcp::NativeMcpRole::PartyMember,
            task_id: Some(task.id.clone()),
            attempt_id: Some(attempt.id.clone()),
            allow_task_reporting_in_read_only: true,
            quest_extension_enabled: true,
            ..Default::default()
        },
    )
    .unwrap();

    let gw_leader = McpGatewayServer::new(
        "prof-live-leader".into(),
        Some(leader.id.clone()),
        leader_policy,
        PathBuf::from("."),
        ExecTarget::Host,
        Some(storage.clone()),
        None,
    );
    let gw_member = McpGatewayServer::new(
        "prof-live-member".into(),
        Some(member_sess.id.clone()),
        member_policy,
        PathBuf::from("."),
        ExecTarget::Host,
        Some(storage.clone()),
        None,
    );

    let (cl, sl) = tokio::io::duplex(64 * 1024);
    let hl = tokio::spawn({
        let gw = gw_leader.clone();
        async move {
            let r = gw.serve(sl).await.unwrap();
            let _ = r.waiting().await;
        }
    });
    let leader_client = TestClient.serve(cl).await.unwrap();

    let (cm, sm) = tokio::io::duplex(64 * 1024);
    let hm = tokio::spawn({
        let gw = gw_member.clone();
        async move {
            let r = gw.serve(sm).await.unwrap();
            let _ = r.waiting().await;
        }
    });
    let member_client = TestClient.serve(cm).await.unwrap();

    // Initially enabled: both gateways expose their quest/task tools + memory_list and allow calls.
    let leader_tools_before: Vec<String> = leader_client
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(leader_tools_before.contains(&"quest_get".to_string()));
    assert!(leader_tools_before.contains(&"party_get_status".to_string()));
    assert!(leader_tools_before.contains(&"memory_list".to_string()));

    let member_tools_before: Vec<String> = member_client
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(member_tools_before.contains(&"task_get".to_string()));
    assert!(member_tools_before.contains(&"task_complete".to_string()));
    assert!(member_tools_before.contains(&"memory_list".to_string()));

    assert_ne!(
        leader_client
            .peer()
            .call_tool(CallToolRequestParams::new("quest_get"))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );
    assert_ne!(
        member_client
            .peer()
            .call_tool(CallToolRequestParams::new("task_get"))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );

    // Disable `same.quest` in live SQLite without restarting either gateway.
    storage
        .set_extension_enabled(same_core::QUEST_EXTENSION_ID, false)
        .unwrap();

    // Immediately hidden from tools/list on BOTH already-running gateways (memory_list stays visible).
    let leader_tools_after: Vec<String> = leader_client
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(leader_tools_after.contains(&"memory_list".to_string()));
    assert!(
        !leader_tools_after
            .iter()
            .any(|n| same_mcp::is_quest_native_tool_name(n)),
        "stale leader gateway must hide quest tools after live DB disable: {leader_tools_after:?}"
    );

    let member_tools_after: Vec<String> = member_client
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(member_tools_after.contains(&"memory_list".to_string()));
    assert!(
        !member_tools_after
            .iter()
            .any(|n| same_mcp::is_quest_native_tool_name(n)),
        "stale member gateway must hide task tools after live DB disable: {member_tools_after:?}"
    );

    // Immediately rejected by call_tool on BOTH already-running gateways.
    for tool in ["quest_get", "party_get_status", "task_create"] {
        let res = leader_client
            .peer()
            .call_tool(CallToolRequestParams::new(tool))
            .await
            .unwrap();
        assert_eq!(res.is_error, Some(true), "leader {tool} must be rejected");
    }
    for tool in ["task_get", "task_report_progress", "task_complete"] {
        let res = member_client
            .peer()
            .call_tool(CallToolRequestParams::new(tool))
            .await
            .unwrap();
        assert_eq!(res.is_error, Some(true), "member {tool} must be rejected");
    }

    // Kernel memory_* tools stay unaffected on both gateways.
    assert_ne!(
        leader_client
            .peer()
            .call_tool(CallToolRequestParams::new("memory_list"))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );
    assert_ne!(
        member_client
            .peer()
            .call_tool(CallToolRequestParams::new("memory_list"))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );

    // Re-enabling `same.quest` in live SQLite restores visibility and execution.
    storage
        .set_extension_enabled(same_core::QUEST_EXTENSION_ID, true)
        .unwrap();
    let leader_tools_restored: Vec<String> = leader_client
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(leader_tools_restored.contains(&"quest_get".to_string()));
    assert_ne!(
        leader_client
            .peer()
            .call_tool(CallToolRequestParams::new("quest_get"))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );

    leader_client.cancel().await.unwrap();
    member_client.cancel().await.unwrap();
    let _ = hl.await;
    let _ = hm.await;
    gw_leader.shutdown().await;
    gw_member.shutdown().await;
}

#[tokio::test]
async fn quest_extension_mcp_gating_e2e_on_temp_db_across_disable_and_reenable() {
    let temp_dir = std::env::temp_dir().join(format!("same-mcp-ext-e2e-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let db_path = temp_dir.join("same.db");

    let storage = Arc::new(Storage::open(&db_path).unwrap());
    let registry = same_core::ExtensionRegistry::builtin();
    let ws = storage.create_workspace("WS-TempDb").unwrap();
    let proj = storage
        .create_project(&ws.id, "ProjTempDb", "/tmp/proj-tempdb", "")
        .unwrap();
    let leader = storage
        .create_session(&proj.id, None, "Leader TempDb", "claude", None)
        .unwrap();
    let member_sess = storage
        .create_session(&proj.id, None, "Member TempDb", "claude", None)
        .unwrap();
    let quest = storage
        .create_quest_clarifying(&proj.id, "TempDb MCP Gate Quest", "E2E MCP gate", "")
        .unwrap();
    storage
        .set_quest_leader_session(&quest.id, &proj.id, &leader.id)
        .unwrap();
    let plan = storage
        .propose_quest_plan(
            &quest.id,
            &proj.id,
            Some(&leader.id),
            "Plan v1".into(),
            vec![same_core::PlannedPartyMember {
                id: "dev-1".into(),
                name: "Dev 1".into(),
                role: "developer".into(),
                description: "Core".into(),
                provider_id: Some("claude".into()),
                model: None,
                skills: vec![],
                approval_mode: Some(same_core::ApprovalMode::AcceptEdits),
                constraints: vec![],
            }],
            vec![same_core::PlannedTask {
                id: "t1".into(),
                title: "Implement".into(),
                description: "".into(),
                assigned_member_id: "dev-1".into(),
                depends_on: vec![],
                can_run_parallel: true,
                acceptance_criteria: vec![],
            }],
        )
        .unwrap();
    storage
        .approve_quest_plan(&quest.id, &proj.id, &plan.id, plan.revision, None)
        .unwrap();
    let (run, _, tasks) = storage
        .start_quest_run(&quest.id, &proj.id, &plan.id, plan.revision, None, 1, 1)
        .unwrap();
    let (task, attempt, _) = storage
        .claim_task_attempt(
            &run.id,
            &tasks[0].id,
            &member_sess.id,
            Some("/tmp/proj-tempdb".into()),
            None,
            false,
        )
        .unwrap();

    // Separate Storage handle pointing to the same on-disk SQLite file (simulates separate
    // `same mcp serve` process reading live extension state from same.db).
    let gateway_storage = Arc::new(Storage::open(&db_path).unwrap());

    let leader_policy = resolve_mcp_policy(
        &gateway_storage,
        &McpScopeContext {
            workspace_id: Some(ws.id.clone()),
            project_id: Some(proj.id.clone()),
            quest_id: Some(quest.id.clone()),
            session_id: Some(leader.id.clone()),
            read_only: true,
            native_mcp_enabled: true,
            native_role: same_mcp::NativeMcpRole::PartyLeader,
            allow_quest_planning_mutations: true,
            quest_extension_enabled: gateway_storage
                .is_extension_enabled(same_core::QUEST_EXTENSION_ID)
                .unwrap_or(false),
            ..Default::default()
        },
    )
    .unwrap();
    let member_policy = resolve_mcp_policy(
        &gateway_storage,
        &McpScopeContext {
            workspace_id: Some(ws.id.clone()),
            project_id: Some(proj.id.clone()),
            quest_id: Some(quest.id.clone()),
            session_id: Some(member_sess.id.clone()),
            read_only: true,
            native_mcp_enabled: true,
            native_role: same_mcp::NativeMcpRole::PartyMember,
            task_id: Some(task.id.clone()),
            attempt_id: Some(attempt.id.clone()),
            allow_task_reporting_in_read_only: true,
            quest_extension_enabled: gateway_storage
                .is_extension_enabled(same_core::QUEST_EXTENSION_ID)
                .unwrap_or(false),
            ..Default::default()
        },
    )
    .unwrap();

    let gw_leader = McpGatewayServer::new(
        "prof-tempdb-leader".into(),
        Some(leader.id.clone()),
        leader_policy,
        PathBuf::from("."),
        ExecTarget::Host,
        Some(gateway_storage.clone()),
        None,
    );
    let gw_member = McpGatewayServer::new(
        "prof-tempdb-member".into(),
        Some(member_sess.id.clone()),
        member_policy,
        PathBuf::from("."),
        ExecTarget::Host,
        Some(gateway_storage.clone()),
        None,
    );

    let (cl, sl) = tokio::io::duplex(64 * 1024);
    let hl = tokio::spawn({
        let gw = gw_leader.clone();
        async move {
            let r = gw.serve(sl).await.unwrap();
            let _ = r.waiting().await;
        }
    });
    let leader_client = TestClient.serve(cl).await.unwrap();

    let (cm, sm) = tokio::io::duplex(64 * 1024);
    let hm = tokio::spawn({
        let gw = gw_member.clone();
        async move {
            let r = gw.serve(sm).await.unwrap();
            let _ = r.waiting().await;
        }
    });
    let member_client = TestClient.serve(cm).await.unwrap();

    // 1. Enabled: list exposes Quest/Task tools and calls succeed.
    let leader_tools_before: Vec<String> = leader_client
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(leader_tools_before.contains(&"quest_get".to_string()));
    assert!(leader_tools_before.contains(&"party_get_status".to_string()));
    assert_ne!(
        leader_client
            .peer()
            .call_tool(CallToolRequestParams::new("quest_get"))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );
    assert_ne!(
        member_client
            .peer()
            .call_tool(CallToolRequestParams::new("task_get"))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );

    // 2. Disable `same.quest` via the app's Storage handle (pause runs + ExtensionRegistry::set_enabled(false)).
    storage.pause_all_active_quest_runs_for_disable().unwrap();
    registry
        .set_enabled(&storage, None, same_core::QUEST_EXTENSION_ID, false)
        .unwrap();

    // Separate gateway Storage handle immediately observes disabled state: list hidden + call rejected.
    let leader_tools_disabled: Vec<String> = leader_client
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(leader_tools_disabled.contains(&"memory_list".to_string()));
    assert!(!leader_tools_disabled
        .iter()
        .any(|n| same_mcp::is_quest_native_tool_name(n)));

    let member_tools_disabled: Vec<String> = member_client
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(member_tools_disabled.contains(&"memory_list".to_string()));
    assert!(!member_tools_disabled
        .iter()
        .any(|n| same_mcp::is_quest_native_tool_name(n)));

    assert_eq!(
        leader_client
            .peer()
            .call_tool(CallToolRequestParams::new("quest_get"))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );
    assert_eq!(
        member_client
            .peer()
            .call_tool(CallToolRequestParams::new("task_get"))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );

    // 3. Re-enable `same.quest`: tools reappear in list and calls succeed again.
    registry
        .set_enabled(&storage, None, same_core::QUEST_EXTENSION_ID, true)
        .unwrap();

    let leader_tools_restored: Vec<String> = leader_client
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(leader_tools_restored.contains(&"quest_get".to_string()));
    assert!(leader_tools_restored.contains(&"party_get_status".to_string()));

    let member_tools_restored: Vec<String> = member_client
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(member_tools_restored.contains(&"task_get".to_string()));

    assert_ne!(
        leader_client
            .peer()
            .call_tool(CallToolRequestParams::new("quest_get"))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );

    // After re-enable, resuming the paused run and claiming a fresh attempt restores PartyMember task_get execution.
    storage.resume_quest_run(&run.id, &proj.id).unwrap();
    let resumed_tasks = storage.list_quest_tasks(&run.id).unwrap();
    let (reclaimed_task, new_attempt, _) = storage
        .claim_task_attempt(
            &run.id,
            &resumed_tasks[0].id,
            &member_sess.id,
            Some("/tmp/proj-tempdb".into()),
            None,
            false,
        )
        .unwrap();
    let resumed_member_policy = resolve_mcp_policy(
        &gateway_storage,
        &McpScopeContext {
            workspace_id: Some(ws.id.clone()),
            project_id: Some(proj.id.clone()),
            quest_id: Some(quest.id.clone()),
            session_id: Some(member_sess.id.clone()),
            read_only: true,
            native_mcp_enabled: true,
            native_role: same_mcp::NativeMcpRole::PartyMember,
            task_id: Some(reclaimed_task.id.clone()),
            attempt_id: Some(new_attempt.id.clone()),
            allow_task_reporting_in_read_only: true,
            quest_extension_enabled: gateway_storage
                .is_extension_enabled(same_core::QUEST_EXTENSION_ID)
                .unwrap_or(false),
            ..Default::default()
        },
    )
    .unwrap();
    let gw_resumed_member = McpGatewayServer::new(
        "prof-tempdb-member-resumed".into(),
        Some(member_sess.id.clone()),
        resumed_member_policy,
        PathBuf::from("."),
        ExecTarget::Host,
        Some(gateway_storage.clone()),
        None,
    );
    let (cm2, sm2) = tokio::io::duplex(64 * 1024);
    let hm2 = tokio::spawn({
        let gw = gw_resumed_member.clone();
        async move {
            let r = gw.serve(sm2).await.unwrap();
            let _ = r.waiting().await;
        }
    });
    let resumed_member_client = TestClient.serve(cm2).await.unwrap();
    assert_ne!(
        resumed_member_client
            .peer()
            .call_tool(CallToolRequestParams::new("task_get"))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );

    resumed_member_client.cancel().await.unwrap();
    let _ = hm2.await;
    gw_resumed_member.shutdown().await;

    leader_client.cancel().await.unwrap();
    member_client.cancel().await.unwrap();
    let _ = hl.await;
    let _ = hm.await;
    gw_leader.shutdown().await;
    gw_member.shutdown().await;
    let _ = std::fs::remove_dir_all(&temp_dir);
}
