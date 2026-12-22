use anyhow::{anyhow, Result};
use same_core::{ExtensionStorageHandle, Storage};
use same_ext_api::{ExtensionLogLevel, ExtensionManifest};
use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Condvar, Mutex, RwLock,
};
use std::time::{Duration, Instant};
use wasmtime::component::{Component, HasSelf, Linker as ComponentLinker, ResourceTable};
use wasmtime::{Config, Engine, StoreLimits, StoreLimitsBuilder};

wasmtime::component::bindgen!({
    path: "../../wit/same-extension.wit",
    world: "same-extension",
});

pub use same::extension::types::{
    ActiveContext, HostError, InboxItemInput, LogLevel, NotifyLevel, SessionMeta,
};

pub const MAX_HOST_BYTES_PER_CALL: usize = 256 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const EPOCH_TICK_INTERVAL: Duration = Duration::from_millis(10);
const LOG_RATE_LIMIT_PER_MIN: usize = 120;
const NOTIFY_RATE_LIMIT_PER_MIN: usize = 15;

#[derive(Debug, Clone, Default)]
pub struct ActiveContextSnapshot {
    pub project_id: Option<String>,
    pub session_id: Option<String>,
    pub language: String,
    pub theme_mode: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmInboxItem {
    pub extension_id: String,
    pub id: String,
    pub severity: String,
    pub title: String,
    pub context: String,
    pub target_surface: String,
    pub action_label: String,
    pub actionable: bool,
}

#[derive(Debug, Clone)]
pub enum HostSideEffect {
    Notify {
        extension_id: String,
        level: String,
        title: String,
        body: String,
    },
    UpsertInboxItem(WasmInboxItem),
    RemoveInboxItem {
        extension_id: String,
        item_id: String,
    },
    OpenView {
        extension_id: String,
        view_id: String,
    },
    OpenSettings {
        extension_id: String,
    },
}

/// Shared pausable epoch ticker for all WASM extension calls.
/// Parks on a `Condvar` when `active_calls == 0` so idle CPU usage is 0%.
pub struct EpochTicker {
    state: Arc<EpochTickerState>,
    stop: Arc<AtomicBool>,
    handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

struct EpochTickerState {
    active_calls: AtomicUsize,
    mutex: Mutex<()>,
    cvar: Condvar,
}

pub struct EpochCallGuard {
    state: Arc<EpochTickerState>,
}

impl Drop for EpochCallGuard {
    fn drop(&mut self) {
        self.state.active_calls.fetch_sub(1, Ordering::AcqRel);
    }
}

impl EpochTicker {
    pub fn new(engine: Engine) -> Self {
        let state = Arc::new(EpochTickerState {
            active_calls: AtomicUsize::new(0),
            mutex: Mutex::new(()),
            cvar: Condvar::new(),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let state_bg = Arc::clone(&state);
        let stop_bg = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name("same-wasm-epoch".to_string())
            .spawn(move || {
                while !stop_bg.load(Ordering::Acquire) {
                    if state_bg.active_calls.load(Ordering::Acquire) == 0 {
                        let guard = state_bg.mutex.lock().unwrap();
                        if state_bg.active_calls.load(Ordering::Acquire) == 0
                            && !stop_bg.load(Ordering::Acquire)
                        {
                            drop(state_bg.cvar.wait(guard));
                        }
                        continue;
                    }
                    std::thread::sleep(EPOCH_TICK_INTERVAL);
                    if state_bg.active_calls.load(Ordering::Acquire) > 0 {
                        engine.increment_epoch();
                    }
                }
            })
            .ok();
        Self {
            state,
            stop,
            handle: Mutex::new(handle),
        }
    }

    pub fn enter_call(&self) -> EpochCallGuard {
        let prev = self.state.active_calls.fetch_add(1, Ordering::AcqRel);
        if prev == 0 {
            let _guard = self.state.mutex.lock().unwrap();
            self.state.cvar.notify_all();
        }
        EpochCallGuard {
            state: Arc::clone(&self.state),
        }
    }
}

impl Drop for EpochTicker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        {
            let _guard = self.state.mutex.lock().unwrap();
            self.state.cvar.notify_all();
        }
        if let Some(handle) = self.handle.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

pub fn make_wasm_engine() -> Result<Engine> {
    let mut config = Config::new();
    config.wasm_component_model(true);
    config.consume_fuel(true);
    config.epoch_interruption(true);
    Engine::new(&config).map_err(|e| anyhow!("failed to initialize Wasmtime Engine: {e:#}"))
}

pub fn make_component_linker(engine: &Engine) -> Result<ComponentLinker<HostState>> {
    let mut linker = ComponentLinker::new(engine);
    SameExtension::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state)
        .map_err(|e| anyhow!("failed to register same:extension@1.0.0 host interfaces: {e:#}"))?;
    Ok(linker)
}

/// Compiles and statically verifies a WASM component against the capability-only
/// `same:extension@1.0.0` linker (zero WASI imports allowed).
pub fn validate_wasm_component(engine: &Engine, wasm_bytes: &[u8]) -> Result<()> {
    let component = Component::from_binary(engine, wasm_bytes).map_err(|e| {
        anyhow!("invalid WebAssembly Component binary (must be a Component Model .wasm): {e:#}")
    })?;
    let linker = make_component_linker(engine)?;
    let instance_pre = linker.instantiate_pre(&component).map_err(|e| {
        anyhow!("component imports unsupported or forbidden interfaces (such as WASI): {e:#}")
    })?;
    SameExtensionPre::new(instance_pre).map_err(|e| {
        anyhow!("component does not implement all required exports of same:extension@1.0.0: {e:#}")
    })?;
    Ok(())
}

struct SlidingWindowRate {
    max_per_min: usize,
    timestamps: VecDeque<Instant>,
}

impl SlidingWindowRate {
    fn new(max_per_min: usize) -> Self {
        Self {
            max_per_min,
            timestamps: VecDeque::new(),
        }
    }

