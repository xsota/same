use same_core::{
    EventGateway, ExtensionDescriptor, ExtensionKind, ExtensionRegistry, ExtensionRuntimeStatus,
    LocalizedText, SameEvent, Storage, ToolCallRecord, ToolCallStatus,
};
use same_ext_api::{DeclarativeUiTree, EventTopic, ExtensionId};
use same_ext_wasm::{
    host::{make_wasm_engine, validate_wasm_component},
    ExtensionPackageManager, InstallSource, WasmExtensionManager, WasmHostEvent, WasmMcpBridge,
};
use same_mcp::{NativeMcpPolicy, NativeMcpRole, NativeToolRegistry};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use tempfile::TempDir;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn cli_bin() -> PathBuf {
    static CLI_BIN: OnceLock<PathBuf> = OnceLock::new();
    CLI_BIN
        .get_or_init(|| {
            let exe = if cfg!(windows) {
                "same-ext.exe"
            } else {
                "same-ext"
            };
            let path = repo_root().join("target").join("debug").join(exe);
            if !path.is_file() {
                let status = Command::new(env!("CARGO"))
                    .current_dir(repo_root())
                    .args(["build", "-p", "same-ext-cli"])
                    .status()
                    .expect("failed to build same-ext-cli");
                assert!(status.success(), "cargo build -p same-ext-cli failed");
            }
            path
        })
        .clone()
}

fn ensure_sample_built(name: &str) -> PathBuf {
    static QUICK_NOTES_BUILT: OnceLock<PathBuf> = OnceLock::new();
    static SESSION_INSIGHTS_BUILT: OnceLock<PathBuf> = OnceLock::new();

    let cell = match name {
        "quick-notes" => &QUICK_NOTES_BUILT,
        "session-insights" => &SESSION_INSIGHTS_BUILT,
        other => panic!("unknown sample extension {other}"),
    };

    cell.get_or_init(|| {
        let dir = repo_root().join("examples").join(name);
        let wasm_path = dir.join("extension.wasm");
        if !wasm_path.is_file() {
            let status = Command::new(cli_bin())
                .current_dir(repo_root())
                .arg("build")
                .arg(&dir)
                .arg("--release")
                .status()
                .expect("failed to invoke same-ext build");
            assert!(
                status.success(),
                "same-ext build failed for {}",
                dir.display()
            );
        }
        assert!(wasm_path.is_file(), "missing {}", wasm_path.display());
        dir
    })
    .clone()
}

fn install_grant_and_start(
    pkg: &ExtensionPackageManager,
    storage: &Storage,
    manager: &WasmExtensionManager,
    source: InstallSource,
) -> same_ext_wasm::InstallResult {
    let res = pkg.install_and_grant_all(source).unwrap();
    storage.set_extension_enabled(&res.record.id, true).unwrap();
    manager.start_extension(&res.record.id).unwrap();
    res
}

