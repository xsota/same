use crate::models::{
    ApprovalMode, HandoffMode, ProviderConfig, ProviderEnvScope, ProviderKind, WorkdirMode,
};
use crate::provider_version::ProviderUpdateConfig;
use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    Dark,
    Light,
}

impl Default for ThemeMode {
    fn default() -> Self {
        Self::Dark
    }
}

/// The colour theme. Each theme has a light and a dark palette; which one
/// is shown follows [`ThemeMode`]. Themes avoid green / amber / red as their
/// primary colour, since those mean status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorTheme {
    /// Deep Ocean / Shark Blue / Sea Foam — the brand theme.
    #[default]
    Ocean,
    /// Neutral greys with a teal accent (the look before themes existed).
    Classic,
    Twilight,
    Sakura,
}

impl ColorTheme {
    pub const ALL: [ColorTheme; 4] = [
        ColorTheme::Ocean,
        ColorTheme::Classic,
        ColorTheme::Twilight,
        ColorTheme::Sakura,
    ];

    pub fn label(self) -> (&'static str, &'static str) {
        match self {
            ColorTheme::Ocean => ("オーシャン", "Ocean"),
            ColorTheme::Classic => ("クラシック", "Classic"),
            ColorTheme::Twilight => ("トワイライト", "Twilight"),
            ColorTheme::Sakura => ("サクラ", "Sakura"),
        }
    }
}

/// Which key sends the chat prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubmitKey {
    /// Enter sends; Shift+Enter inserts a newline.
    #[default]
    Enter,
    /// Ctrl+Enter (Cmd+Enter on macOS) sends; Enter inserts a newline.
    ModEnter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Ja,
    En,
}

impl Default for Language {
    fn default() -> Self {
        Self::Ja
    }
}

/// Where a project's agents run. Only meaningful on Windows, where a project
/// can live inside a WSL distribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecMode {
    /// Inside WSL if the project folder is in WSL, else natively.
    #[default]
    Auto,
    /// Always native (Windows) binaries.
    Host,
    /// Always inside WSL.
    Wsl,
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub config_file: PathBuf,
    pub db_file: PathBuf,
}