    fn allow(&mut self) -> bool {
        let now = Instant::now();
        let cutoff = now - Duration::from_secs(60);
        while self.timestamps.front().is_some_and(|t| *t < cutoff) {
            self.timestamps.pop_front();
        }
        if self.timestamps.len() >= self.max_per_min {
            return false;
        }
        self.timestamps.push_back(now);
        true
    }
}

pub struct HostState {
    pub extension_id: String,
    pub manifest: ExtensionManifest,
    pub storage: Arc<Storage>,
    pub kv: ExtensionStorageHandle,
    pub limits: StoreLimits,
    pub _table: ResourceTable,
    pub active_context: Arc<RwLock<ActiveContextSnapshot>>,
    pub side_effects: Vec<HostSideEffect>,
    host_bytes_used: usize,
    chat_inline_call: bool,
    log_rate: SlidingWindowRate,
    notify_rate: SlidingWindowRate,
}

impl HostState {
    pub fn new(
        manifest: ExtensionManifest,
        storage: Arc<Storage>,
        active_context: Arc<RwLock<ActiveContextSnapshot>>,
    ) -> Self {
        let extension_id = manifest.id.as_str().to_string();
        let kv = storage.storage_handle_for_extension(
            &extension_id,
            manifest.runtime.effective_storage_quota_bytes(),
        );
        let mem_limit = manifest.runtime.effective_memory_bytes();
        Self {
            extension_id,
            manifest,
            storage,
            kv,
            limits: StoreLimitsBuilder::new()
                .memory_size(mem_limit)
                .instances(4)
                .tables(8)
                .memories(2)
                .build(),
            _table: ResourceTable::new(),
            active_context,
            side_effects: Vec::new(),
            host_bytes_used: 0,
            chat_inline_call: false,
            log_rate: SlidingWindowRate::new(LOG_RATE_LIMIT_PER_MIN),
            notify_rate: SlidingWindowRate::new(NOTIFY_RATE_LIMIT_PER_MIN),
        }
    }

    pub fn begin_call(&mut self) {
        self.host_bytes_used = 0;
        self.side_effects.clear();
    }

    pub(crate) fn set_chat_inline_call(&mut self, inline: bool) {
        self.chat_inline_call = inline;
    }

    fn require_non_inline_call(&self) -> std::result::Result<(), HostError> {
        if self.chat_inline_call {
            return Err(HostError::PermissionDenied(
                "host imports are unavailable during chat inline calls".into(),
            ));
        }
        Ok(())
    }

    pub fn take_side_effects(&mut self) -> Vec<HostSideEffect> {
        std::mem::take(&mut self.side_effects)
    }

    fn charge_host_bytes(&mut self, bytes: usize) -> std::result::Result<(), HostError> {
        let next = self.host_bytes_used.saturating_add(bytes);
        if next > MAX_HOST_BYTES_PER_CALL {
            return Err(HostError::QuotaExceeded(format!(
                "host call transfer exceeded {MAX_HOST_BYTES_PER_CALL} bytes in a single invocation"
            )));
        }
        self.host_bytes_used = next;
        Ok(())
    }