fn synthetic_component(init_loop: bool, migrate_fail: bool, mcp_loop: bool) -> Vec<u8> {
    let init_target = if init_loop { "$loop_err" } else { "$ok_unit" };
    let migrate_target = if migrate_fail {
        "$fail_unit"
    } else {
        "$ok_unit"
    };
    let mcp_target = if mcp_loop { "$loop_str" } else { "$ok_str" };

    let wat_src = format!(
        r#"(component
  (core module $m
    (memory (export "memory") 1)
    ;; Offset 0: Ok(()) discriminant = 0
    (data (i32.const 0) "\00\00\00\00")
    ;; Offset 16: Ok("{{\"ok\":true}}") -> disc=0, ptr=64, len=11
    (data (i32.const 16) "\00\00\00\00\40\00\00\00\0b\00\00\00")
    (data (i32.const 64) "{{\"ok\":true}}")
    ;; Offset 32: Err("boom") -> disc=1, ptr=80, len=4
    (data (i32.const 32) "\01\00\00\00\50\00\00\00\04\00\00\00")
    (data (i32.const 80) "boom")

    (func (export "realloc") (param i32 i32 i32 i32) (result i32)
      i32.const 128)
    (func (export "ok_unit") (result i32)
      i32.const 0)
    (func (export "ok_unit_2u") (param i32 i32) (result i32)
      i32.const 0)
    (func (export "fail_unit") (param i32 i32) (result i32)
      i32.const 32)
    (func (export "ok_unit_2s") (param i32 i32 i32 i32) (result i32)
      i32.const 0)
    (func (export "ok_unit_1s") (param i32 i32) (result i32)
      i32.const 0)
    (func (export "ok_str_2s") (param i32 i32 i32 i32) (result i32)
      i32.const 16)
    (func (export "ok_str_3s") (param i32 i32 i32 i32 i32 i32) (result i32)
      i32.const 16)
    (func (export "ok_str_4s") (param i32 i32 i32 i32 i32 i32 i32 i32) (result i32)
      i32.const 16)
    (func (export "loop_unit") (result i32)
      (loop $l
        br $l)
      i32.const 0)
    (func (export "loop_str_2s") (param i32 i32 i32 i32) (result i32)
      (loop $l
        br $l)
      i32.const 16)
  )
  (core instance $i (instantiate $m))
  (alias core export $i "memory" (core memory $mem))
  (alias core export $i "realloc" (core func $realloc))

  (type $res_unit (result (error string)))
  (type $res_str (result string (error string)))

  (func $f_init (result $res_unit)
    (canon lift (core func $i "{init_fn}") (memory $mem) (realloc $realloc)))
  (export "on-init" (func $f_init))

  (func $f_migrate (param "from-version" u32) (param "to-version" u32) (result $res_unit)
    (canon lift (core func $i "{migrate_fn}") (memory $mem) (realloc $realloc)))
  (export "on-migrate" (func $f_migrate))

  (func $f_enable (result $res_unit)
    (canon lift (core func $i "ok_unit") (memory $mem) (realloc $realloc)))
  (export "on-enable" (func $f_enable))

  (func $f_disable (result $res_unit)
    (canon lift (core func $i "ok_unit") (memory $mem) (realloc $realloc)))
  (export "on-disable" (func $f_disable))

  (func $f_unload (result $res_unit)
    (canon lift (core func $i "ok_unit") (memory $mem) (realloc $realloc)))
  (export "on-unload" (func $f_unload))

  (func $f_event (param "topic" string) (param "payload-json" string) (result $res_unit)
    (canon lift (core func $i "ok_unit_2s") (memory $mem) (realloc $realloc)))
  (export "on-event" (func $f_event))

  (func $f_render (param "surface-kind" string) (param "surface-id" string) (param "context-json" string) (result $res_str)
    (canon lift (core func $i "ok_str_3s") (memory $mem) (realloc $realloc)))
  (export "render-surface" (func $f_render))

  (func $f_action (param "surface-kind" string) (param "surface-id" string) (param "action-id" string) (param "payload-json" string) (result $res_str)
    (canon lift (core func $i "ok_str_4s") (memory $mem) (realloc $realloc)))
  (export "on-ui-action" (func $f_action))

  (func $f_cmd (param "command-id" string) (result $res_unit)
    (canon lift (core func $i "ok_unit_1s") (memory $mem) (realloc $realloc)))
  (export "on-command" (func $f_cmd))

  (func $f_mcp (param "tool-name" string) (param "args-json" string) (result $res_str)
    (canon lift (core func $i "{mcp_fn}") (memory $mem) (realloc $realloc)))
  (export "call-mcp-tool" (func $f_mcp))
)"#,
        init_fn = if init_target == "$loop_err" {
            "loop_unit"
        } else {
            "ok_unit"
        },
        migrate_fn = if migrate_target == "$fail_unit" {
            "fail_unit"
        } else {
            "ok_unit_2u"
        },
        mcp_fn = if mcp_target == "$loop_str" {
            "loop_str_2s"
        } else {
            "ok_str_2s"
        },
    );

    wat::parse_str(&wat_src).expect("synthetic component WAT must parse cleanly")
}

fn setup_env() -> (
    TempDir,
    Arc<Storage>,
    same_core::EventBus,
    WasmExtensionManager,
    ExtensionPackageManager,
) {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("same.db");
    let storage = Arc::new(Storage::open(&db).unwrap());
    let events = same_core::EventBus::new(256);
    let manager = WasmExtensionManager::new(Arc::clone(&storage), events.clone()).unwrap();
    let pkg = ExtensionPackageManager::new(
        Arc::clone(&storage),
        tmp.path().join("extensions"),
        manager.clone(),
    );
    (tmp, storage, events, manager, pkg)
}

