use crate::host::{
    make_component_linker, make_wasm_engine, ActiveContextSnapshot, EpochTicker, HostSideEffect,
    HostState, SameExtension, WasmInboxItem, MAX_RESPONSE_BYTES,
};
use anyhow::{anyhow, bail, Context, Result};
use same_core::{EventBus, EventGateway, InstalledExtensionRecord, SameEvent, Storage};
use same_ext_api::{
    ChatInlineActionContext, ChatInlineRenderContext, DeclarativeUiTree, ExtensionLogLevel,
    ExtensionManifest, ExtensionRuntimeStatus, PublicExtensionEvent, UiActionResponse,
    CHAT_INLINE_SURFACE_KIND,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, Mutex, RwLock,
};
use std::time::Duration;
use wasmtime::component::Component;
use wasmtime::{Engine, Store, Trap};

const WORKER_QUEUE_CAPACITY: usize = 64;
const WORKER_CALL_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub enum WasmHostEvent {
    Notify {
        extension_id: String,
        level: String,
        title: String,
        body: String,
    },
    OpenView {
        extension_id: String,
        view_id: String,
    },
    OpenSettings {
        extension_id: String,
    },
    UiDirty {
        extension_id: String,
    },
    InboxChanged,
    Faulted {
        extension_id: String,
        reason: String,
    },
}

enum WorkerCmd {
    CallEvent {
        topic: String,
        payload_json: String,
    },
    RenderSurface {
        surface_kind: String,
        surface_id: String,
        context_json: String,
        reply: mpsc::SyncSender<Result<DeclarativeUiTree>>,
    },
    UiAction {
        surface_kind: String,
        surface_id: String,
        action_id: String,
        payload_json: String,
        reply: mpsc::SyncSender<Result<UiActionResponse>>,
    },
    Command {
        command_id: String,
        reply: mpsc::SyncSender<Result<()>>,
    },
    CallMcpTool {
        tool_name: String,
        args_json: String,
        reply: mpsc::SyncSender<Result<String>>,
    },
    Shutdown {
        reply: mpsc::SyncSender<()>,
    },
}

struct WorkerHandle {
    tx: mpsc::SyncSender<WorkerCmd>,
    join: Option<std::thread::JoinHandle<()>>,
    stop_flag: Arc<AtomicBool>,
}

#[derive(Clone)]
pub struct WasmExtensionManager {
    storage: Arc<Storage>,
    events: EventBus,
    engine: Engine,
    ticker: Arc<EpochTicker>,
    active_context: Arc<RwLock<ActiveContextSnapshot>>,
    workers: Arc<Mutex<HashMap<String, WorkerHandle>>>,
    gateway: Arc<Mutex<EventGateway>>,
    inbox_items: Arc<Mutex<HashMap<String, Vec<WasmInboxItem>>>>,
    host_tx: mpsc::Sender<WasmHostEvent>,
    host_rx: Arc<Mutex<Option<mpsc::Receiver<WasmHostEvent>>>>,
}