impl AppPaths {
    pub fn resolve() -> Result<Self> {
        let proj = ProjectDirs::from("rip", "shark", "same")
            .context("Failed to determine OS config/data directories")?;
        let config_dir = proj.config_dir().to_path_buf();
        let data_dir = proj.data_dir().to_path_buf();
        fs::create_dir_all(&config_dir)?;
        fs::create_dir_all(&data_dir)?;
        Ok(Self {
            config_file: config_dir.join("config.toml"),
            db_file: data_dir.join("same.db"),
            config_dir,
            data_dir,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub theme: ThemeMode,
    /// Colour theme; `theme` picks its light or dark palette. (Older configs
    /// had an `accent` key instead, which is now ignored.)
    #[serde(default)]
    pub color_theme: ColorTheme,
    /// UI font family. `None` uses the platform default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_font: Option<String>,
    /// Font family for code, logs and the file editor. `None` uses the
    /// platform default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mono_font: Option<String>,
    /// Base UI font size in px; every rem-based size scales with it.
    /// `None` uses the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size: Option<f32>,
    #[serde(default)]
    pub language: Language,
    #[serde(default = "default_provider_id")]
    pub default_provider_id: String,
    /// Replaced by `default_approval_mode`; read only to migrate old configs.
    #[serde(default, skip_serializing)]
    pub auto_approve_tools: bool,
    /// Set by [`AppConfig::load_or_default`] when it migrated
    /// `auto_approve_tools`, so the app can tell the user once.
    #[serde(skip)]
    pub migrated_auto_approve: bool,
    /// The approval mode of sessions that have not picked one.
    #[serde(default)]
    pub default_approval_mode: ApprovalMode,
    /// OS notifications when an agent waits for the user or finishes while
    /// the window is in the background.
    #[serde(default = "default_true")]
    pub notifications: bool,
    #[serde(default)]
    pub submit_key: SubmitKey,
    #[serde(default = "default_providers")]
    pub providers: Vec<ProviderConfig>,
    /// Per-project overrides of [`ExecMode`], keyed by project folder.
    /// Projects not listed use [`ExecMode::Auto`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub project_exec: BTreeMap<String, ExecMode>,
    /// Optional maximum number of sessions that may run concurrently across all projects.
    /// `None` (the default) means unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_sessions: Option<usize>,
    /// Default context handoff strategy when switching providers.
    #[serde(default)]
    pub default_handoff_mode: HandoffMode,
    /// When idle sessions and cleared Quests are archived, then deleted.
    #[serde(default)]
    pub retention: RetentionConfig,
    /// Default working directory isolation mode for newly created sessions.
    #[serde(default)]
    pub default_workdir_mode: WorkdirMode,
    /// Project / Personal Memory & SAME Native MCP settings.
    #[serde(default)]
    pub memory: MemoryConfig,
    /// Provider CLI version check and update settings (separate from SAME self-updater).
    #[serde(default)]
    pub provider_updates: ProviderUpdateConfig,
    /// Persisted width of the left sidebar / Board left rail in px. `None` uses the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_sidebar_width: Option<f32>,
    /// Persisted width of the right sidebar (chat right panel / Board right pane) in px.
    /// `None` uses the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right_sidebar_width: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectMemoryConfig {
    /// Enable Project Memory (auto-injection & Native MCP) for this project.
    #[serde(default = "default_true")]
    pub project_enabled: bool,
    /// Allow this project to read/inject Global (Personal) Memory when Global Memory is enabled.
    #[serde(default)]
    pub use_global: bool,
}

impl Default for ProjectMemoryConfig {
    fn default() -> Self {
        Self {
            project_enabled: true,
            use_global: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryConfig {
    /// Master switch for Global (Personal) Memory across all projects (opt-in, default false).
    #[serde(default)]
    pub global_enabled: bool,
    /// Maximum token budget for automatic memory injection.
    #[serde(default = "default_memory_inject_budget")]
    pub inject_budget_tokens: usize,
    /// Optional provider ID used for Memory Consolidation (defaults to `default_provider_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consolidation_provider_id: Option<String>,
    /// Optional model ID override used for Memory Consolidation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consolidation_model: Option<String>,
    /// Per-project memory settings, keyed by `project_id`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub projects: BTreeMap<String, ProjectMemoryConfig>,
}

fn default_memory_inject_budget() -> usize {
    crate::memory::DEFAULT_MEMORY_INJECT_BUDGET_TOKENS
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            global_enabled: false,
            inject_budget_tokens: default_memory_inject_budget(),
            consolidation_provider_id: None,
            consolidation_model: None,
            projects: BTreeMap::new(),
        }
    }
}

impl MemoryConfig {
    pub fn project_config(&self, project_id: &str) -> ProjectMemoryConfig {
        self.projects.get(project_id).cloned().unwrap_or_default()
    }

    pub fn project_config_mut(&mut self, project_id: &str) -> &mut ProjectMemoryConfig {
        self.projects.entry(project_id.to_string()).or_default()
    }

    /// The stored setting only; it does not know the "No project" default.
    /// The app decides with [`Self::is_project_enabled_effective`].
    pub fn is_project_enabled(&self, project_id: &str) -> bool {
        self.project_config(project_id).project_enabled
    }

    pub fn is_global_enabled_for_project(&self, project_id: &str) -> bool {
        self.global_enabled && self.project_config(project_id).use_global
    }

    /// The settings a project actually runs with. The built-in "No project"
    /// (`scratch`) holds unrelated one-off chats, so until the user sets it
    /// explicitly its Project Memory is off; other projects default to on.
    pub fn effective_project_config(&self, project_id: &str, scratch: bool) -> ProjectMemoryConfig {
        match self.projects.get(project_id) {
            Some(cfg) => cfg.clone(),
            None => ProjectMemoryConfig {
                project_enabled: !scratch,
                ..ProjectMemoryConfig::default()
            },
        }
    }

    /// Like [`Self::project_config_mut`], but a missing entry starts from
    /// [`Self::effective_project_config`], so changing one setting never
    /// flips the other away from its shown default.
    pub fn effective_project_config_mut(
        &mut self,
        project_id: &str,
        scratch: bool,
    ) -> &mut ProjectMemoryConfig {
        let seed = self.effective_project_config(project_id, scratch);
        self.projects.entry(project_id.to_string()).or_insert(seed)
    }

    /// Whether Project Memory (injection, Native MCP, extraction) is on.
    pub fn is_project_enabled_effective(&self, project_id: &str, scratch: bool) -> bool {
        self.effective_project_config(project_id, scratch)
            .project_enabled
    }
}

fn default_true() -> bool {
    true
}

pub const MIN_CONCURRENT_SESSIONS: usize = 1;
pub const MAX_CONCURRENT_SESSIONS: usize = 16;

fn default_provider_id() -> String {
    "opencode".to_string()
}

pub fn default_providers() -> Vec<ProviderConfig> {
    vec![
        ProviderConfig {
            id: "opencode".to_string(),
            name: "OpenCode (ACP)".to_string(),
            kind: ProviderKind::Acp,
            enabled: true,
            command: "opencode".to_string(),
            args: vec!["acp".to_string()],
            env: BTreeMap::new(),
            wsl: None,
            default_model: None,
            default_effort: None,
            models: vec![],
            description: "OpenCode via Agent Client Protocol (opencode acp)".to_string(),
        },
        ProviderConfig {
            id: "claude".to_string(),
            name: "Claude Code".to_string(),
            kind: ProviderKind::ClaudeCli,
            enabled: true,
            command: "claude".to_string(),
            args: vec![],
            env: BTreeMap::new(),
            wsl: None,
            default_model: None,
            default_effort: None,
            models: vec![
                "sonnet".to_string(),
                "opus".to_string(),
                "haiku".to_string(),
            ],
            description:
                "Anthropic Claude Code CLI (streaming JSON / permission prompts / session resume)"
                    .to_string(),
        },
        ProviderConfig {
            id: "codex".to_string(),
            name: "Codex".to_string(),
            kind: ProviderKind::CodexCli,
            enabled: true,
            command: "codex".to_string(),
            args: vec![],
            env: BTreeMap::new(),
            wsl: None,
            default_model: None,
            default_effort: None,
            models: vec![
                "gpt-5.3-codex".to_string(),
                "gpt-5.4".to_string(),
                "o3".to_string(),
            ],
            description: "OpenAI Codex CLI (codex app-server)".to_string(),
        },
        ProviderConfig {
            id: "antigravity".to_string(),
            name: "Antigravity (ACP)".to_string(),
            kind: ProviderKind::Acp,
            enabled: true,
            command: "agy".to_string(),
            args: vec!["acp".to_string()],
            env: BTreeMap::new(),
            wsl: None,
            default_model: None,
            default_effort: None,
            models: vec![],
            description: "Google Antigravity via Agent Client Protocol (agy acp)".to_string(),
        },
        default_grok_provider(),
    ]
}

fn default_grok_provider() -> ProviderConfig {
    ProviderConfig {
        id: "grok".into(),
        name: "Grok Build (ACP)".into(),
        kind: ProviderKind::Acp,
        enabled: true,
        command: "grok".into(),
        args: vec!["agent".into(), "stdio".into()],
        env: BTreeMap::new(),
        wsl: None,
        default_model: None,
        default_effort: None,
        models: vec![],
        description: "Grok Build via Agent Client Protocol (grok agent stdio)".into(),
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Dark,
            color_theme: ColorTheme::default(),
            ui_font: None,
            mono_font: None,
            font_size: None,
            language: Language::Ja,
            default_provider_id: default_provider_id(),
            auto_approve_tools: false,
            migrated_auto_approve: false,
            default_approval_mode: ApprovalMode::default(),
            notifications: true,
            submit_key: SubmitKey::default(),
            providers: default_providers(),
            project_exec: BTreeMap::new(),
            max_concurrent_sessions: None,
            default_handoff_mode: HandoffMode::default(),
            retention: RetentionConfig::default(),
            default_workdir_mode: WorkdirMode::default(),
            memory: MemoryConfig::default(),
            provider_updates: ProviderUpdateConfig::default(),
            left_sidebar_width: None,
            right_sidebar_width: None,
        }
    }
}

impl AppConfig {
    pub fn load_or_default(paths: &AppPaths) -> Result<Self> {
        if !paths.config_file.exists() {
            let cfg = Self::default();
            cfg.save(paths)?;
            return Ok(cfg);
        }
        let raw = fs::read_to_string(&paths.config_file)
            .with_context(|| format!("Failed to read {}", paths.config_file.display()))?;
        let mut cfg: Self = toml::from_str(&raw)
            .with_context(|| format!("Failed to parse {}", paths.config_file.display()))?;
        cfg.migrate_auto_approve(&raw);
        cfg.migrate_legacy_read_only_workdir(&raw);
        if !cfg.providers.iter().any(|provider| provider.id == "grok") {
            cfg.providers.push(default_grok_provider());
        }
        Ok(cfg)
    }

    /// The old global auto-approve toggle becomes "accept edits", which keeps
    /// Codex's sandbox, rather than full access.
    fn migrate_auto_approve(&mut self, raw: &str) {
        let has_mode = toml::from_str::<toml::Value>(raw)
            .ok()
            .and_then(|v| v.get("default_approval_mode").cloned())
            .is_some();
        if self.auto_approve_tools && !has_mode {
            self.default_approval_mode = ApprovalMode::AcceptEdits;
            self.migrated_auto_approve = true;
        }
        self.auto_approve_tools = false;
    }

    /// Legacy `default_workdir_mode = "read_only"` previously forced every new
    /// session into Plan mode regardless of `default_approval_mode`. Preserve
    /// non-writing defaults by switching `default_approval_mode` to `Plan` when
    /// loading a config that still specifies `"read_only"`.
    fn migrate_legacy_read_only_workdir(&mut self, raw: &str) {
        let legacy_ro = toml::from_str::<toml::Value>(raw)
            .ok()
            .and_then(|v| {
                v.get("default_workdir_mode")
                    .and_then(|m| m.as_str())
                    .map(|s| s == "read_only")
            })
            .unwrap_or(false);
        if legacy_ro {
            self.default_workdir_mode = WorkdirMode::Shared;
            self.default_approval_mode = ApprovalMode::Plan;
        }
    }

    pub fn save(&self, paths: &AppPaths) -> Result<()> {
        let serialized = toml::to_string_pretty(self)?;
        fs::write(&paths.config_file, serialized)
            .with_context(|| format!("Failed to write {}", paths.config_file.display()))?;
        Ok(())
    }

    pub fn exec_mode_for(&self, workdir: &str) -> ExecMode {
        self.project_exec.get(workdir).copied().unwrap_or_default()
    }

    pub fn set_exec_mode_for(&mut self, workdir: &str, mode: ExecMode) {
        if mode == ExecMode::Auto {
            self.project_exec.remove(workdir);
        } else {
            self.project_exec.insert(workdir.to_string(), mode);
        }
    }

    pub fn find_provider(&self, id: &str) -> Option<&ProviderConfig> {
        self.providers.iter().find(|p| p.id == id)
    }

    pub fn provider_for_scope(&self, id: &str, scope: ProviderEnvScope) -> Option<ProviderConfig> {
        self.find_provider(id).map(|p| p.for_scope(scope))
    }

    pub fn providers_for_scope(&self, scope: ProviderEnvScope) -> Vec<ProviderConfig> {
        self.providers.iter().map(|p| p.for_scope(scope)).collect()
    }

    /// The configured font size, clamped to the supported range. A
    /// hand-edited out-of-range or non-finite value counts as unset.
    pub fn font_size(&self) -> Option<f32> {
        self.font_size
            .filter(|s| s.is_finite())
            .map(|s| s.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE))
    }

    pub fn max_concurrent_sessions(&self) -> Option<usize> {
        self.max_concurrent_sessions
            .filter(|&n| n > 0)
            .map(|n| n.clamp(MIN_CONCURRENT_SESSIONS, MAX_CONCURRENT_SESSIONS))
    }
}

/// Bounds of the UI font size setting, in px.
pub const MIN_FONT_SIZE: f32 = 10.0;
pub const MAX_FONT_SIZE: f32 = 24.0;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_project_memory_defaults_off_until_set() {
        let mut mem = MemoryConfig::default();
        assert!(mem.is_project_enabled_effective("real", false));
        assert!(!mem.is_project_enabled_effective("scratch", true));

        // Turning on global memory for "No project" keeps Project Memory off.
        mem.effective_project_config_mut("scratch", true).use_global = true;
        let cfg = mem.effective_project_config("scratch", true);
        assert!(cfg.use_global);
        assert!(!cfg.project_enabled);

        // An explicit choice wins over the default.
        mem.effective_project_config_mut("scratch", true)
            .project_enabled = true;
        assert!(mem.is_project_enabled_effective("scratch", true));
        mem.effective_project_config_mut("real", false)
            .project_enabled = false;
        assert!(!mem.is_project_enabled_effective("real", false));
    }

    #[test]
    fn old_auto_approve_migrates_to_accept_edits() {
        let raw = "auto_approve_tools = true\n";
        let mut cfg: AppConfig = toml::from_str(raw).unwrap();
        cfg.migrate_auto_approve(raw);
        assert_eq!(cfg.default_approval_mode, ApprovalMode::AcceptEdits);
        assert!(cfg.migrated_auto_approve);
        let saved = toml::to_string_pretty(&cfg).unwrap();
        assert!(!saved.contains("auto_approve_tools"));

        let raw = "auto_approve_tools = true\ndefault_approval_mode = \"plan\"\n";
        let mut cfg: AppConfig = toml::from_str(raw).unwrap();
        cfg.migrate_auto_approve(raw);
        assert_eq!(cfg.default_approval_mode, ApprovalMode::Plan);
        assert!(!cfg.migrated_auto_approve);

        let cfg: AppConfig = toml::from_str("").unwrap();
        assert_eq!(cfg.default_approval_mode, ApprovalMode::Ask);
        assert!(cfg.notifications);
    }

    #[test]
    fn legacy_config_without_color_theme_loads() {
        let raw = "theme = \"light\"\nlanguage = \"en\"\n";
        let cfg: AppConfig = toml::from_str(raw).unwrap();
        assert_eq!(cfg.theme, ThemeMode::Light);
        assert_eq!(cfg.color_theme, ColorTheme::Ocean);
        assert_eq!(cfg.submit_key, SubmitKey::Enter);
        assert!(!cfg.providers.is_empty());
    }

    #[test]
    fn old_accent_key_is_ignored() {
        let raw = "theme = \"dark\"\naccent = \"purple\"\n";
        let cfg: AppConfig = toml::from_str(raw).unwrap();
        assert_eq!(cfg.theme, ThemeMode::Dark);
        assert_eq!(cfg.color_theme, ColorTheme::Ocean);
        let saved = toml::to_string_pretty(&cfg).unwrap();
        assert!(!saved.contains("accent"));
    }

    #[test]
    fn default_config_round_trips() {
        let mut cfg = AppConfig::default();
        cfg.color_theme = ColorTheme::Sakura;
        let raw = toml::to_string_pretty(&cfg).unwrap();
        let back: AppConfig = toml::from_str(&raw).unwrap();
        assert_eq!(back.color_theme, ColorTheme::Sakura);
        assert_eq!(back.providers.len(), cfg.providers.len());
    }

    #[test]
    fn unset_fonts_are_omitted_and_set_fonts_round_trip() {
        let cfg = AppConfig::default();
        let raw = toml::to_string_pretty(&cfg).unwrap();
        assert!(!raw.contains("ui_font"));
        assert!(!raw.contains("font_size"));

        let mut cfg = AppConfig::default();
        cfg.ui_font = Some("Noto Sans JP".into());
        cfg.mono_font = Some("JetBrains Mono".into());
        cfg.font_size = Some(15.0);
        let raw = toml::to_string_pretty(&cfg).unwrap();
        let back: AppConfig = toml::from_str(&raw).unwrap();
        assert_eq!(back.ui_font.as_deref(), Some("Noto Sans JP"));
        assert_eq!(back.mono_font.as_deref(), Some("JetBrains Mono"));
        assert_eq!(back.font_size(), Some(15.0));
    }

    #[test]
    fn font_size_is_clamped() {
        let mut cfg = AppConfig::default();
        cfg.font_size = Some(100.0);
        assert_eq!(cfg.font_size(), Some(MAX_FONT_SIZE));
        cfg.font_size = Some(1.0);
        assert_eq!(cfg.font_size(), Some(MIN_FONT_SIZE));
        cfg.font_size = Some(f32::NAN);
        assert_eq!(cfg.font_size(), None);
    }

    #[test]
    fn default_config_omits_wsl_overrides() {
        let cfg = AppConfig::default();
        let raw = toml::to_string_pretty(&cfg).unwrap();
        assert!(!raw.contains("providers.wsl"));
        assert!(!raw.contains("wsl ="));
    }

    #[test]
    fn scope_mutators_isolate_host_and_wsl_when_has_wsl() {
        let mut cfg = AppConfig::default();
        let codex = cfg.providers.iter_mut().find(|p| p.id == "codex").unwrap();

        let mut host_env = BTreeMap::new();
        host_env.insert("CODEX_HOME".into(), r"C:\Users\me\.codex".into());
        codex.set_connection_for_scope(
            ProviderEnvScope::Host,
            Some(r"C:\tools\codex.exe".into()),
            vec!["--profile=win".into()],
            host_env,
            true,
        );
        codex.set_enabled_for_scope(ProviderEnvScope::Host, false, true);

        let host = codex.for_scope(ProviderEnvScope::Host);
        let wsl = codex.for_scope(ProviderEnvScope::Wsl);
        assert!(!host.enabled);
        assert_eq!(host.command, r"C:\tools\codex.exe");
        assert_eq!(host.args, vec!["--profile=win"]);
        assert_eq!(
            host.env.get("CODEX_HOME").map(String::as_str),
            Some(r"C:\Users\me\.codex")
        );

        assert!(wsl.enabled);
        assert_eq!(wsl.command, "codex");
        assert!(wsl.args.is_empty());
        assert!(wsl.env.is_empty());
        assert!(codex.is_enabled_in_any_scope(true));
        assert!(!codex.is_enabled_in_any_scope(false));

        // Mutating WSL leaves Host untouched.
        let mut wsl_env = BTreeMap::new();
        wsl_env.insert("CODEX_HOME".into(), "/home/me/.codex".into());
        codex.set_connection_for_scope(
            ProviderEnvScope::Wsl,
            Some("/home/me/.local/bin/codex".into()),
            vec!["--profile=linux".into()],
            wsl_env,
            true,
        );
        codex.set_enabled_for_scope(ProviderEnvScope::Wsl, false, true);

        let host_after = codex.for_scope(ProviderEnvScope::Host);
        let wsl_after = codex.for_scope(ProviderEnvScope::Wsl);
        assert_eq!(host_after.command, r"C:\tools\codex.exe");
        assert_eq!(host_after.args, vec!["--profile=win"]);
        assert!(!wsl_after.enabled);
        assert_eq!(wsl_after.command, "/home/me/.local/bin/codex");
        assert_eq!(wsl_after.args, vec!["--profile=linux"]);
        assert_eq!(
            wsl_after.env.get("CODEX_HOME").map(String::as_str),
            Some("/home/me/.codex")
        );

        // Idempotent for_scope(Wsl)
        assert_eq!(
            wsl_after.for_scope(ProviderEnvScope::Wsl).command,
            wsl_after.command
        );
        assert_eq!(
            wsl_after.for_scope(ProviderEnvScope::Wsl).args,
            wsl_after.args
        );
        assert_eq!(
            wsl_after.for_scope(ProviderEnvScope::Wsl).env,
            wsl_after.env
        );
    }

    #[test]
    fn host_mutators_do_not_create_wsl_overrides_without_wsl() {
        let mut cfg = AppConfig::default();
        let claude = cfg.providers.iter_mut().find(|p| p.id == "claude").unwrap();
        claude.set_command_for_scope(ProviderEnvScope::Host, "/opt/bin/claude".into(), false);
        claude.set_enabled_for_scope(ProviderEnvScope::Host, false, false);
        assert!(claude.wsl.is_none());
    }

    #[test]
    fn legacy_windows_install_path_falls_back_to_unix_cmd_in_wsl() {
        let mut cfg = AppConfig::default();
        let agy = cfg
            .providers
            .iter_mut()
            .find(|p| p.id == "antigravity")
            .unwrap();
        agy.command = r"C:\Users\me\AppData\Local\agy\bin\agy.exe".into();
        assert!(agy.wsl.is_none());

        assert_eq!(
            agy.for_scope(ProviderEnvScope::Host).command,
            r"C:\Users\me\AppData\Local\agy\bin\agy.exe"
        );
        assert_eq!(agy.for_scope(ProviderEnvScope::Wsl).command, "agy");

        // /mnt/c/... is a Linux path inside WSL and must not be stripped.
        agy.command = "/mnt/c/tools/agy".into();
        assert_eq!(
            agy.for_scope(ProviderEnvScope::Wsl).command,
            "/mnt/c/tools/agy"
        );
    }

    #[test]
    fn custom_acp_for_scope_enables_only_target_scope_on_windows() {
        let win_only = ProviderConfig::new_custom_acp_for_scope(
            "custom-win".into(),
            "Custom Win".into(),
            r"C:\agents\my-acp.exe".into(),
            vec!["--stdio".into()],
            BTreeMap::new(),
            String::new(),
            ProviderEnvScope::Host,
            true,
        );
        assert!(win_only.for_scope(ProviderEnvScope::Host).enabled);
        assert!(!win_only.for_scope(ProviderEnvScope::Wsl).enabled);

        let wsl_only = ProviderConfig::new_custom_acp_for_scope(
            "custom-wsl".into(),
            "Custom WSL".into(),
            "/usr/local/bin/my-acp".into(),
            vec!["--stdio".into()],
            BTreeMap::new(),
            String::new(),
            ProviderEnvScope::Wsl,
            true,
        );
        assert!(!wsl_only.for_scope(ProviderEnvScope::Host).enabled);
        assert!(wsl_only.for_scope(ProviderEnvScope::Wsl).enabled);
    }

    #[test]
    fn env_pairs_round_trip_with_windows_spaces() {
        use crate::models::{format_env_pairs, parse_env_pairs};

        let mut env = BTreeMap::new();
        env.insert("FOO".into(), r"C:\Program Files\Bar".into());
        env.insert("SIMPLE".into(), "123".into());
        env.insert("EMPTY".into(), String::new());

        let formatted = format_env_pairs(&env);
        let parsed = parse_env_pairs(&formatted);
        assert_eq!(parsed, env);

        // User-typed unescaped single-backslash Windows path inside quotes also works.
        let direct = parse_env_pairs(r#"FOO="C:\Program Files\Bar" BAR='a b'"#);
        assert_eq!(
            direct.get("FOO").map(String::as_str),
            Some(r"C:\Program Files\Bar")
        );
        assert_eq!(direct.get("BAR").map(String::as_str), Some("a b"));
    }
}

/// How long idle sessions and cleared Quests stay in the main lists before
/// being archived. `0` turns automatic archiving off. Archived items are
/// deleted only by the user from Settings → Archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionConfig {
    /// Days without activity before a session (or a cleared Quest with its
    /// sessions) is archived: hidden, and restorable from Settings.
    #[serde(default = "default_retention_days")]
    pub archive_after_days: u32,
}

/// The longest retention step offered (about ten years).
pub const MAX_RETENTION_DAYS: u32 = 3650;

fn default_retention_days() -> u32 {
    14
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            archive_after_days: default_retention_days(),
        }
    }
}