#[test]
fn package_validation_rejects_reserved_namespace_forbidden_caps_wasi_and_reserved_tools() {
    let (_tmp, _storage, _events, _manager, pkg) = setup_env();
    let engine = make_wasm_engine().unwrap();

    // 1. WASI-importing component must fail validation & install.
    let wasi_bytes = wat::parse_str(
        r#"(component
          (import "wasi:cli/exit@0.2.0" (instance))
        )"#,
    )
    .unwrap();
    assert!(validate_wasm_component(&engine, &wasi_bytes).is_err());

    let pkg_dir = TempDir::new().unwrap();
    fs::write(
        pkg_dir.path().join("extension.toml"),
        r#"
id = "community.wasi-bad"
version = "1.0.0"
[name]
ja = "WASI"
en = "WASI"
[description]
ja = "Bad"
en = "Bad"
"#,
    )
    .unwrap();
    fs::write(pkg_dir.path().join("extension.wasm"), &wasi_bytes).unwrap();
    assert!(pkg
        .install(InstallSource::Directory(pkg_dir.path().to_path_buf()))
        .is_err());

    // 2. Valid component binary, but reserved same.* namespace must fail.
    let valid_bytes = synthetic_component(false, false, false);
    fs::write(pkg_dir.path().join("extension.wasm"), &valid_bytes).unwrap();
    fs::write(
        pkg_dir.path().join("extension.toml"),
        r#"
id = "same.spoofed"
version = "1.0.0"
[name]
ja = "Spoof"
en = "Spoof"
[description]
ja = "Spoof"
en = "Spoof"
"#,
    )
    .unwrap();
    assert!(pkg
        .install(InstallSource::Directory(pkg_dir.path().to_path_buf()))
        .is_err());

    // 3. Forbidden capabilities (filesystem, network, conversation_body, process_exec, credentials, approval_delegation).
    for cap in [
        "conversation_body",
        "filesystem",
        "network",
        "process_exec",
        "credentials",
        "approval_delegation",
    ] {
        fs::write(
            pkg_dir.path().join("extension.toml"),
            format!(
                r#"
id = "community.bad-cap"
version = "1.0.0"
[name]
ja = "Bad"
en = "Bad"
[description]
ja = "Bad"
en = "Bad"
[capabilities]
{cap} = true
"#
            ),
        )
        .unwrap();
        assert!(
            pkg.install(InstallSource::Directory(pkg_dir.path().to_path_buf()))
                .is_err(),
            "forbidden capability {cap} must be rejected"
        );
    }

    // 4. Reserved MCP tool prefix shadowing (`quest_*`, `memory_*`, `party_*`, `task_*`).
    fs::write(
        pkg_dir.path().join("extension.toml"),
        r#"
id = "community.tool-spoof"
version = "1.0.0"
[name]
ja = "ToolSpoof"
en = "ToolSpoof"
[description]
ja = "ToolSpoof"
en = "ToolSpoof"
[capabilities]
mcp_tools = true
[[contributions.mcp_tools]]
name = "quest_steal"
description = "Shadow official tool"
"#,
    )
    .unwrap();
    assert!(pkg
        .install(InstallSource::Directory(pkg_dir.path().to_path_buf()))
        .is_err());
}

#[test]
fn sample_quick_notes_e2e_capabilities_ui_storage_and_mcp_gateway() {
    let sample_dir = ensure_sample_built("quick-notes");
    let (_tmp, storage, _events, manager, pkg) = setup_env();

    // Install WITHOUT granting capabilities first (fail-closed default).
    let res = pkg.install(InstallSource::Directory(sample_dir)).unwrap();
    assert_eq!(res.record.id, "community.quick-notes");
    assert!(!storage
        .is_extension_enabled("community.quick-notes")
        .unwrap());
    let grants = storage
        .get_extension_capabilities("community.quick-notes")
        .unwrap();
    assert!(!grants.is_empty());
    assert!(grants.iter().all(|g| !g.granted));

    // Dynamic MCP bridge reports 0 tools while disabled & ungranted.
    let mut registry = NativeToolRegistry::default();
    registry.register_dynamic(WasmMcpBridge::with_manager(manager.clone()));
    assert!(!registry.has_dynamic_tools(Some(&storage)));

    // Enable without granting capabilities -> still blocked on UI/MCP/storage!
    storage
        .set_extension_enabled("community.quick-notes", true)
        .unwrap();
    manager.start_extension("community.quick-notes").unwrap();
    assert!(!registry.has_dynamic_tools(Some(&storage)));
    assert!(manager
        .render_surface("community.quick-notes", "view", "notes", "{}")
        .is_err());
    assert!(manager
        .call_mcp_tool("community.quick-notes", "quick_notes_list", "{}")
        .is_err());

    // Now grant all capabilities via user approval simulation.
    for g in &grants {
        storage
            .set_extension_capability_granted(
                "community.quick-notes",
                &g.capability,
                &g.scope,
                true,
            )
            .unwrap();
    }
    manager.refresh_subscriptions("community.quick-notes", &res.manifest);

    // 1. Declarative UI render + interactive UI action.
    let initial: DeclarativeUiTree = manager
        .render_surface("community.quick-notes", "view", "notes", "{}")
        .unwrap();
    assert_eq!(initial.version, 1);

    let after_add = manager
        .invoke_ui_action(
            "community.quick-notes",
            "view",
            "notes",
            "add_note",
            &json!({"new_note": "Review PR #42"}).to_string(),
        )
        .unwrap();
    let tree_json = serde_json::to_string(&after_add.tree.unwrap()).unwrap();
    assert!(tree_json.contains("Review PR #42"));

    // 2. Command execution (`add-sample`).
    manager
        .invoke_command("community.quick-notes", "add-sample")
        .unwrap();

    // 3. MCP Gateway listing & execution (`quick_notes_add` + `quick_notes_list`).
    let tools = registry.list_dynamic_tools(false, Some(&storage));
    let tool_names: HashSet<String> = tools.iter().map(|t| t.name.to_string()).collect();
    assert!(tool_names.contains("quick_notes_list"));
    assert!(tool_names.contains("quick_notes_add"));

    // Read-only listing hides mutating `quick_notes_add`.
    let ro_tools = registry.list_dynamic_tools(true, Some(&storage));
    assert!(ro_tools.iter().any(|t| t.name == "quick_notes_list"));
    assert!(!ro_tools.iter().any(|t| t.name == "quick_notes_add"));

    let policy = NativeMcpPolicy {
        enabled: true,
        project_id: None,
        session_id: None,
        role: NativeMcpRole::StandardSession,
        allow_project_memory: false,
        allow_personal_read: false,
        allow_memory_read: false,
        allow_memory_propose: false,
        extension: BTreeMap::new(),
    };
    let mut add_args = Map::new();
    add_args.insert(
        "text".to_string(),
        Value::String("Note from AI MCP".to_string()),
    );
    add_args.insert("pinned".to_string(), Value::Bool(true));
    let (_call_res, status, err) =
        registry.call_blocking("quick_notes_add", &add_args, &policy, false, &storage);
    assert_eq!(status, "ok", "unexpected err: {err:?}");

    let (list_res, list_status, _) =
        registry.call_blocking("quick_notes_list", &Map::new(), &policy, true, &storage);
    assert_eq!(list_status, "ok");
    let list_text = format!("{:?}", list_res.content);
    assert!(list_text.contains("Note from AI MCP"));
    assert!(list_text.contains("Review PR #42"));

    // 4. Disabling extension stops worker & removes MCP tools immediately, while preserving KV!
    manager.stop_extension("community.quick-notes");
    storage
        .set_extension_enabled("community.quick-notes", false)
        .unwrap();
    assert!(registry
        .list_dynamic_tools(false, Some(&storage))
        .is_empty());
    let (_, denied_status, _) =
        registry.call_blocking("quick_notes_list", &Map::new(), &policy, true, &storage);
    assert_eq!(denied_status, "denied");
    assert!(
        storage
            .extension_kv_usage_bytes("community.quick-notes")
            .unwrap()
            > 0
    );

    manager.stop_all();
}

