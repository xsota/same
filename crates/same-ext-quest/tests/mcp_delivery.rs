use anyhow::Result;
use same_acp::exec::ExecTarget;
use same_agent::mcp::{McpDeliveryPlan, PromptMcpContext};
use same_core::{McpServerConfig, ProviderConfig, ProviderKind, Storage};
use same_ext_quest::mcp::QuestMcpPolicy;
use std::path::Path;
use std::sync::Arc;
async fn prepare_mcp_delivery(
    ctx: &PromptMcpContext,
    provider: &ProviderConfig,
    session_id: &str,
    cwd: &Path,
    target: &ExecTarget,
) -> Result<McpDeliveryPlan> {
    same_agent::mcp::prepare_mcp_delivery(
        ctx,
        provider,
        session_id,
        cwd,
        target,
        &same_ext_quest::mcp::native_tools(),
    )
    .await
}

use std::collections::BTreeMap;

fn test_provider(kind: ProviderKind, command: &str, args: Vec<String>) -> ProviderConfig {
    ProviderConfig {
        id: "test".into(),
        name: "Test".into(),
        kind,
        enabled: true,
        command: command.into(),
        args,
        env: BTreeMap::new(),
        wsl: None,
        default_model: None,
        default_effort: None,
        models: vec![],
        description: String::new(),
    }
}

fn mock_codex_provider(json_payload: &str) -> ProviderConfig {
    #[cfg(windows)]
    {
        let mut provider = test_provider(
            ProviderKind::CodexCli,
            "cmd.exe",
            vec![
                "/V:ON".into(),
                "/C".into(),
                "echo".into(),
                "!SAME_MOCK_CODEX_JSON!".into(),
                "&".into(),
                "rem".into(),
            ],
        );
        provider
            .env
            .insert("SAME_MOCK_CODEX_JSON".into(), json_payload.into());
        provider
    }
    #[cfg(not(windows))]
    {
        test_provider(
            ProviderKind::CodexCli,
            "sh",
            vec![
                "-c".into(),
                format!("printf '%s' '{json_payload}'"),
                "_".into(),
            ],
        )
    }
}

