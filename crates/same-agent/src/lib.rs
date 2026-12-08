pub mod adapters;
pub mod claude;
pub mod codex;
pub mod consolidation;
pub mod diff;
pub mod discovery;
pub mod manager;
pub mod mcp;
pub mod permissions;
pub mod process;
pub mod provider_updates;
pub mod quota;
pub mod skills;
pub mod slash;
pub mod stats;

pub use consolidation::{
    consolidate_project_memories, consolidate_quest, consolidate_session, triage_member_permission,
    ConsolidationOutcome, LeaderPermissionTriageDecision, LeaderPermissionTriageInput,
    LeaderPermissionTriageResult,
};
pub use manager::{
    classify_provider_error, is_claude_subscription_error, is_quota_exceeded_error, AgentManager,
    InteractiveLoginEvent, InteractiveLoginHandle, PromptRequest, PromptSkillSync,
    ProviderAuthStatus, ProviderCheckResult, ProviderSetup, SetupOutcome,
};
pub use mcp::{prepare_mcp_delivery, McpDeliveryPlan, PromptMcpContext};
pub use provider_updates::{
    ProviderCompatibilityChecker, ProviderInstallationDetector, ProviderUpdateExecution,
    ProviderUpdateManager, ProviderUpdateOutcome, ProviderUpdateSpec, ProviderUpdater,
    ProviderVersionChecker, UpdateCommandSpec,
};
pub use same_acp::exec::{self, ExecPreference, ExecTarget};
pub use skills::{
    discover_external_skills, generate_skill_draft, provider_skill_method, GeneratedSkillDraft,
    SkillDeliveryPlan, SkillSynchronizer,
};

mod acp_profile;
pub mod grok;
pub use slash::{codex_slash_commands, parse_codex_command, CodexCommand, CodexReviewTarget};

pub fn env_scope_for_target(target: &ExecTarget) -> same_core::ProviderEnvScope {
    if target.is_wsl() {
        same_core::ProviderEnvScope::Wsl
    } else {
        same_core::ProviderEnvScope::Host
    }
}

pub fn predicted_env_scope(
    pref: ExecPreference,
    cwd: &std::path::Path,
) -> same_core::ProviderEnvScope {
    if exec::predicted_is_wsl(pref, cwd) {
        same_core::ProviderEnvScope::Wsl
    } else {
        same_core::ProviderEnvScope::Host
    }
}