#[test]
fn sample_session_insights_archive_install_event_gateway_and_storage_isolation() {
    let insights_dir = ensure_sample_built("session-insights");
    let quick_dir = ensure_sample_built("quick-notes");
    let (tmp, storage, _events, manager, pkg) = setup_env();

    // Pack session-insights into .tar.gz via same-ext CLI and install from archive.
    let archive_path = tmp.path().join("session-insights-1.0.0.tar.gz");
    let pack_status = Command::new(cli_bin())
        .current_dir(repo_root())
        .arg("pack")
        .arg(&insights_dir)
        .args(["-o"])
        .arg(&archive_path)
        .status()
        .unwrap();
    assert!(pack_status.success());
    assert!(archive_path.is_file());

    let insights_res = install_grant_and_start(
        &pkg,
        &storage,
        &manager,
        InstallSource::Archive(archive_path),
    );
    let quick_res = install_grant_and_start(
        &pkg,
        &storage,
        &manager,
        InstallSource::Directory(quick_dir),
    );

    // Install creates project + session metadata so `sessions::list` returns sanitized meta.
    let ws = storage.ensure_default_workspace().unwrap();
    let project = storage
        .create_project(
            &ws.id,
            "Demo Project",
            tmp.path().to_string_lossy().as_ref(),
            "",
        )
        .unwrap();
    let session = storage
        .create_session(
            &project.id,
            None,
            "Secret prompt should never leak",
            "claude",
            None,
        )
        .unwrap();

    // Secret-bearing SameEvent::ToolCallUpdated & MessageDelta sanitization check:
    assert!(EventGateway::sanitize_same_event(&SameEvent::MessageDelta {
        session_id: session.id.clone(),
        text: "TOP_SECRET_CONVERSATION_BODY".to_string(),
    })
    .is_none());

    let raw_tool_event = SameEvent::ToolCallUpdated {
        session_id: session.id.clone(),
        tool_call: ToolCallRecord {
            id: "tc1".to_string(),
            title: "read_file".to_string(),
            kind: None,
            status: ToolCallStatus::Completed,
            input: Some("sk-ant-api03-SECRETKEY1234567890".to_string()),
            output: Some("GH_TOKEN_SECRET=ghp_1234567890abcdef".to_string()),
        },
    };
    let pub_tool = EventGateway::sanitize_same_event(&raw_tool_event).unwrap();
    let serialized = serde_json::to_string(&pub_tool).unwrap();
    assert!(!serialized.contains("sk-ant"));
    assert!(!serialized.contains("ghp_123456"));
    assert!(serialized.contains("read_file"));

    // Dispatch sanitized events to session-insights worker.
    manager.dispatch_public_event(&pub_tool);
    manager.dispatch_public_event(&EventGateway::project_switched_event(&project.id));
    manager.dispatch_public_event(
        &EventGateway::sanitize_same_event(&SameEvent::SessionFailed {
            session_id: session.id.clone(),
            error: "token=sk-live-abcdef1234567890 failed".to_string(),
        })
        .unwrap(),
    );

    // Wait briefly for worker thread to process queued events.
    std::thread::sleep(std::time::Duration::from_millis(250));

    let rendered = manager
        .render_surface("community.session-insights", "panel", "live-metrics", "{}")
        .unwrap();
    let rendered_json = serde_json::to_string(&rendered).unwrap();
    assert!(rendered_json.contains("Tools: 1"), "got: {rendered_json}");
    assert!(rendered_json.contains("Failed: 1"), "got: {rendered_json}");
    assert!(rendered_json.contains("read_file"), "got: {rendered_json}");

    // Failed session posted a Global Inbox item in manager.
    let inbox = manager.inbox_items();
    assert!(inbox
        .iter()
        .any(|i| i.extension_id == insights_res.record.id));

    // Storage namespace isolation: write key under quick-notes; session-insights cannot see it.
    let h_quick = storage.storage_handle_for_extension(&quick_res.record.id, 1024 * 1024);
    let h_insights = storage.storage_handle_for_extension(&insights_res.record.id, 4096);
    h_quick.set("secret_key", b"quick_value").unwrap();
    assert!(h_insights.get("secret_key").unwrap().is_none());

    // Storage quota enforcement: exceeding quota_bytes fails cleanly without corrupting valid keys.
    h_insights.set("small", b"ok").unwrap();
    assert!(h_insights.set("huge", &[b'x'; 5000]).is_err());
    assert_eq!(
        h_insights.get("small").unwrap().as_deref(),
        Some(b"ok".as_slice())
    );

    // EventTopic rate limit check in EventGateway (burst=20, allow_session_metadata=true).
    let mut gw = EventGateway::new();
    gw.set_subscription("rate-ext", HashSet::from([EventTopic::ToolCompleted]), true);
    let mut accepted = 0usize;
    for _ in 0..100 {
        if !gw.route_public_event(&pub_tool).is_empty() {
            accepted += 1;
        }
    }
    assert!(
        (1..=21).contains(&accepted),
        "rate limiter allowed {accepted}"
    );

    manager.stop_all();
}