impl WasmExtensionManager {
    pub fn new(storage: Arc<Storage>, events: EventBus) -> Result<Self> {
        let engine = make_wasm_engine()?;
        let ticker = Arc::new(EpochTicker::new(engine.clone()));
        let (host_tx, host_rx) = mpsc::channel();
        Ok(Self {
            storage,
            events,
            engine,
            ticker,
            active_context: Arc::new(RwLock::new(ActiveContextSnapshot {
                project_id: None,
                session_id: None,
                language: "ja".to_string(),
                theme_mode: "dark".to_string(),
            })),
            workers: Arc::new(Mutex::new(HashMap::new())),
            gateway: Arc::new(Mutex::new(EventGateway::new())),
            inbox_items: Arc::new(Mutex::new(HashMap::new())),
            host_tx,
            host_rx: Arc::new(Mutex::new(Some(host_rx))),
        })
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    pub fn storage(&self) -> &Arc<Storage> {
        &self.storage
    }

    pub fn take_host_event_receiver(&self) -> Option<mpsc::Receiver<WasmHostEvent>> {
        self.host_rx.lock().unwrap().take()
    }

    pub fn set_active_context(&self, snap: ActiveContextSnapshot) {
        *self.active_context.write().unwrap() = snap;
    }

    pub fn inbox_items(&self) -> Vec<WasmInboxItem> {
        let guard = self.inbox_items.lock().unwrap();
        let mut out: Vec<WasmInboxItem> = guard.values().flatten().cloned().collect();
        out.sort_by(|a, b| a.extension_id.cmp(&b.extension_id).then(a.id.cmp(&b.id)));
        out
    }

    /// Loads manifests for all installed WASM extensions from SQLite.
    pub fn list_installed_manifests(&self) -> Vec<(InstalledExtensionRecord, ExtensionManifest)> {
        let Ok(records) = self.storage.list_installed_extensions() else {
            return Vec::new();
        };
        records
            .into_iter()
            .filter_map(|rec| {
                ExtensionManifest::from_third_party_toml_str(&rec.manifest_toml)
                    .ok()
                    .map(|m| (rec, m))
            })
            .collect()
    }

    /// Lists manifests of currently enabled, non-faulted WASM extensions.
    pub fn list_active_manifests(&self) -> Vec<ExtensionManifest> {
        self.list_installed_manifests()
            .into_iter()
            .filter(|(rec, _)| {
                rec.runtime_status != ExtensionRuntimeStatus::Faulted
                    && self.storage.is_extension_enabled(&rec.id).unwrap_or(false)
            })
            .map(|(_, m)| m)
            .collect()
    }

    pub fn start_all_enabled(&self) {
        for (rec, _) in self.list_installed_manifests() {
            if rec.runtime_status != ExtensionRuntimeStatus::Faulted
                && self.storage.is_extension_enabled(&rec.id).unwrap_or(false)
            {
                if let Err(err) = self.start_extension(&rec.id) {
                    tracing::warn!(extension_id = %rec.id, "Failed to start WASM extension: {err:#}");
                }
            }
        }
    }

    pub fn refresh_subscriptions(&self, id: &str, manifest: &ExtensionManifest) {
        let enabled = self.storage.is_extension_enabled(id).unwrap_or(false);
        let not_faulted = self
            .storage
            .get_extension_runtime_status(id)
            .ok()
            .flatten()
            .is_some_and(|(st, _)| st != ExtensionRuntimeStatus::Faulted);
        let mut gw = self.gateway.lock().unwrap();
        if !enabled || !not_faulted {
            gw.remove_subscription(id);
            return;
        }
        let mut topics = HashSet::new();
        for topic in manifest.parsed_event_topics() {
            if self
                .storage
                .has_extension_capability(id, "events", topic.as_str())
                .unwrap_or(false)
            {
                topics.insert(topic);
            }
        }
        if topics.is_empty() {
            gw.remove_subscription(id);
            return;
        }
        let allow_meta = self
            .storage
            .has_extension_capability(id, "session_metadata", "")
            .unwrap_or(false);
        gw.set_subscription(id, topics, allow_meta);
    }

    pub fn start_extension(&self, id: &str) -> Result<()> {
        if self.workers.lock().unwrap().contains_key(id) {
            return Ok(());
        }
        let rec = self
            .storage
            .get_installed_extension(id)?
            .ok_or_else(|| anyhow!("extension '{id}' is not installed"))?;
        if rec.runtime_status == ExtensionRuntimeStatus::Faulted {
            bail!(
                "extension '{id}' is faulted ({}); restart it manually first",
                rec.fault_reason.as_deref().unwrap_or("unknown error")
            );
        }
        if !self.storage.is_extension_enabled(id)? {
            bail!("extension '{id}' is disabled");
        }
        let manifest = ExtensionManifest::from_third_party_toml_str(&rec.manifest_toml)?;
        let wasm_path = PathBuf::from(&rec.package_dir).join(&manifest.runtime.entrypoint);
        let wasm_bytes = std::fs::read(&wasm_path)
            .with_context(|| format!("failed to read WASM entrypoint {}", wasm_path.display()))?;
        let component = Component::from_binary(&self.engine, &wasm_bytes)
            .map_err(|e| anyhow!("failed to compile WASM component: {e:#}"))?;

        let (tx, rx) = mpsc::sync_channel::<WorkerCmd>(WORKER_QUEUE_CAPACITY);
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<()>>(1);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let worker_stop_flag = Arc::clone(&stop_flag);

        let engine = self.engine.clone();
        let ticker = Arc::clone(&self.ticker);
        let storage = Arc::clone(&self.storage);
        let events = self.events.clone();
        let active_ctx = Arc::clone(&self.active_context);
        let workers_map = Arc::clone(&self.workers);
        let gateway_map = Arc::clone(&self.gateway);
        let inbox_map = Arc::clone(&self.inbox_items);
        let host_tx = self.host_tx.clone();
        let ext_id = id.to_string();
        let manifest_for_worker = manifest.clone();

        let join = std::thread::Builder::new()
            .name(format!("same-ext-{id}"))
            .spawn(move || {
                run_extension_worker(
                    ext_id,
                    manifest_for_worker,
                    component,
                    engine,
                    ticker,
                    storage,
                    events,
                    active_ctx,
                    workers_map,
                    gateway_map,
                    inbox_map,
                    host_tx,
                    rx,
                    worker_stop_flag,
                    init_tx,
                );
            })
            .context("failed to spawn WASM worker thread")?;

        match init_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {
                self.workers.lock().unwrap().insert(
                    id.to_string(),
                    WorkerHandle {
                        tx,
                        join: Some(join),
                        stop_flag,
                    },
                );
                let _ = self.storage.set_extension_runtime_status(
                    id,
                    ExtensionRuntimeStatus::Enabled,
                    None,
                );
                self.refresh_subscriptions(id, &manifest);
                let _ = self.host_tx.send(WasmHostEvent::UiDirty {
                    extension_id: id.to_string(),
                });
                Ok(())
            }
            Ok(Err(err)) => {
                let _ = join.join();
                self.mark_faulted(id, &format!("{err:#}"));
                Err(err)
            }
            Err(_) => {
                self.mark_faulted(id, "extension initialization timed out");
                bail!("extension '{id}' initialization timed out");
            }
        }
    }