    fn require_capability(&self, cap: &str, scope: &str) -> std::result::Result<(), HostError> {
        self.require_non_inline_call()?;
        match self
            .storage
            .has_extension_capability(&self.extension_id, cap, scope)
        {
            Ok(true) => Ok(()),
            Ok(false) => Err(HostError::PermissionDenied(format!(
                "capability '{cap}' is not granted to {}",
                self.extension_id
            ))),
            Err(err) => Err(HostError::Internal(format!(
                "failed to verify capability '{cap}': {err:#}"
            ))),
        }
    }
}

impl same::extension::types::Host for HostState {}

impl same::extension::logging::Host for HostState {
    fn log(&mut self, level: LogLevel, message: String) -> std::result::Result<(), HostError> {
        self.require_non_inline_call()?;
        self.charge_host_bytes(message.len())?;
        if !self.log_rate.allow() {
            return Err(HostError::RateLimited(
                "logging rate limit exceeded".to_string(),
            ));
        }
        let lvl = match level {
            LogLevel::Debug => ExtensionLogLevel::Debug,
            LogLevel::Info => ExtensionLogLevel::Info,
            LogLevel::Warn => ExtensionLogLevel::Warn,
            LogLevel::Error => ExtensionLogLevel::Error,
        };
        self.storage
            .append_extension_log(&self.extension_id, lvl, &message)
            .map_err(|e| HostError::Internal(format!("{e:#}")))
    }
}

impl same::extension::storage::Host for HostState {
    fn get(&mut self, key: String) -> std::result::Result<Option<Vec<u8>>, HostError> {
        self.require_capability("storage", "")?;
        self.charge_host_bytes(key.len())?;
        let val = self
            .kv
            .get(&key)
            .map_err(|e| HostError::InvalidArgument(format!("{e:#}")))?;
        if let Some(ref bytes) = val {
            self.charge_host_bytes(bytes.len())?;
        }
        Ok(val)
    }

    fn set(&mut self, key: String, value: Vec<u8>) -> std::result::Result<(), HostError> {
        self.require_capability("storage", "")?;
        self.charge_host_bytes(key.len().saturating_add(value.len()))?;
        self.kv.set(&key, &value).map_err(|e| {
            let msg = format!("{e:#}");
            if msg.contains("quota") {
                HostError::QuotaExceeded(msg)
            } else {
                HostError::InvalidArgument(msg)
            }
        })
    }

    fn delete(&mut self, key: String) -> std::result::Result<bool, HostError> {
        self.require_capability("storage", "")?;
        self.charge_host_bytes(key.len())?;
        self.kv
            .delete(&key)
            .map_err(|e| HostError::InvalidArgument(format!("{e:#}")))
    }

    fn list_keys(&mut self, prefix: Option<String>) -> std::result::Result<Vec<String>, HostError> {
        self.require_capability("storage", "")?;
        if let Some(ref p) = prefix {
            self.charge_host_bytes(p.len())?;
        }
        let keys = self
            .kv
            .list_keys(prefix.as_deref())
            .map_err(|e| HostError::InvalidArgument(format!("{e:#}")))?;
        let total_len: usize = keys.iter().map(String::len).sum();
        self.charge_host_bytes(total_len)?;
        Ok(keys)
    }

    fn usage_bytes(&mut self) -> std::result::Result<u64, HostError> {
        self.require_capability("storage", "")?;
        self.kv
            .usage_bytes()
            .map(|b| b as u64)
            .map_err(|e| HostError::Internal(format!("{e:#}")))
    }
}

impl same::extension::settings::Host for HostState {
    fn get_json(&mut self, key: String) -> std::result::Result<Option<String>, HostError> {
        self.require_capability("settings", "")?;
        self.charge_host_bytes(key.len())?;
        let val = self
            .storage
            .get_extension_setting(&self.extension_id, &key)
            .map_err(|e| HostError::Internal(format!("{e:#}")))?;
        if let Some(ref s) = val {
            self.charge_host_bytes(s.len())?;
            return Ok(Some(s.clone()));
        }
        // Fall back to manifest default if declared.
        if let Some(schema) = self
            .manifest
            .contributions
            .settings
            .iter()
            .find(|s| s.key == key)
        {
            let json = serde_json::to_string(&schema.default)
                .map_err(|e| HostError::Internal(format!("{e:#}")))?;
            return Ok(Some(json));
        }
        Ok(None)
    }