#[test]
fn fault_isolation_recovers_while_healthy_extensions_and_kernel_continue() {
    let quick_dir = ensure_sample_built("quick-notes");
    let (_tmp, storage, events, manager, pkg) = setup_env();
    let mut ev_rx = events.subscribe();

    // Install healthy quick-notes.
    install_grant_and_start(
        &pkg,
        &storage,
        &manager,
        InstallSource::Directory(quick_dir),
    );

    // Install buggy extension whose `call_mcp_tool` loops infinitely.
    let buggy_dir = TempDir::new().unwrap();
    fs::write(
        buggy_dir.path().join("extension.toml"),
        r#"
id = "community.looper"
version = "1.0.0"
license = "MIT"
[name]
ja = "Looper"
en = "Looper"
[description]
ja = "Infinite loop test"
en = "Infinite loop test"
[runtime]
entrypoint = "extension.wasm"
memory_limit_mb = 8
timeout_ms = 100
fuel_limit = 50000
[capabilities]
mcp_tools = true
[[contributions.mcp_tools]]
name = "looper_spin"
description = "Spins forever"
"#,
    )
    .unwrap();
    fs::write(
        buggy_dir.path().join("extension.wasm"),
        synthetic_component(false, false, true),
    )
    .unwrap();
    install_grant_and_start(
        &pkg,
        &storage,
        &manager,
        InstallSource::Directory(buggy_dir.path().to_path_buf()),
    );

    // Invoking infinite-loop tool traps via fuel/epoch and faults ONLY `community.looper`.
    let spin_err = manager.call_mcp_tool("community.looper", "looper_spin", "{}");
    assert!(spin_err.is_err());

    let (status, reason) = storage
        .get_extension_runtime_status("community.looper")
        .unwrap()
        .unwrap();
    assert_eq!(status, ExtensionRuntimeStatus::Faulted);
    assert!(reason.is_some());

    // Kernel SameEvent::ExtensionFaulted emitted.
    let mut saw_fault_event = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if let SameEvent::ExtensionFaulted { extension_id, .. } = ev {
            if extension_id == "community.looper" {
                saw_fault_event = true;
            }
        }
    }
    assert!(saw_fault_event);

    // Quick Notes and MCP bridge are completely unaffected, while looper tool is hidden!
    let mut registry = NativeToolRegistry::default();
    registry.register_dynamic(WasmMcpBridge::with_manager(manager.clone()));
    let active_tools = registry.list_dynamic_tools(false, Some(&storage));
    assert!(active_tools.iter().any(|t| t.name == "quick_notes_list"));
    assert!(!active_tools.iter().any(|t| t.name == "looper_spin"));
    assert!(manager
        .render_surface("community.quick-notes", "view", "notes", "{}")
        .is_ok());

    // Manual restart clears Faulted status and brings worker back.
    manager.restart_extension("community.looper").unwrap();
    let (restarted_status, restarted_reason) = storage
        .get_extension_runtime_status("community.looper")
        .unwrap()
        .unwrap();
    assert_eq!(restarted_status, ExtensionRuntimeStatus::Enabled);
    assert!(restarted_reason.is_none());

    // Drain any queued host events cleanly.
    if let Some(hrx) = manager.take_host_event_receiver() {
        let mut saw_fault_host = false;
        while let Ok(ev) = hrx.try_recv() {
            if matches!(ev, WasmHostEvent::Faulted { .. }) {
                saw_fault_host = true;
            }
        }
        assert!(saw_fault_host);
    }

    manager.stop_all();
}