    pub fn stop_extension(&self, id: &str) {
        let handle = self.workers.lock().unwrap().remove(id);
        self.gateway.lock().unwrap().remove_subscription(id);
        if self.inbox_items.lock().unwrap().remove(id).is_some() {
            let _ = self.host_tx.send(WasmHostEvent::InboxChanged);
        }
        if let Some(WorkerHandle {
            tx,
            mut join,
            stop_flag,
        }) = handle
        {
            stop_flag.store(true, Ordering::Release);
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            let sent = tx.try_send(WorkerCmd::Shutdown { reply: reply_tx }).is_ok();
            // Always drop the sender before waiting/joining so rx.recv() unblocks even if the queue was full.
            drop(tx);
            if sent {
                let _ = reply_rx.recv_timeout(Duration::from_secs(2));
            }
            if let Some(join) = join.take() {
                let _ = join.join();
            }
        }
        let _ = self.host_tx.send(WasmHostEvent::UiDirty {
            extension_id: id.to_string(),
        });
    }

    pub fn restart_extension(&self, id: &str) -> Result<()> {
        self.stop_extension(id);
        self.storage
            .set_extension_runtime_status(id, ExtensionRuntimeStatus::Enabled, None)?;
        self.storage.set_extension_enabled(id, true)?;
        let _ = self.storage.append_extension_log(
            id,
            ExtensionLogLevel::Info,
            "Manual extension restart requested",
        );
        self.events.publish(SameEvent::ExtensionStateChanged {
            extension_id: id.to_string(),
            enabled: true,
        });
        self.start_extension(id)
    }

