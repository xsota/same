use same_agent::{
    AgentManager, ExecPreference, ExecTarget, ProviderInstallationDetector, ProviderUpdateManager,
    ProviderUpdater, UpdateCommandSpec,
};
use same_core::{EventBus, InstallMethod, ProviderConfig, ProviderKind, ProviderUpdateStatus};
use std::collections::BTreeMap;
use std::path::Path;

#[tokio::test]
async fn updater_captures_stdout_stderr_and_exit_status() {
    let updater = ProviderUpdater::new();
    let cwd = std::env::temp_dir();
    let env = BTreeMap::new();

    #[cfg(unix)]
    let (ok_spec, fail_spec) = (
        UpdateCommandSpec::new("sh", ["-c", "echo updated-ok; echo warn-line >&2"]),
        UpdateCommandSpec::new("sh", ["-c", "echo failed-reason >&2; exit 2"]),
    );
    #[cfg(windows)]
    let (ok_spec, fail_spec) = (
        UpdateCommandSpec::new("cmd", ["/C", "echo updated-ok"]),
        UpdateCommandSpec::new("cmd", ["/C", "echo failed-reason 1>&2 & exit /b 2"]),
    );

    let ok_res = updater
        .run_update(&ok_spec, &ExecTarget::Host, &cwd, &env)
        .await
        .expect("ok update command should execute");
    assert!(ok_res.success);
    assert!(ok_res.error.is_none());
    assert!(ok_res.log.contains("updated-ok"));

    let fail_res = updater
        .run_update(&fail_spec, &ExecTarget::Host, &cwd, &env)
        .await
        .expect("failing update command should return execution record");
    assert!(!fail_res.success);
    assert!(fail_res
        .error
        .as_deref()
        .is_some_and(|e| e.contains("failed-reason")));
    assert!(fail_res.log.contains("failed-reason"));
}

#[tokio::test]
async fn detector_reports_not_installed_for_missing_binary() {
    let detector = ProviderInstallationDetector::new();
    let provider = ProviderConfig {
        id: "custom-missing".into(),
        name: "Missing CLI".into(),
        kind: ProviderKind::Acp,
        enabled: true,
        command: "same-definitely-nonexistent-cli-binary-xyz".into(),
        args: vec![],
        env: BTreeMap::new(),
        wsl: None,
        default_model: None,
        default_effort: None,
        models: vec![],
        description: String::new(),
    };

    let info = detector
        .detect(&provider, &ExecTarget::Host, Path::new("."))
        .await;
    assert!(!info.installed);
    assert!(info.executable_path.is_none());
    assert!(info.current_version.is_none());
    assert_eq!(info.install_method, InstallMethod::Unknown);
}

#[tokio::test]
async fn manager_reports_not_installed_and_blocks_update_when_missing() {
    let mgr = ProviderUpdateManager::new(None);
    let events = EventBus::new(16);
    let agent_mgr = AgentManager::new(events, tokio::runtime::Handle::current());
    let provider = ProviderConfig {
        id: "custom-missing".into(),
        name: "Missing CLI".into(),
        kind: ProviderKind::Acp,
        enabled: true,
        command: "same-definitely-nonexistent-cli-binary-xyz".into(),
        args: vec![],
        env: BTreeMap::new(),
        wsl: None,
        default_model: None,
        default_effort: None,
        models: vec![],
        description: String::new(),
    };

    let state = mgr
        .check_provider(&provider, ExecPreference::Host, Path::new("."), 30, true)
        .await;
    assert_eq!(state.status, ProviderUpdateStatus::NotInstalled);

    let err = mgr
        .update_provider(
            &provider,
            &[],
            &agent_mgr,
            ExecPreference::Host,
            Path::new("."),
            30,
        )
        .await
        .expect_err("updating a missing CLI must fail safely");
    assert!(err.to_string().contains("not installed"));
}