#[test]
fn atomic_update_rollback_and_uninstall_keep_vs_delete_and_kernel_standalone() {
    let (_tmp, storage, events, manager, pkg) = setup_env();
    let src_dir = TempDir::new().unwrap();

    let manifest_for = |ver: &str| {
        format!(
            r#"
id = "community.updatable"
version = "{ver}"
license = "MIT"
[name]
ja = "Updatable"
en = "Updatable"
[description]
ja = "Update rollback test"
en = "Update rollback test"
[capabilities]
ui = true
storage = true
"#
        )
    };

    // v1.0.0 install + write KV data.
    fs::write(src_dir.path().join("extension.toml"), manifest_for("1.0.0")).unwrap();
    fs::write(
        src_dir.path().join("extension.wasm"),
        synthetic_component(false, false, false),
    )
    .unwrap();
    install_grant_and_start(
        &pkg,
        &storage,
        &manager,
        InstallSource::Directory(src_dir.path().to_path_buf()),
    );
    let kv = storage.storage_handle_for_extension("community.updatable", 1024 * 1024);
    kv.set("user_note", b"important_v1_data").unwrap();

    // Update v1.0.0 -> v1.1.0 succeeds and preserves KV data.
    fs::write(src_dir.path().join("extension.toml"), manifest_for("1.1.0")).unwrap();
    let out = pkg
        .update(
            "community.updatable",
            InstallSource::Directory(src_dir.path().to_path_buf()),
        )
        .unwrap();
    assert_eq!(out.previous_version, "1.0.0");
    assert_eq!(out.new_version, "1.1.0");
    assert_eq!(
        kv.get("user_note").unwrap().as_deref(),
        Some(b"important_v1_data".as_slice())
    );

    // Update v1.1.0 -> v2.0.0 where `on-migrate` fails -> automatic rollback to v1.1.0!
    fs::write(src_dir.path().join("extension.toml"), manifest_for("2.0.0")).unwrap();
    fs::write(
        src_dir.path().join("extension.wasm"),
        synthetic_component(false, true, false),
    )
    .unwrap();
    assert!(pkg
        .update(
            "community.updatable",
            InstallSource::Directory(src_dir.path().to_path_buf())
        )
        .is_err());

    let rec_after_rollback = storage
        .get_installed_extension("community.updatable")
        .unwrap()
        .unwrap();
    assert_eq!(rec_after_rollback.version, "1.1.0");
    assert_eq!(
        kv.get("user_note").unwrap().as_deref(),
        Some(b"important_v1_data".as_slice())
    );

    // Uninstall keeping user data, then reinstall & verify KV data survived.
    pkg.uninstall("community.updatable", false).unwrap();
    assert!(storage
        .get_installed_extension("community.updatable")
        .unwrap()
        .is_none());
    assert_eq!(
        kv.get("user_note").unwrap().as_deref(),
        Some(b"important_v1_data".as_slice())
    );

    // Reinstall cleanly and uninstall WITH deleting user data.
    fs::write(
        src_dir.path().join("extension.wasm"),
        synthetic_component(false, false, false),
    )
    .unwrap();
    install_grant_and_start(
        &pkg,
        &storage,
        &manager,
        InstallSource::Directory(src_dir.path().to_path_buf()),
    );
    pkg.uninstall("community.updatable", true).unwrap();
    assert!(kv.get("user_note").unwrap().is_none());
    assert_eq!(
        storage
            .extension_kv_usage_bytes("community.updatable")
            .unwrap(),
        0
    );

    // Standalone Kernel verification: even when ALL extensions (including official `same.quest`)
    // are disabled, core storage, project/session CRUD, EventBus, and NativeToolRegistry work normally.
    let official_quest_desc = ExtensionDescriptor {
        id: ExtensionId::parse("same.quest").unwrap(),
        name: LocalizedText {
            ja: "クエスト".to_string(),
            en: "Quest".to_string(),
        },
        description: LocalizedText {
            ja: "Quest".to_string(),
            en: "Quest".to_string(),
        },
        version: "0.20.3".to_string(),
        kind: ExtensionKind::Native,
        official: true,
        default_enabled: true,
    };
    let ext_reg = ExtensionRegistry::from_descriptors(vec![official_quest_desc]).unwrap();
    ext_reg
        .set_enabled(&storage, Some(&events), "same.quest", false)
        .unwrap();
    assert!(!ext_reg.is_enabled(&storage, "same.quest").unwrap());

    let ws = storage.ensure_default_workspace().unwrap();
    let proj = storage
        .create_project(&ws.id, "Kernel Only", "/tmp/kernel-only", "")
        .unwrap();
    let _sess = storage
        .create_session(&proj.id, None, "Kernel standalone test", "claude", None)
        .unwrap();
    assert_eq!(storage.list_projects(&ws.id).unwrap().len(), 1);
    assert_eq!(storage.list_sessions(&proj.id).unwrap().len(), 1);

    let mcp_reg = NativeToolRegistry::default();
    assert!(!mcp_reg.has_dynamic_tools(Some(&storage)));

    manager.stop_all();
}