    pub fn stop_all(&self) {
        let ids: Vec<String> = self.workers.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.stop_extension(&id);
        }
    }

    pub fn dispatch_public_event(&self, event: &PublicExtensionEvent) {
        let targets = self.gateway.lock().unwrap().route_public_event(event);
        if targets.is_empty() {
            return;
        }
        let payload_json = match serde_json::to_string(event) {
            Ok(j) => j,
            Err(_) => return,
        };
        let topic = event.topic().as_str().to_string();
        let workers = self.workers.lock().unwrap();
        for (ext_id, _) in targets {
            if let Some(handle) = workers.get(&ext_id) {
                if handle
                    .tx
                    .try_send(WorkerCmd::CallEvent {
                        topic: topic.clone(),
                        payload_json: payload_json.clone(),
                    })
                    .is_err()
                {
                    let _ = self.storage.append_extension_log(
                        &ext_id,
                        ExtensionLogLevel::Warn,
                        "Dropped event because extension worker queue is full",
                    );
                }
            }
        }
    }

    pub fn render_surface(
        &self,
        extension_id: &str,
        surface_kind: &str,
        surface_id: &str,
        context_json: &str,
    ) -> Result<DeclarativeUiTree> {
        if surface_kind == CHAT_INLINE_SURFACE_KIND {
            ChatInlineRenderContext::from_json_str(context_json)?;
        }
        if !self
            .storage
            .has_extension_capability(extension_id, "ui", "")
            .unwrap_or(false)
        {
            bail!("UI capability is not granted to '{extension_id}'");
        }
        let tx = {
            let workers = self.workers.lock().unwrap();
            workers
                .get(extension_id)
                .map(|h| h.tx.clone())
                .ok_or_else(|| anyhow!("extension '{extension_id}' is not running"))?
        };
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        tx.try_send(WorkerCmd::RenderSurface {
            surface_kind: surface_kind.to_string(),
            surface_id: surface_id.to_string(),
            context_json: context_json.to_string(),
            reply: reply_tx,
        })
        .map_err(|_| anyhow!("extension '{extension_id}' worker queue is busy"))?;
        drop(tx);
        reply_rx
            .recv_timeout(WORKER_CALL_TIMEOUT)
            .map_err(|_| anyhow!("render-surface timed out for '{extension_id}'"))?
    }

    pub fn invoke_ui_action(
        &self,
        extension_id: &str,
        surface_kind: &str,
        surface_id: &str,
        action_id: &str,
        payload_json: &str,
    ) -> Result<UiActionResponse> {
        if surface_kind == CHAT_INLINE_SURFACE_KIND {
            ChatInlineActionContext::from_json_str(payload_json)?;
        }
        if !self
            .storage
            .has_extension_capability(extension_id, "ui", "")
            .unwrap_or(false)
        {
            bail!("UI capability is not granted to '{extension_id}'");
        }
        let tx = {
            let workers = self.workers.lock().unwrap();
            workers
                .get(extension_id)
                .map(|h| h.tx.clone())
                .ok_or_else(|| anyhow!("extension '{extension_id}' is not running"))?
        };
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        tx.try_send(WorkerCmd::UiAction {
            surface_kind: surface_kind.to_string(),
            surface_id: surface_id.to_string(),
            action_id: action_id.to_string(),
            payload_json: payload_json.to_string(),
            reply: reply_tx,
        })
        .map_err(|_| anyhow!("extension '{extension_id}' worker queue is busy"))?;
        drop(tx);
        reply_rx
            .recv_timeout(WORKER_CALL_TIMEOUT)
            .map_err(|_| anyhow!("on-ui-action timed out for '{extension_id}'"))?
    }

    pub fn invoke_command(&self, extension_id: &str, command_id: &str) -> Result<()> {
        if !self
            .storage
            .has_extension_capability(extension_id, "ui", "")
            .unwrap_or(false)
        {
            bail!("UI capability is not granted to '{extension_id}'");
        }
        let tx = {
            let workers = self.workers.lock().unwrap();
            workers
                .get(extension_id)
                .map(|h| h.tx.clone())
                .ok_or_else(|| anyhow!("extension '{extension_id}' is not running"))?
        };
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        tx.try_send(WorkerCmd::Command {
            command_id: command_id.to_string(),
            reply: reply_tx,
        })
        .map_err(|_| anyhow!("extension '{extension_id}' worker queue is busy"))?;
        drop(tx);
        reply_rx
            .recv_timeout(WORKER_CALL_TIMEOUT)
            .map_err(|_| anyhow!("on-command timed out for '{extension_id}'"))?
    }

    pub fn call_mcp_tool(
        &self,
        extension_id: &str,
        tool_name: &str,
        args_json: &str,
    ) -> Result<String> {
        let tx = {
            let workers = self.workers.lock().unwrap();
            workers.get(extension_id).map(|h| h.tx.clone())
        };
        if let Some(tx) = tx {
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            tx.try_send(WorkerCmd::CallMcpTool {
                tool_name: tool_name.to_string(),
                args_json: args_json.to_string(),
                reply: reply_tx,
            })
            .map_err(|_| anyhow!("extension '{extension_id}' worker queue is busy"))?;
            drop(tx);
            return reply_rx
                .recv_timeout(WORKER_CALL_TIMEOUT)
                .map_err(|_| anyhow!("call-mcp-tool timed out for '{extension_id}'"))?;
        }
        // Fallback for `same mcp serve` subprocess (where no GUI worker thread was spawned):
        // execute inside an isolated on-demand Store with full resource & capability enforcement.
        self.call_mcp_tool_oneshot(extension_id, tool_name, args_json)
    }

    pub fn call_mcp_tool_oneshot(
        &self,
        extension_id: &str,
        tool_name: &str,
        args_json: &str,
    ) -> Result<String> {
        let rec = self
            .storage
            .get_installed_extension(extension_id)?
            .ok_or_else(|| anyhow!("extension '{extension_id}' not found"))?;
        let manifest = ExtensionManifest::from_third_party_toml_str(&rec.manifest_toml)?;
        let wasm_path = PathBuf::from(&rec.package_dir).join(&manifest.runtime.entrypoint);
        let wasm_bytes = std::fs::read(&wasm_path)?;
        let component =
            Component::from_binary(&self.engine, &wasm_bytes).map_err(|e| anyhow!("{e:#}"))?;
        let linker = make_component_linker(&self.engine)?;
        let mut store = Store::new(
            &self.engine,
            HostState::new(
                manifest.clone(),
                Arc::clone(&self.storage),
                Arc::clone(&self.active_context),
            ),
        );
        store.limiter(|s| &mut s.limits);
        prepare_budget(&mut store, &manifest, &self.ticker)?;
        let _guard = self.ticker.enter_call();
        let instance = match SameExtension::instantiate(&mut store, &component, &linker) {
            Ok(inst) => inst,
            Err(err) => {
                let reason = format_wasm_error(&err);
                self.mark_faulted(extension_id, &reason);
                bail!("{reason}");
            }
        };
        let _ = instance.call_on_init(&mut store);
        prepare_budget(&mut store, &manifest, &self.ticker)?;
        store.data_mut().begin_call();
        match instance.call_call_mcp_tool(&mut store, tool_name, args_json) {
            Ok(Ok(out)) => {
                if out.len() > MAX_RESPONSE_BYTES {
                    bail!("MCP tool output exceeds {MAX_RESPONSE_BYTES} bytes");
                }
                Ok(out)
            }
            Ok(Err(guest_err)) => bail!("{guest_err}"),
            Err(trap_err) => {
                let reason = format_wasm_error(&trap_err);
                self.mark_faulted(extension_id, &reason);
                bail!("{reason}");
            }
        }
    }

    pub fn run_update_hooks(
        &self,
        manifest: &ExtensionManifest,
        wasm_bytes: &[u8],
        from_version: u32,
        to_version: u32,
    ) -> Result<()> {
        let component =
            Component::from_binary(&self.engine, wasm_bytes).map_err(|e| anyhow!("{e:#}"))?;
        let linker = make_component_linker(&self.engine)?;
        let mut store = Store::new(
            &self.engine,
            HostState::new(
                manifest.clone(),
                Arc::clone(&self.storage),
                Arc::clone(&self.active_context),
            ),
        );
        store.limiter(|s| &mut s.limits);
        prepare_budget(&mut store, manifest, &self.ticker)?;
        let _guard = self.ticker.enter_call();
        let instance = SameExtension::instantiate(&mut store, &component, &linker)
            .map_err(|e| anyhow!("{}", format_wasm_error(&e)))?;
        if to_version > from_version {
            prepare_budget(&mut store, manifest, &self.ticker)?;
            store.data_mut().begin_call();
            match instance.call_on_migrate(&mut store, from_version, to_version) {
                Ok(Ok(())) => {}
                Ok(Err(e)) => bail!("on-migrate failed: {e}"),
                Err(e) => bail!("on-migrate trapped: {}", format_wasm_error(&e)),
            }
        }
        prepare_budget(&mut store, manifest, &self.ticker)?;
        store.data_mut().begin_call();
        match instance.call_on_init(&mut store) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => bail!("on-init failed: {e}"),
            Err(e) => bail!("on-init trapped: {}", format_wasm_error(&e)),
        }
    }

    pub fn mark_faulted(&self, extension_id: &str, reason: &str) {
        self.gateway
            .lock()
            .unwrap()
            .remove_subscription(extension_id);
        if self
            .inbox_items
            .lock()
            .unwrap()
            .remove(extension_id)
            .is_some()
        {
            let _ = self.host_tx.send(WasmHostEvent::InboxChanged);
        }
        let _ = self.storage.set_extension_runtime_status(
            extension_id,
            ExtensionRuntimeStatus::Faulted,
            Some(reason),
        );
        let _ = self
            .storage
            .append_extension_log(extension_id, ExtensionLogLevel::Error, reason);
        self.events.publish(SameEvent::ExtensionFaulted {
            extension_id: extension_id.to_string(),
            reason: reason.to_string(),
        });
        let _ = self.host_tx.send(WasmHostEvent::Faulted {
            extension_id: extension_id.to_string(),
            reason: reason.to_string(),
        });
    }
}