impl RetentionConfig {
    /// Days before archiving, or `None` when archiving is off.
    pub fn archive_after(&self) -> Option<u32> {
        (self.archive_after_days > 0).then(|| self.archive_after_days.min(MAX_RETENTION_DAYS))
    }
}

#[cfg(test)]
mod sidebar_width_tests {
    use super::AppConfig;

    #[test]
    fn sidebar_widths_default_to_none_and_round_trip() {
        // Legacy config without sidebar width fields loads both as None.
        let legacy: AppConfig = toml::from_str("").expect("empty config should deserialize");
        assert_eq!(legacy.left_sidebar_width, None);
        assert_eq!(legacy.right_sidebar_width, None);

        // None fields are omitted when serialized.
        let serialized_default = toml::to_string(&legacy).expect("serialize default");
        assert!(!serialized_default.contains("left_sidebar_width"));
        assert!(!serialized_default.contains("right_sidebar_width"));

        // Explicit values round-trip cleanly.
        let mut custom = AppConfig::default();
        custom.left_sidebar_width = Some(312.5);
        custom.right_sidebar_width = Some(480.0);
        let raw = toml::to_string(&custom).expect("serialize custom");
        let parsed: AppConfig = toml::from_str(&raw).expect("deserialize custom");
        assert_eq!(parsed.left_sidebar_width, Some(312.5));
        assert_eq!(parsed.right_sidebar_width, Some(480.0));
    }

    #[test]
    fn legacy_read_only_default_workdir_migrates_approval_mode_to_plan() {
        let raw = r#"
default_workdir_mode = "read_only"
default_approval_mode = "full_access"
"#;
        let mut cfg: AppConfig = toml::from_str(raw).expect("parse legacy config");
        cfg.migrate_legacy_read_only_workdir(raw);
        assert_eq!(cfg.default_workdir_mode, crate::WorkdirMode::Shared);
        assert_eq!(cfg.default_approval_mode, crate::ApprovalMode::Plan);

        let shared_raw = r#"
default_workdir_mode = "shared"
default_approval_mode = "full_access"
"#;
        let mut shared_cfg: AppConfig = toml::from_str(shared_raw).expect("parse shared config");
        shared_cfg.migrate_legacy_read_only_workdir(shared_raw);
        assert_eq!(shared_cfg.default_workdir_mode, crate::WorkdirMode::Shared);
        assert_eq!(
            shared_cfg.default_approval_mode,
            crate::ApprovalMode::FullAccess
        );
    }
}