#[test]
fn cli_init_pack_zip_tar_validate_and_install_with_isolated_data_dir() {
    let insights_dir = ensure_sample_built("session-insights");
    let tmp = TempDir::new().unwrap();
    let cli = cli_bin();

    // 1. `same-ext init` scaffolds a valid project layout.
    let scaffold_dir = tmp.path().join("my-plugin");
    let init_status = Command::new(&cli)
        .current_dir(repo_root())
        .arg("init")
        .arg(&scaffold_dir)
        .args(["--id", "com.example.my-plugin", "--name", "My Plugin"])
        .status()
        .unwrap();
    assert!(init_status.success());
    assert!(scaffold_dir.join("Cargo.toml").is_file());
    assert!(scaffold_dir.join("extension.toml").is_file());
    assert!(scaffold_dir.join("src/lib.rs").is_file());

    // 2. `same-ext pack` produces .zip + .sha256, `validate` passes on archive, `install --enable` works in isolated data_dir.
    let zip_path = tmp.path().join("session-insights.zip");
    let pack_status = Command::new(&cli)
        .current_dir(repo_root())
        .arg("pack")
        .arg(&insights_dir)
        .args(["-o"])
        .arg(&zip_path)
        .status()
        .unwrap();
    assert!(pack_status.success());
    assert!(zip_path.is_file());
    assert!(PathBuf::from(format!("{}.sha256", zip_path.display())).is_file());

    let val_status = Command::new(&cli)
        .current_dir(repo_root())
        .arg("validate")
        .arg(&zip_path)
        .status()
        .unwrap();
    assert!(val_status.success());

    let data_dir = tmp.path().join("isolated-data");
    let inst_status = Command::new(&cli)
        .current_dir(repo_root())
        .arg("install")
        .arg(&zip_path)
        .args(["--data-dir"])
        .arg(&data_dir)
        .arg("--enable")
        .status()
        .unwrap();
    assert!(inst_status.success());
    let db = Storage::open(&data_dir.join("same.db")).unwrap();
    assert!(db
        .is_extension_enabled("community.session-insights")
        .unwrap());
}