    fn set_json(&mut self, key: String, value_json: String) -> std::result::Result<(), HostError> {
        self.require_capability("settings", "")?;
        self.charge_host_bytes(key.len().saturating_add(value_json.len()))?;
        self.storage
            .set_extension_setting(&self.extension_id, &key, &value_json)
            .map_err(|e| HostError::InvalidArgument(format!("{e:#}")))
    }
}

impl same::extension::sessions::Host for HostState {
    fn list_sessions(
        &mut self,
        project_id: Option<String>,
    ) -> std::result::Result<Vec<SessionMeta>, HostError> {
        self.require_capability("session_metadata", "")?;
        let sessions = match project_id.as_deref() {
            Some(pid) => self
                .storage
                .list_sessions(pid)
                .map_err(|e| HostError::Internal(format!("{e:#}")))?,
            None => self
                .storage
                .list_active_sessions()
                .map_err(|e| HostError::Internal(format!("{e:#}")))?,
        };
        let mut out = Vec::with_capacity(sessions.len().min(100));
        for s in sessions.into_iter().take(100) {
            let meta = SessionMeta {
                id: s.id,
                project_id: s.project_id,
                title: s.title,
                provider_id: s.provider_id,
                model: s.model,
                status: s.status.as_str().to_string(),
                updated_at: s.updated_at.to_rfc3339(),
            };
            self.charge_host_bytes(meta.title.len() + meta.id.len() + 64)?;
            out.push(meta);
        }
        Ok(out)
    }

    fn get_active_context(&mut self) -> std::result::Result<ActiveContext, HostError> {
        self.require_capability("session_metadata", "")?;
        let snap = self.active_context.read().unwrap().clone();
        Ok(ActiveContext {
            project_id: snap.project_id,
            session_id: snap.session_id,
            language: snap.language,
            theme_mode: snap.theme_mode,
        })
    }
}

impl same::extension::notifications::Host for HostState {
    fn notify(
        &mut self,
        level: NotifyLevel,
        title: String,
        body: String,
    ) -> std::result::Result<(), HostError> {
        self.require_capability("notifications", "")?;
        self.charge_host_bytes(title.len().saturating_add(body.len()))?;
        if !self.notify_rate.allow() {
            return Err(HostError::RateLimited(
                "notification rate limit exceeded".to_string(),
            ));
        }
        let level_str = match level {
            NotifyLevel::Info => "info",
            NotifyLevel::Success => "success",
            NotifyLevel::Warning => "warning",
            NotifyLevel::Error => "error",
        };
        self.side_effects.push(HostSideEffect::Notify {
            extension_id: self.extension_id.clone(),
            level: level_str.to_string(),
            title: title.chars().take(120).collect(),
            body: body.chars().take(500).collect(),
        });
        Ok(())
    }

    fn upsert_inbox_item(&mut self, item: InboxItemInput) -> std::result::Result<(), HostError> {
        self.require_capability("notifications", "")?;
        self.charge_host_bytes(
            item.id.len()
                + item.title.len()
                + item.context.len()
                + item.target_surface.len()
                + item.action_label.len(),
        )?;
        if item.id.trim().is_empty() || item.title.trim().is_empty() {
            return Err(HostError::InvalidArgument(
                "inbox item id and title must not be empty".to_string(),
            ));
        }
        self.side_effects
            .push(HostSideEffect::UpsertInboxItem(WasmInboxItem {
                extension_id: self.extension_id.clone(),
                id: item.id,
                severity: item.severity,
                title: item.title,
                context: item.context,
                target_surface: item.target_surface,
                action_label: item.action_label,
                actionable: item.actionable,
            }));
        Ok(())
    }

    fn remove_inbox_item(&mut self, id: String) -> std::result::Result<(), HostError> {
        self.require_capability("notifications", "")?;
        self.charge_host_bytes(id.len())?;
        self.side_effects.push(HostSideEffect::RemoveInboxItem {
            extension_id: self.extension_id.clone(),
            item_id: id,
        });
        Ok(())
    }
}

impl same::extension::navigation::Host for HostState {
    fn open_view(&mut self, view_id: String) -> std::result::Result<(), HostError> {
        self.require_capability("ui", "")?;
        self.charge_host_bytes(view_id.len())?;
        if !self
            .manifest
            .contributions
            .views
            .iter()
            .any(|v| v.id == view_id)
        {
            return Err(HostError::NotFound(format!(
                "view '{view_id}' is not declared by {}",
                self.extension_id
            )));
        }
        self.side_effects.push(HostSideEffect::OpenView {
            extension_id: self.extension_id.clone(),
            view_id,
        });
        Ok(())
    }

    fn open_settings(&mut self) -> std::result::Result<(), HostError> {
        self.require_capability("ui", "")?;
        self.side_effects.push(HostSideEffect::OpenSettings {
            extension_id: self.extension_id.clone(),
        });
        Ok(())
    }
}