#[cfg(unix)]
#[tokio::test]
async fn detector_handles_explicit_path_and_extracts_version() {
    use std::os::unix::fs::PermissionsExt;

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("same-prov-test-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("dummy-cli");
    std::fs::write(
        &bin,
        "#!/bin/sh\necho 'startup notice'\necho 'dummy-cli v3.14.15'\n",
    )
    .unwrap();
    let mut perms = std::fs::metadata(&bin).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&bin, perms).unwrap();

    let detector = ProviderInstallationDetector::new();
    let provider = ProviderConfig {
        id: "dummy".into(),
        name: "Dummy CLI".into(),
        kind: ProviderKind::Acp,
        enabled: true,
        command: bin.to_string_lossy().to_string(),
        args: vec![],
        env: BTreeMap::new(),
        wsl: None,
        default_model: None,
        default_effort: None,
        models: vec![],
        description: String::new(),
    };

    let info = detector.detect(&provider, &ExecTarget::Host, &dir).await;
    assert!(info.installed);
    assert_eq!(
        info.executable_path.as_deref(),
        Some(bin.to_string_lossy().as_ref())
    );
    assert_eq!(info.current_version.as_deref(), Some("3.14.15"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn differently_named_symlink_shares_the_update_reservation() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("dummy-cli");
    std::fs::write(&binary, "").unwrap();
    let link = dir.path().join("other-name");
    std::os::unix::fs::symlink(&binary, &link).unwrap();

    let provider = ProviderConfig {
        id: "dummy".into(),
        name: "Dummy CLI".into(),
        kind: ProviderKind::Acp,
        enabled: true,
        command: binary.to_string_lossy().into_owned(),
        args: vec![],
        env: BTreeMap::new(),
        wsl: None,
        default_model: None,
        default_effort: None,
        models: vec![],
        description: String::new(),
    };
    let alias = ProviderConfig {
        id: "alias".into(),
        command: link.to_string_lossy().into_owned(),
        ..provider.clone()
    };
    let agents = AgentManager::new(EventBus::new(16), tokio::runtime::Handle::current());
    let _guard = agents
        .try_begin_provider_update(&[alias.id.clone()])
        .unwrap();

    let err = ProviderUpdateManager::new(None)
        .update_provider(
            &provider,
            &[alias],
            &agents,
            ExecPreference::Host,
            dir.path(),
            30,
        )
        .await
        .unwrap_err();

    assert!(err.to_string().contains("update for provider 'alias'"));
}

#[tokio::test]
async fn provider_update_reservation_blocks_concurrent_prompts_and_updates() {
    let events = EventBus::new(16);
    let agent_mgr = AgentManager::new(events, tokio::runtime::Handle::current());
    // Reserve the built-in provider and an alias sharing the same CLI.
    let ids = vec!["opencode".to_string(), "my-opencode".to_string()];
    let guard = agent_mgr
        .try_begin_provider_update(&ids)
        .expect("should reserve idle providers");

    // Duplicate/overlapping update reservations must fail.
    assert!(agent_mgr
        .try_begin_provider_update(&["my-opencode".to_string()])
        .is_err());

    // The non-mutating preflight rejects prompts on any reserved alias, so the
    // UI never clears the composer for a prompt that cannot start.
    assert!(agent_mgr.is_provider_updating("my-opencode"));
    let pre = agent_mgr
        .can_start_prompt("sess-0", "my-opencode")
        .expect_err("preflight must reject prompts during provider update");
    assert!(pre.to_string().contains("currently being updated"));
    assert!(agent_mgr.can_start_prompt("sess-0", "claude").is_ok());

    // Starting a prompt on a reserved alias must be rejected atomically too.
    let req = same_agent::PromptRequest {
        session_id: "sess-1".into(),
        external_session_id: None,
        provider: ProviderConfig {
            id: "my-opencode".into(),
            name: "My OpenCode".into(),
            kind: ProviderKind::Acp,
            enabled: true,
            command: "opencode".into(),
            args: vec!["acp".into()],
            env: BTreeMap::new(),
            wsl: None,
            default_model: None,
            default_effort: None,
            models: vec![],
            description: String::new(),
        },
        model: None,
        effort: None,
        cwd: std::env::temp_dir(),
        prompt: "hello".into(),
        attachments: vec![],
        exec: ExecPreference::Host,
        mode: same_core::ApprovalMode::Ask,
        read_only: false,
        fallback_handoff_prompt: None,
        codex_command: None,
        skill_delivery: None,
        skill_sync: None,
        mcp_context: None,
    };
    let err = agent_mgr
        .try_start_prompt(req)
        .expect_err("prompt must be blocked during provider update");
    assert!(err.to_string().contains("currently being updated"));

    drop(guard);
    // Reservation is cleanly released on drop for every alias.
    assert!(!agent_mgr.is_provider_updating("opencode"));
    assert!(!agent_mgr.is_provider_updating("my-opencode"));
    let _guard2 = agent_mgr
        .try_begin_provider_update(&ids)
        .expect("should reserve again after release");
}