fn prepare_budget(
    store: &mut Store<HostState>,
    manifest: &ExtensionManifest,
    _ticker: &EpochTicker,
) -> Result<()> {
    store
        .set_fuel(manifest.runtime.effective_fuel_limit())
        .map_err(|e| anyhow!("{e:#}"))?;
    let ticks = (manifest.runtime.effective_timeout_ms() / 10).max(2);
    store.set_epoch_deadline(ticks);
    Ok(())
}

fn format_wasm_error(err: &wasmtime::Error) -> String {
    if let Some(trap) = err.downcast_ref::<Trap>() {
        match trap {
            Trap::OutOfFuel => "execution aborted: instruction fuel budget exceeded".to_string(),
            Trap::Interrupt => "execution aborted: wall-clock timeout exceeded".to_string(),
            Trap::MemoryOutOfBounds => "execution aborted: memory out of bounds".to_string(),
            Trap::UnreachableCodeReached => {
                "execution aborted: guest panic / unreachable trap".to_string()
            }
            Trap::IntegerDivisionByZero => {
                "execution aborted: integer division by zero".to_string()
            }
            other => format!("WASM trap: {other:?}"),
        }
    } else {
        format!("{err:#}")
    }
}

#[allow(clippy::too_many_arguments)]
fn run_extension_worker(
    ext_id: String,
    manifest: ExtensionManifest,
    component: Component,
    engine: Engine,
    ticker: Arc<EpochTicker>,
    storage: Arc<Storage>,
    events: EventBus,
    active_ctx: Arc<RwLock<ActiveContextSnapshot>>,
    workers_map: Arc<Mutex<HashMap<String, WorkerHandle>>>,
    gateway_map: Arc<Mutex<EventGateway>>,
    inbox_map: Arc<Mutex<HashMap<String, Vec<WasmInboxItem>>>>,
    host_tx: mpsc::Sender<WasmHostEvent>,
    rx: mpsc::Receiver<WorkerCmd>,
    stop_flag: Arc<AtomicBool>,
    init_tx: mpsc::SyncSender<Result<()>>,
) {
    let Ok(linker) = make_component_linker(&engine) else {
        let _ = init_tx.send(Err(anyhow!("failed to build WASM component linker")));
        return;
    };
    let mut store = Store::new(
        &engine,
        HostState::new(manifest.clone(), Arc::clone(&storage), active_ctx),
    );
    store.limiter(|s| &mut s.limits);

    let instance = {
        if let Err(err) = prepare_budget(&mut store, &manifest, &ticker) {
            let _ = init_tx.send(Err(err));
            return;
        }
        let _guard = ticker.enter_call();
        match SameExtension::instantiate(&mut store, &component, &linker) {
            Ok(inst) => inst,
            Err(err) => {
                let _ = init_tx.send(Err(anyhow!("{}", format_wasm_error(&err))));
                return;
            }
        }
    };

    // Run on-init + on-enable inside startup budget.
    {
        if let Err(err) = prepare_budget(&mut store, &manifest, &ticker) {
            let _ = init_tx.send(Err(err));
            return;
        }
        let _guard = ticker.enter_call();
        store.data_mut().begin_call();
        match instance.call_on_init(&mut store) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                let _ = init_tx.send(Err(anyhow!("on-init returned error: {e}")));
                return;
            }
            Err(e) => {
                let _ = init_tx.send(Err(anyhow!("{}", format_wasm_error(&e))));
                return;
            }
        }
        let effects = store.data_mut().take_side_effects();
        apply_side_effects(effects, &inbox_map, &host_tx);

        if let Err(err) = prepare_budget(&mut store, &manifest, &ticker) {
            let _ = init_tx.send(Err(err));
            return;
        }
        store.data_mut().begin_call();
        match instance.call_on_enable(&mut store) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                let _ = init_tx.send(Err(anyhow!("on-enable returned error: {e}")));
                return;
            }
            Err(e) => {
                let _ = init_tx.send(Err(anyhow!("{}", format_wasm_error(&e))));
                return;
            }
        }
        let effects = store.data_mut().take_side_effects();
        apply_side_effects(effects, &inbox_map, &host_tx);
    }

    let _ = init_tx.send(Ok(()));

    let fault_and_exit = |reason: String| {
        workers_map.lock().unwrap().remove(&ext_id);
        gateway_map.lock().unwrap().remove_subscription(&ext_id);
        if inbox_map.lock().unwrap().remove(&ext_id).is_some() {
            let _ = host_tx.send(WasmHostEvent::InboxChanged);
        }
        let _ = storage.set_extension_runtime_status(
            &ext_id,
            ExtensionRuntimeStatus::Faulted,
            Some(&reason),
        );
        let _ = storage.append_extension_log(&ext_id, ExtensionLogLevel::Error, &reason);
        events.publish(SameEvent::ExtensionFaulted {
            extension_id: ext_id.clone(),
            reason: reason.clone(),
        });
        let _ = host_tx.send(WasmHostEvent::Faulted {
            extension_id: ext_id.clone(),
            reason,
        });
    };

    let mut shutdown_ran = false;
    let mut faulted = false;
    while let Ok(cmd) = rx.recv() {
        if stop_flag.load(Ordering::Acquire) && !matches!(cmd, WorkerCmd::Shutdown { .. }) {
            match cmd {
                WorkerCmd::RenderSurface { reply, .. } => {
                    let _ = reply.send(Err(anyhow!("extension '{ext_id}' is stopping")));
                }
                WorkerCmd::UiAction { reply, .. } => {
                    let _ = reply.send(Err(anyhow!("extension '{ext_id}' is stopping")));
                }
                WorkerCmd::Command { reply, .. } => {
                    let _ = reply.send(Err(anyhow!("extension '{ext_id}' is stopping")));
                }
                WorkerCmd::CallMcpTool { reply, .. } => {
                    let _ = reply.send(Err(anyhow!("extension '{ext_id}' is stopping")));
                }
                WorkerCmd::CallEvent { .. } | WorkerCmd::Shutdown { .. } => {}
            }
            break;
        }
        match cmd {
            WorkerCmd::Shutdown { reply } => {
                if prepare_budget(&mut store, &manifest, &ticker).is_ok() {
                    let _guard = ticker.enter_call();
                    store.data_mut().begin_call();
                    let _ = instance.call_on_disable(&mut store);
                    let _ = instance.call_on_unload(&mut store);
                }
                shutdown_ran = true;
                let _ = reply.send(());
                break;
            }
            WorkerCmd::CallEvent {
                topic,
                payload_json,
            } => {
                if prepare_budget(&mut store, &manifest, &ticker).is_err() {
                    continue;
                }
                let _guard = ticker.enter_call();
                store.data_mut().begin_call();
                match instance.call_on_event(&mut store, &topic, &payload_json) {
                    Ok(Ok(())) => {
                        let effects = store.data_mut().take_side_effects();
                        apply_side_effects(effects, &inbox_map, &host_tx);
                        let _ = host_tx.send(WasmHostEvent::UiDirty {
                            extension_id: ext_id.clone(),
                        });
                    }
                    Ok(Err(e)) => {
                        let _ = storage.append_extension_log(
                            &ext_id,
                            ExtensionLogLevel::Warn,
                            &format!("on-event({topic}) failed: {e}"),
                        );
                    }
                    Err(trap) => {
                        faulted = true;
                        fault_and_exit(format_wasm_error(&trap));
                        break;
                    }
                }
            }
            WorkerCmd::RenderSurface {
                surface_kind,
                surface_id,
                context_json,
                reply,
            } => {
                let res = (|| -> Result<DeclarativeUiTree> {
                    let inline = surface_kind == CHAT_INLINE_SURFACE_KIND;
                    if inline
                        && !manifest
                            .contributions
                            .chat_inline
                            .iter()
                            .any(|item| item.fence == surface_id)
                    {
                        bail!("extension did not declare chat inline fence {surface_id:?}");
                    }
                    prepare_budget(&mut store, &manifest, &ticker)?;
                    let _guard = ticker.enter_call();
                    store.data_mut().begin_call();
                    store.data_mut().set_chat_inline_call(inline);
                    let result = instance.call_render_surface(
                        &mut store,
                        &surface_kind,
                        &surface_id,
                        &context_json,
                    );
                    store.data_mut().set_chat_inline_call(false);
                    match result {
                        Ok(Ok(json)) => {
                            let effects = store.data_mut().take_side_effects();
                            apply_side_effects(effects, &inbox_map, &host_tx);
                            DeclarativeUiTree::from_json_str(&json)
                        }
                        Ok(Err(e)) => bail!("{e}"),
                        Err(trap) => {
                            let reason = format_wasm_error(&trap);
                            fault_and_exit(reason.clone());
                            bail!("{reason}");
                        }
                    }
                })();
                let should_exit = storage
                    .get_extension_runtime_status(&ext_id)
                    .ok()
                    .flatten()
                    .is_some_and(|(s, _)| s == ExtensionRuntimeStatus::Faulted);
                let _ = reply.send(res);
                if should_exit {
                    break;
                }
            }
            WorkerCmd::UiAction {
                surface_kind,
                surface_id,
                action_id,
                payload_json,
                reply,
            } => {
                let res = (|| -> Result<UiActionResponse> {
                    let inline = surface_kind == CHAT_INLINE_SURFACE_KIND;
                    if inline
                        && !manifest
                            .contributions
                            .chat_inline
                            .iter()
                            .any(|item| item.fence == surface_id)
                    {
                        bail!("extension did not declare chat inline fence {surface_id:?}");
                    }
                    prepare_budget(&mut store, &manifest, &ticker)?;
                    let _guard = ticker.enter_call();
                    store.data_mut().begin_call();
                    store.data_mut().set_chat_inline_call(inline);
                    let result = instance.call_on_ui_action(
                        &mut store,
                        &surface_kind,
                        &surface_id,
                        &action_id,
                        &payload_json,
                    );
                    store.data_mut().set_chat_inline_call(false);
                    match result {
                        Ok(Ok(json)) => {
                            let effects = store.data_mut().take_side_effects();
                            apply_side_effects(effects, &inbox_map, &host_tx);
                            let response = UiActionResponse::from_json_str(&json)?;
                            if inline {
                                if response.open_view.is_some()
                                    || response.close_view
                                    || response.notify.is_some()
                                {
                                    bail!(
                                        "chat inline actions cannot navigate or send notifications"
                                    );
                                }
                            } else {
                                let _ = host_tx.send(WasmHostEvent::UiDirty {
                                    extension_id: ext_id.clone(),
                                });
                            }
                            Ok(response)
                        }
                        Ok(Err(e)) => bail!("{e}"),
                        Err(trap) => {
                            let reason = format_wasm_error(&trap);
                            fault_and_exit(reason.clone());
                            bail!("{reason}");
                        }
                    }
                })();
                let should_exit = storage
                    .get_extension_runtime_status(&ext_id)
                    .ok()
                    .flatten()
                    .is_some_and(|(s, _)| s == ExtensionRuntimeStatus::Faulted);
                let _ = reply.send(res);
                if should_exit {
                    break;
                }
            }
            WorkerCmd::Command { command_id, reply } => {
                let res = (|| -> Result<()> {
                    prepare_budget(&mut store, &manifest, &ticker)?;
                    let _guard = ticker.enter_call();
                    store.data_mut().begin_call();
                    match instance.call_on_command(&mut store, &command_id) {
                        Ok(Ok(())) => {
                            let effects = store.data_mut().take_side_effects();
                            apply_side_effects(effects, &inbox_map, &host_tx);
                            let _ = host_tx.send(WasmHostEvent::UiDirty {
                                extension_id: ext_id.clone(),
                            });
                            Ok(())
                        }
                        Ok(Err(e)) => bail!("{e}"),
                        Err(trap) => {
                            let reason = format_wasm_error(&trap);
                            fault_and_exit(reason.clone());
                            bail!("{reason}");
                        }
                    }
                })();
                let should_exit = storage
                    .get_extension_runtime_status(&ext_id)
                    .ok()
                    .flatten()
                    .is_some_and(|(s, _)| s == ExtensionRuntimeStatus::Faulted);
                let _ = reply.send(res);
                if should_exit {
                    break;
                }
            }
            WorkerCmd::CallMcpTool {
                tool_name,
                args_json,
                reply,
            } => {
                let res = (|| -> Result<String> {
                    prepare_budget(&mut store, &manifest, &ticker)?;
                    let _guard = ticker.enter_call();
                    store.data_mut().begin_call();
                    match instance.call_call_mcp_tool(&mut store, &tool_name, &args_json) {
                        Ok(Ok(out)) => {
                            if out.len() > MAX_RESPONSE_BYTES {
                                bail!("MCP tool output exceeds {MAX_RESPONSE_BYTES} bytes");
                            }
                            let effects = store.data_mut().take_side_effects();
                            apply_side_effects(effects, &inbox_map, &host_tx);
                            let _ = host_tx.send(WasmHostEvent::UiDirty {
                                extension_id: ext_id.clone(),
                            });
                            Ok(out)
                        }
                        Ok(Err(e)) => bail!("{e}"),
                        Err(trap) => {
                            let reason = format_wasm_error(&trap);
                            fault_and_exit(reason.clone());
                            bail!("{reason}");
                        }
                    }
                })();
                let should_exit = storage
                    .get_extension_runtime_status(&ext_id)
                    .ok()
                    .flatten()
                    .is_some_and(|(s, _)| s == ExtensionRuntimeStatus::Faulted);
                let _ = reply.send(res);
                if should_exit {
                    faulted = true;
                    break;
                }
            }
        }
    }
    if !shutdown_ran && !faulted && prepare_budget(&mut store, &manifest, &ticker).is_ok() {
        let _guard = ticker.enter_call();
        store.data_mut().begin_call();
        let _ = instance.call_on_disable(&mut store);
        let _ = instance.call_on_unload(&mut store);
    }
}