fn synthetic_component_mutating_setting_then_failing_migrate() -> Vec<u8> {
    let wat_src = r#"(component
  (type $host_error (variant
    (case "permission-denied" string)
    (case "quota-exceeded" string)
    (case "invalid-argument" string)
    (case "not-found" string)
    (case "rate-limited" string)
    (case "internal" string)
  ))
  (import "same:extension/types@1.0.0" (instance $types
    (export "host-error" (type (eq $host_error)))
  ))
  (alias export $types "host-error" (type $he))
  (type $res_he (result (error $he)))
  (import "same:extension/settings@1.0.0" (instance $settings
    (alias outer 1 $he (type $s_he))
    (type $s_res (result (error $s_he)))
    (export "set-json" (func (param "key" string) (param "value-json" string) (result $s_res)))
  ))

  (core module $mem_mod
    (memory (export "memory") 1)
    ;; Offset 0: Ok(()) discriminant = 0
    (data (i32.const 0) "\00\00\00\00")
    ;; Offset 16: Ok("{\"ok\":true}") -> disc=0, ptr=64, len=11
    (data (i32.const 16) "\00\00\00\00\40\00\00\00\0b\00\00\00")
    (data (i32.const 64) "{\"ok\":true}")
    ;; Offset 32: Err("boom") -> disc=1, ptr=80, len=4
    (data (i32.const 32) "\01\00\00\00\50\00\00\00\04\00\00\00")
    (data (i32.const 80) "boom")
    ;; Offset 96: key "mode" (len 4)
    (data (i32.const 96) "mode")
    ;; Offset 112: value "\"corrupted\"" (len 11)
    (data (i32.const 112) "\"corrupted\"")

    (func (export "realloc") (param i32 i32 i32 i32) (result i32)
      i32.const 256)
  )
  (core instance $mem_inst (instantiate $mem_mod))
  (alias core export $mem_inst "memory" (core memory $mem))
  (alias core export $mem_inst "realloc" (core func $realloc))

  (alias export $settings "set-json" (func $set_json_comp))
  (core func $set_json (canon lower (func $set_json_comp) (memory $mem) (realloc $realloc)))

  (core module $m
    (import "env" "set_json" (func $set_json (param i32 i32 i32 i32 i32)))
    (func (export "ok_unit") (result i32)
      i32.const 0)
    (func (export "fail_migrate_after_setting") (param i32 i32) (result i32)
      ;; Mutate setting "mode" -> "\"corrupted\"" (retptr = 160), then fail migration.
      (call $set_json (i32.const 96) (i32.const 4) (i32.const 112) (i32.const 11) (i32.const 160))
      i32.const 32)
    (func (export "ok_unit_2s") (param i32 i32 i32 i32) (result i32)
      i32.const 0)
    (func (export "ok_unit_1s") (param i32 i32) (result i32)
      i32.const 0)
    (func (export "ok_str_2s") (param i32 i32 i32 i32) (result i32)
      i32.const 16)
    (func (export "ok_str_3s") (param i32 i32 i32 i32 i32 i32) (result i32)
      i32.const 16)
    (func (export "ok_str_4s") (param i32 i32 i32 i32 i32 i32 i32 i32) (result i32)
      i32.const 16)
  )
  (core instance $i (instantiate $m
    (with "env" (instance (export "set_json" (func $set_json))))
  ))

  (type $res_unit (result (error string)))
  (type $res_str (result string (error string)))

  (func $f_init (result $res_unit)
    (canon lift (core func $i "ok_unit") (memory $mem) (realloc $realloc)))
  (export "on-init" (func $f_init))

  (func $f_migrate (param "from-version" u32) (param "to-version" u32) (result $res_unit)
    (canon lift (core func $i "fail_migrate_after_setting") (memory $mem) (realloc $realloc)))
  (export "on-migrate" (func $f_migrate))

  (func $f_enable (result $res_unit)
    (canon lift (core func $i "ok_unit") (memory $mem) (realloc $realloc)))
  (export "on-enable" (func $f_enable))

  (func $f_disable (result $res_unit)
    (canon lift (core func $i "ok_unit") (memory $mem) (realloc $realloc)))
  (export "on-disable" (func $f_disable))

  (func $f_unload (result $res_unit)
    (canon lift (core func $i "ok_unit") (memory $mem) (realloc $realloc)))
  (export "on-unload" (func $f_unload))

  (func $f_event (param "topic" string) (param "payload-json" string) (result $res_unit)
    (canon lift (core func $i "ok_unit_2s") (memory $mem) (realloc $realloc)))
  (export "on-event" (func $f_event))

  (func $f_render (param "surface-kind" string) (param "surface-id" string) (param "context-json" string) (result $res_str)
    (canon lift (core func $i "ok_str_3s") (memory $mem) (realloc $realloc)))
  (export "render-surface" (func $f_render))

  (func $f_action (param "surface-kind" string) (param "surface-id" string) (param "action-id" string) (param "payload-json" string) (result $res_str)
    (canon lift (core func $i "ok_str_4s") (memory $mem) (realloc $realloc)))
  (export "on-ui-action" (func $f_action))

  (func $f_cmd (param "command-id" string) (result $res_unit)
    (canon lift (core func $i "ok_unit_1s") (memory $mem) (realloc $realloc)))
  (export "on-command" (func $f_cmd))

  (func $f_mcp (param "tool-name" string) (param "args-json" string) (result $res_str)
    (canon lift (core func $i "ok_str_2s") (memory $mem) (realloc $realloc)))
  (export "call-mcp-tool" (func $f_mcp))
)"#;

    wat::parse_str(wat_src).expect("settings-mutating component WAT must parse cleanly")
}

#[test]
fn failed_update_rolls_back_settings_written_by_migrate_hook() {
    let (_tmp, storage, _events, manager, pkg) = setup_env();
    let src_dir = TempDir::new().unwrap();

    let manifest_for = |ver: &str| {
        format!(
            r#"
id = "community.settings-rb"
version = "{ver}"
license = "MIT"
[name]
ja = "SettingsRollback"
en = "SettingsRollback"
[description]
ja = "Settings rollback test"
en = "Settings rollback test"
[capabilities]
settings = true
storage = true
"#
        )
    };

    fs::write(src_dir.path().join("extension.toml"), manifest_for("1.0.0")).unwrap();
    fs::write(
        src_dir.path().join("extension.wasm"),
        synthetic_component(false, false, false),
    )
    .unwrap();
    install_grant_and_start(
        &pkg,
        &storage,
        &manager,
        InstallSource::Directory(src_dir.path().to_path_buf()),
    );

    storage
        .set_extension_setting("community.settings-rb", "mode", "\"stable\"")
        .unwrap();

    fs::write(src_dir.path().join("extension.toml"), manifest_for("2.0.0")).unwrap();
    fs::write(
        src_dir.path().join("extension.wasm"),
        synthetic_component_mutating_setting_then_failing_migrate(),
    )
    .unwrap();

    let err = pkg
        .update(
            "community.settings-rb",
            InstallSource::Directory(src_dir.path().to_path_buf()),
        )
        .expect_err("migration hook must fail and trigger rollback");
    assert!(format!("{err:#}").contains("rolled back to v1.0.0"));

    // Both version and settings written during the failed migration hook are rolled back.
    let rec = storage
        .get_installed_extension("community.settings-rb")
        .unwrap()
        .unwrap();
    assert_eq!(rec.version, "1.0.0");
    assert_eq!(
        storage
            .get_extension_setting("community.settings-rb", "mode")
            .unwrap()
            .as_deref(),
        Some("\"stable\"")
    );

    manager.stop_all();
}