#[tokio::test]
async fn active_server_builds_gateway_plan_for_all_providers() {
    let storage =
        Arc::new(Storage::open_in_memory_with(same_ext_quest::storage_extensions()).unwrap());
    let srv = McpServerConfig::new_stdio("github", "npx", vec!["gh".into()]);
    storage.upsert_mcp_server(&srv).unwrap();

    let tmp = std::env::temp_dir();
    let ctx = PromptMcpContext {
        extension: Some(same_ext_quest::mcp::quest_mcp_context(
            same_mcp::NativeMcpRole::StandardSession,
            None,
            None,
            None,
            false,
            false,
            true,
        )),
        storage: storage.clone(),
        db_path: tmp.join("test.db"),
        workspace_id: None,
        project_id: None,
        native_mcp_enabled: false,
        allow_project_memory: false,
        allow_personal_memory_read: false,
    };

    let claude = test_provider(ProviderKind::ClaudeCli, "claude", vec![]);
    let plan_claude = prepare_mcp_delivery(&ctx, &claude, "s1", &tmp, &ExecTarget::Host)
        .await
        .unwrap();
    assert_eq!(plan_claude.active_server_count, 1);
    assert!(plan_claude.profile_id.is_some());
    assert!(plan_claude
        .claude_args
        .contains(&"--mcp-config".to_string()));

    // Mock Codex having an existing `same_mcp_gateway` entry to verify collision avoidance.
    let codex = mock_codex_provider(r#"[{"name":"same_mcp_gateway","enabled":true}]"#);
    let plan_codex = prepare_mcp_delivery(&ctx, &codex, "s1", &tmp, &ExecTarget::Host)
        .await
        .unwrap();
    assert_eq!(plan_codex.codex_args.len(), 2);
    assert!(plan_codex.codex_args[1].starts_with("mcp_servers.same_mcp_gateway_2="));

    let acp = test_provider(ProviderKind::Acp, "opencode", vec!["acp".into()]);
    let plan_acp = prepare_mcp_delivery(&ctx, &acp, "s1", &tmp, &ExecTarget::Host)
        .await
        .unwrap();
    assert_eq!(plan_acp.acp_mcp_servers.len(), 1);
    assert_eq!(plan_acp.acp_mcp_servers[0].name, "same");

    // Profile is persisted in SQLite.
    let loaded = storage
        .get_mcp_profile(plan_acp.profile_id.as_deref().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(loaded.session_id.as_deref(), Some("s1"));
}

#[tokio::test]
async fn native_mcp_delivers_for_claude_codex_acp_and_invalidates_on_project_switch() {
    let storage =
        Arc::new(Storage::open_in_memory_with(same_ext_quest::storage_extensions()).unwrap());
    let tmp = std::env::temp_dir();

    // Zero external MCP servers, Native MCP enabled for Project A.
    let ctx_a = PromptMcpContext {
        extension: Some(same_ext_quest::mcp::quest_mcp_context(
            same_mcp::NativeMcpRole::StandardSession,
            None,
            None,
            None,
            false,
            false,
            true,
        )),
        storage: storage.clone(),
        db_path: tmp.join("test.db"),
        workspace_id: Some("ws1".into()),
        project_id: Some("proj-a".into()),
        native_mcp_enabled: true,
        allow_project_memory: true,
        allow_personal_memory_read: false,
    };
    let ctx_b = PromptMcpContext {
        project_id: Some("proj-b".into()),
        ..ctx_a.clone()
    };

    let claude = test_provider(ProviderKind::ClaudeCli, "claude", vec![]);
    let codex = mock_codex_provider("[]");
    let acp = test_provider(ProviderKind::Acp, "opencode", vec!["acp".into()]);

    let plan_claude_a = prepare_mcp_delivery(&ctx_a, &claude, "s1", &tmp, &ExecTarget::Host)
        .await
        .unwrap();
    assert_eq!(plan_claude_a.active_server_count, 0);
    assert!(plan_claude_a.native_tools_enabled);
    assert!(plan_claude_a.profile_id.is_some());
    assert!(plan_claude_a
        .claude_args
        .contains(&"--mcp-config".to_string()));
    assert!(
        !plan_claude_a
            .claude_args
            .contains(&"--strict-mcp-config".to_string()),
        "native-only Claude session must preserve Claude's own MCP servers"
    );
    assert!(
        plan_claude_a.claude_args[1].contains("\"same_mcp_gateway_"),
        "native-only Claude session must use a non-conflicting gateway key"
    );

    let plan_codex_a = prepare_mcp_delivery(&ctx_a, &codex, "s1", &tmp, &ExecTarget::Host)
        .await
        .unwrap();
    assert!(plan_codex_a.native_tools_enabled);
    assert!(plan_codex_a
        .codex_args
        .iter()
        .any(|a| a.starts_with("mcp_servers.same_mcp_gateway=")));

    let plan_acp_a = prepare_mcp_delivery(&ctx_a, &acp, "s1", &tmp, &ExecTarget::Host)
        .await
        .unwrap();
    assert!(plan_acp_a.native_tools_enabled);
    assert_eq!(plan_acp_a.acp_mcp_servers.len(), 1);
    assert_eq!(plan_acp_a.acp_mcp_servers[0].name, "same");

    // Switching project MUST produce a different mcp_hash & profile_id so pooled
    // provider processes never reuse Project A's MCP policy for Project B.
    let plan_acp_b = prepare_mcp_delivery(&ctx_b, &acp, "s1", &tmp, &ExecTarget::Host)
        .await
        .unwrap();
    assert_ne!(plan_acp_a.mcp_hash, plan_acp_b.mcp_hash);
    assert_ne!(plan_acp_a.profile_id, plan_acp_b.profile_id);
}

#[tokio::test]
async fn party_member_receives_native_tools_without_memory_or_upstreams() {
    let storage =
        Arc::new(Storage::open_in_memory_with(same_ext_quest::storage_extensions()).unwrap());
    let tmp = std::env::temp_dir();
    let context = PromptMcpContext {
        storage,
        db_path: tmp.join("test.db"),
        workspace_id: None,
        project_id: Some("p1".into()),
        native_mcp_enabled: true,
        allow_project_memory: false,
        allow_personal_memory_read: false,
        extension: Some(same_ext_quest::mcp::quest_mcp_context(
            same_ext_quest::mcp::PARTY_MEMBER,
            Some("q1".into()),
            Some("t1".into()),
            Some("a1".into()),
            false,
            false,
            true,
        )),
    };
    let provider = test_provider(ProviderKind::Acp, "opencode", vec!["acp".into()]);
    let plan = prepare_mcp_delivery(&context, &provider, "s1", &tmp, &ExecTarget::Host)
        .await
        .unwrap();
    assert_eq!(plan.active_server_count, 0);
    assert!(plan.native_tools_enabled);
    assert!(plan.profile_id.is_some());
}

#[tokio::test]
async fn quest_extension_toggle_changes_delivery_hash_and_persisted_policy() {
    let storage =
        Arc::new(Storage::open_in_memory_with(same_ext_quest::storage_extensions()).unwrap());
    let tmp = std::env::temp_dir();
    let ctx_enabled = PromptMcpContext {
        extension: Some(same_ext_quest::mcp::quest_mcp_context(
            same_ext_quest::mcp::PARTY_LEADER,
            Some("quest-1".into()),
            None,
            None,
            false,
            false,
            true,
        )),
        storage: storage.clone(),
        db_path: tmp.join("test.db"),
        workspace_id: Some("ws1".into()),
        project_id: Some("proj-a".into()),
        native_mcp_enabled: true,
        allow_project_memory: true,
        allow_personal_memory_read: false,
    };
    let ctx_disabled = PromptMcpContext {
        extension: Some(same_ext_quest::mcp::quest_mcp_context(
            same_mcp::NativeMcpRole::StandardSession,
            None,
            None,
            None,
            false,
            false,
            false,
        )),
        ..ctx_enabled.clone()
    };

    let acp = test_provider(ProviderKind::Acp, "opencode", vec!["acp".into()]);
    let plan_on = prepare_mcp_delivery(&ctx_enabled, &acp, "s1", &tmp, &ExecTarget::Host)
        .await
        .unwrap();

    // Disable same.quest in live SQLite while passing the enabled caller context so
    // resolve_mcp_policy's live gate must strip Quest privileges AND persist
    // quest_extension_enabled = false.
    storage
        .set_extension_enabled(same_ext_quest::QUEST_EXTENSION_ID, false)
        .unwrap();
    let plan_live_off = prepare_mcp_delivery(&ctx_enabled, &acp, "s1", &tmp, &ExecTarget::Host)
        .await
        .unwrap();
    let plan_off = prepare_mcp_delivery(&ctx_disabled, &acp, "s1", &tmp, &ExecTarget::Host)
        .await
        .unwrap();

    assert_ne!(plan_on.mcp_hash, plan_live_off.mcp_hash);
    assert_ne!(plan_on.profile_id, plan_live_off.profile_id);
    assert_ne!(plan_on.mcp_hash, plan_off.mcp_hash);
    assert_ne!(plan_on.profile_id, plan_off.profile_id);
    // Memory tools remain enabled even when same.quest is disabled.
    assert!(plan_live_off.native_tools_enabled);
    assert!(plan_off.native_tools_enabled);

    for profile_id in [
        plan_live_off.profile_id.as_deref().unwrap(),
        plan_off.profile_id.as_deref().unwrap(),
    ] {
        let loaded = storage.get_mcp_profile(profile_id).unwrap().unwrap();
        let parsed: same_mcp::ResolvedMcpPolicy =
            serde_json::from_str(&loaded.policy_json).unwrap();
        assert!(!parsed.native.quest_extension_enabled());
        assert!(!parsed.native.has_quest_tools());
        assert!(parsed.native.allow_memory_read);
    }
}
