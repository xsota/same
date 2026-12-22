mod chat_inline_state;
pub mod config;
pub mod consolidation;
pub mod context;
pub mod event_gateway;
pub mod events;
pub mod extension_storage;
pub mod extensions;
pub mod mcp;
pub mod memory;
pub mod models;
pub mod paths;
pub mod provider_version;
pub mod retention;
pub mod scratch;
pub mod skills;
pub mod storage;
mod storage_extensions;
pub mod worktree;

pub use config::{
    AppConfig, AppPaths, ColorTheme, ExecMode, Language, MemoryConfig, ProjectMemoryConfig,
    RetentionConfig, SubmitKey, ThemeMode, MAX_CONCURRENT_SESSIONS, MAX_FONT_SIZE,
    MAX_RETENTION_DAYS, MIN_CONCURRENT_SESSIONS, MIN_FONT_SIZE,
};
pub use consolidation::{
    apply_consolidation_plan, apply_consolidation_plan_as, build_project_consolidation_prompt,
    build_session_consolidation_prompt, parse_consolidation_output,
    same_memory_consolidation_system_skill_md, ConsolidationApplyReport, ConsolidationKind,
    ConsolidationPlan, ConsolidationProposalDraft, ConsolidationRunRecord,
};
pub use context::{
    ContextManager, HandoffPayload, HandoffRequest, DEFAULT_FULL_BUDGET_TOKENS,
    DEFAULT_SMART_BUDGET_TOKENS,
};
pub use event_gateway::{EventGateway, ExtensionSubscriptionPolicy};
pub use events::{EventBus, SameEvent};
pub use extension_storage::{
    ExtensionDataSnapshot, ExtensionStorageHandle, InstalledExtensionRecord,
};
pub use extensions::{
    CapabilityGrant, ExtensionDescriptor, ExtensionEntry, ExtensionId, ExtensionKind,
    ExtensionLogEntry, ExtensionLogLevel, ExtensionManifest, ExtensionRegistry,
    ExtensionRuntimeStatus, ExtensionState, LocalizedText, OFFICIAL_EXTENSION_NAMESPACE,
};
pub use mcp::{
    export_mcp_servers_json, looks_like_secret_key, parse_mcp_servers_json, McpAuthType,
    McpCallLog, McpExecMode, McpImportedServer, McpPermissionMode, McpProfile, McpScope,
    McpSecretBundle, McpServerAssignment, McpServerConfig, McpToolInfo, McpToolRule,
    McpTransportKind, DEFAULT_MCP_TIMEOUT_SECS,
};
pub use memory::{
    build_memory_snippet, escape_like_pattern, same_memory_system_skill_md, sanitize_fts5_query,
    tool_output_contains_personal_memory, MemoryApprovalStatus, MemoryCategory,
    MemoryContextBuilder, MemoryInjectionOptions, MemoryInjectionPayload, MemoryItem, MemoryScope,
    MemorySearchHit, MemorySearchQuery, MemorySourceKind, MemoryStatus,
    DEFAULT_MEMORY_INJECT_BUDGET_TOKENS, MAX_MEMORY_INJECT_BUDGET_TOKENS,
    MIN_MEMORY_INJECT_BUDGET_TOKENS,
};
pub use models::*;
pub use provider_version::{
    extract_semver, is_newer_semver, CompatibilityStatus, InstallMethod, LatestVersionInfo,
    ProviderInstallationInfo, ProviderUpdateConfig, ProviderUpdateStatus, ProviderVersionState,
    ReleaseChannel, SemVer, DEFAULT_PROVIDER_CACHE_TTL_MINUTES,
    DEFAULT_PROVIDER_CHECK_INTERVAL_MINUTES, MAX_PROVIDER_CHECK_INTERVAL_MINUTES,
    MIN_PROVIDER_CHECK_INTERVAL_MINUTES,
};
pub use retention::{ArchivedItem, ArchivedKind, RetentionReport};
pub use skills::{
    EffectiveSkillState, ExternalSkill, ImportCandidate, ImportConflictPolicy, ImportPreview,
    ParsedSkillMd, RelatedFileInfo, ResolvedSkillEntry, Skill, SkillAssignment, SkillConflict,
    SkillConflictKind, SkillDeployment, SkillDeploymentMethod, SkillDeploymentStatus, SkillManager,
    SkillOrigin, SkillResolution, SkillScope, SkillSourceType, SkillValidationIssue,
    SkillValidationReport, ValidationSeverity,
};
pub use storage::Storage;
pub use storage_extensions::{
    ExtensionMigration, ExtensionSchema, SessionGroupHooks, StorageExtensions,
};
pub use worktree::{
    create_worktree, current_branch, current_head_commit, default_worktree_path,
    has_uncommitted_changes, is_git_repo, list_branches, list_worktrees, merge_worktree_branch,
    remove_worktree, repo_root, unique_worktree_branch, WorktreeInfo,
};
