use same_agent::{
    AgentManager, ExecPreference, ExecTarget, ProviderInstallationDetector, ProviderUpdateManager,
    ProviderUpdater, UpdateCommandSpec,
};
use same_core::{
    EventBus, InstallMethod, ProviderConfig, ProviderKind, ProviderUpdateStatus,
};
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
        default_model: None,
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
        default_model: None,
        models: vec![],
        description: String::new(),
    };

    let state = mgr
        .check_provider(&provider, ExecPreference::Host, Path::new("."), 30, true)
        .await;
    assert_eq!(state.status, ProviderUpdateStatus::NotInstalled);

    let err = mgr
        .update_provider(&provider, &agent_mgr, ExecPreference::Host, Path::new("."), 30)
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
    std::fs::write(&bin, "#!/bin/sh\necho 'dummy-cli v3.14.15'\n").unwrap();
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
        default_model: None,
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