fn apply_side_effects(
    effects: Vec<HostSideEffect>,
    inbox_map: &Arc<Mutex<HashMap<String, Vec<WasmInboxItem>>>>,
    host_tx: &mpsc::Sender<WasmHostEvent>,
) {
    for effect in effects {
        match effect {
            HostSideEffect::Notify {
                extension_id,
                level,
                title,
                body,
            } => {
                let _ = host_tx.send(WasmHostEvent::Notify {
                    extension_id,
                    level,
                    title,
                    body,
                });
            }
            HostSideEffect::UpsertInboxItem(item) => {
                let mut map = inbox_map.lock().unwrap();
                let list = map.entry(item.extension_id.clone()).or_default();
                if let Some(existing) = list.iter_mut().find(|x| x.id == item.id) {
                    *existing = item;
                } else if list.len() < 32 {
                    list.push(item);
                }
                drop(map);
                let _ = host_tx.send(WasmHostEvent::InboxChanged);
            }
            HostSideEffect::RemoveInboxItem {
                extension_id,
                item_id,
            } => {
                let mut map = inbox_map.lock().unwrap();
                if let Some(list) = map.get_mut(&extension_id) {
                    list.retain(|x| x.id != item_id);
                }
                drop(map);
                let _ = host_tx.send(WasmHostEvent::InboxChanged);
            }
            HostSideEffect::OpenView {
                extension_id,
                view_id,
            } => {
                let _ = host_tx.send(WasmHostEvent::OpenView {
                    extension_id,
                    view_id,
                });
            }
            HostSideEffect::OpenSettings { extension_id } => {
                let _ = host_tx.send(WasmHostEvent::OpenSettings { extension_id });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_extension_returns_even_when_worker_queue_is_full() {
        let storage = Arc::new(Storage::open_in_memory().unwrap());
        let events = EventBus::new(16);
        let manager = WasmExtensionManager::new(storage, events).unwrap();

        let (tx, rx) = mpsc::sync_channel::<WorkerCmd>(WORKER_QUEUE_CAPACITY);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop_flag);
        let (started_tx, started_rx) = mpsc::sync_channel::<()>(1);

        let join = std::thread::spawn(move || {
            let _ = started_tx.send(());
            std::thread::sleep(Duration::from_millis(80));
            while let Ok(_cmd) = rx.recv() {
                if worker_stop.load(Ordering::Acquire) {
                    break;
                }
            }
        });
        started_rx.recv().unwrap();

        for _ in 0..WORKER_QUEUE_CAPACITY {
            tx.try_send(WorkerCmd::CallEvent {
                topic: "test".to_string(),
                payload_json: "{}".to_string(),
            })
            .unwrap();
        }
        assert!(tx
            .try_send(WorkerCmd::CallEvent {
                topic: "overflow".to_string(),
                payload_json: "{}".to_string(),
            })
            .is_err());

        manager.workers.lock().unwrap().insert(
            "community.full-queue".to_string(),
            WorkerHandle {
                tx,
                join: Some(join),
                stop_flag,
            },
        );

        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let mgr_clone = manager.clone();
        std::thread::spawn(move || {
            mgr_clone.stop_extension("community.full-queue");
            let _ = done_tx.send(());
        });

        assert!(
            done_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "stop_extension deadlocked with a full worker queue"
        );
    }
}
