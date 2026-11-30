//! Orchestrates provider CLI detection, version checking, compatibility
//! evaluation, safe updates with session protection, and post-update
//! rediscovery.

use crate::discovery::Discovered;
use crate::manager::{AgentManager, ProviderCheckResult};
use crate::provider_updates::checker::ProviderVersionChecker;
use crate::provider_updates::compatibility::ProviderCompatibilityChecker;
use crate::provider_updates::detector::ProviderInstallationDetector;
use crate::provider_updates::spec::{resolve_spec, resolve_update_command};
use crate::provider_updates::updater::ProviderUpdater;
use anyhow::{bail, Result};
use chrono::Utc;
use same_acp::exec::{clear_path_cache, resolve_target, ExecPreference};
use same_core::{
    is_newer_semver, CompatibilityStatus, ProviderConfig, ProviderUpdateStatus,
    ProviderVersionState, ReleaseChannel,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Result of updating a single provider, including refreshed check & model
/// discovery data so the UI can synchronize immediately.
#[derive(Debug, Clone)]
pub struct ProviderUpdateOutcome {
    pub state: ProviderVersionState,
    pub check: Option<ProviderCheckResult>,
    pub discovered: Option<Discovered>,
    pub target_label: String,
}

/// Coordinates installation detection, version checking, compatibility checks,
/// safe update execution, duplicate-update prevention, and post-update
/// rediscovery for all providers.
#[derive(Clone)]
pub struct ProviderUpdateManager {
    detector: ProviderInstallationDetector,
    checker: ProviderVersionChecker,
    compatibility: ProviderCompatibilityChecker,
    updater: ProviderUpdater,
    states: Arc<Mutex<HashMap<String, ProviderVersionState>>>,
    in_flight_updates: Arc<Mutex<HashSet<String>>>,
}

impl ProviderUpdateManager {
    pub fn new(cache_path: Option<PathBuf>) -> Self {
        Self {
            detector: ProviderInstallationDetector::new(),
            checker: ProviderVersionChecker::new(cache_path),
            compatibility: ProviderCompatibilityChecker::new(),
            updater: ProviderUpdater::new(),
            states: Arc::new(Mutex::new(HashMap::new())),
            in_flight_updates: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn cached_state(&self, provider_id: &str) -> Option<ProviderVersionState> {
        self.states.lock().ok()?.get(provider_id).cloned()
    }

    pub fn is_updating(&self, provider_id: &str) -> bool {
        self.in_flight_updates
            .lock()
            .map(|g| g.contains(provider_id))
            .unwrap_or(false)
    }

    /// Detects installation and checks for updates for a single provider.
    pub async fn check_provider(
        &self,
        provider: &ProviderConfig,
        exec: ExecPreference,
        cwd: &Path,
        cache_ttl_minutes: u64,
        force: bool,
    ) -> ProviderVersionState {
        let target = resolve_target(exec, cwd).await;
        let installation = self.detector.detect(provider, &target, cwd).await;
        let spec = resolve_spec(provider);

        let previous = self.cached_state(&provider.id);
        let prev_log = previous.as_ref().and_then(|s| s.last_update_log.clone());
        let prev_err = previous.as_ref().and_then(|s| s.last_update_error.clone());
        let prev_updated_at = previous.as_ref().and_then(|s| s.last_updated_at);

        let mut latest = None;
        let mut check_error = None;
        if let Some(spec) = spec {
            match self
                .checker
                .fetch_latest(spec, ReleaseChannel::Stable, cache_ttl_minutes, force)
                .await
            {
                Ok(info) => latest = info,
                Err(err) => check_error = Some(format!("{err:#}")),
            }
        }

        let compatibility = self
            .compatibility
            .evaluate(spec, installation.current_version.as_deref());

        let update_cmd = if installation.installed {
            resolve_update_command(
                provider,
                spec,
                &installation.install_method,
                installation.install_detail.as_deref(),
            )
        } else {
            None
        };

        let release_notes_url = latest
            .as_ref()
            .and_then(|l| l.release_notes_url.clone())
            .or_else(|| spec.and_then(|s| s.release_notes_url.map(str::to_string)));

        let manual_update_hint = spec.map(|s| s.manual_update_hint.to_string()).or_else(|| {
            Some(format!(
                "Update '{}' manually using the method you originally used to install it.",
                provider.command
            ))
        });

        let status = compute_status(
            &installation,
            latest.as_ref(),
            &compatibility,
            update_cmd.is_some(),
            check_error.is_some(),
            spec.is_some_and(|s| !s.version_sources.is_empty()),
        );

        let state = ProviderVersionState {
            provider_id: provider.id.clone(),
            status,
            installation,
            latest,
            compatibility,
            update_command: update_cmd.map(|c| c.display),
            manual_update_hint,
            release_notes_url,
            checked_at: Some(Utc::now()),
            check_error,
            last_update_log: prev_log,
            last_update_error: prev_err,
            last_updated_at: prev_updated_at,
        };

        if let Ok(mut guard) = self.states.lock() {
            guard.insert(provider.id.clone(), state.clone());
        }
        state
    }

    /// Executes a safe update for `provider`, enforcing duplicate-run prevention
    /// and active-session protection, then restarts idle provider processes and
    /// re-detects version, auth, capabilities, and models.
    pub async fn update_provider(
        &self,
        provider: &ProviderConfig,
        agent_manager: &AgentManager,
        exec: ExecPreference,
        cwd: &Path,
        cache_ttl_minutes: u64,
    ) -> Result<ProviderUpdateOutcome> {
        // Guard 1: protect active sessions/subagents using this provider.
        let active = agent_manager.active_sessions_for_provider(&provider.id);
        if !active.is_empty() {
            bail!(
                "Cannot update '{}' while {} active session(s) are running. Wait for them to finish or stop them first.",
                provider.name,
                active.len()
            );
        }

        // Guard 2: prevent duplicate concurrent updates for the same provider.
        {
            let mut inflight = self.in_flight_updates.lock().unwrap();
            if !inflight.insert(provider.id.clone()) {
                bail!("An update for '{}' is already in progress.", provider.name);
            }
        }
        let _inflight_guard = InFlightGuard {
            set: self.in_flight_updates.clone(),
            provider_id: provider.id.clone(),
        };

        // Re-detect installation right before updating so we always respect the
        // current installation method.
        let target = resolve_target(exec, cwd).await;
        let installation = self.detector.detect(provider, &target, cwd).await;
        if !installation.installed {
            bail!("'{}' is not installed in {}.", provider.name, target.label());
        }

        let spec = resolve_spec(provider);
        let Some(cmd_spec) = resolve_update_command(
            provider,
            spec,
            &installation.install_method,
            installation.install_detail.as_deref(),
        ) else {
            let hint = spec
                .map(|s| s.manual_update_hint)
                .unwrap_or("Update this CLI manually using its original package manager.");
            bail!(
                "Automatic update is not supported for '{}' ({}). {hint}",
                provider.name,
                installation.install_method.label()
            );
        };

        // Re-check active sessions right before spawning the updater.
        if agent_manager.has_active_sessions_for_provider(&provider.id) {
            bail!(
                "Cannot update '{}' because a session started using it.",
                provider.name
            );
        }

        let exec_res = self
            .updater
            .run_update(&cmd_spec, &target, cwd, &provider.env)
            .await;

        let (succeeded, log_text, err_text) = match exec_res {
            Ok(out) => (out.success, Some(out.log), out.error),
            Err(e) => (false, Some(format!("$ {}\nError: {e:#}\n", cmd_spec.display)), Some(format!("{e:#}"))),
        };

        if succeeded {
            // Restart idle pooled connections so subsequent turns pick up the new binary.
            agent_manager
                .restart_provider_processes(&provider.id, provider.kind)
                .await;
            clear_path_cache();
        }

        // Re-detect installation, version, auth, capabilities, and models.
        let mut new_state = self
            .check_provider(provider, exec, cwd, cache_ttl_minutes, true)
            .await;
        new_state.last_update_log = log_text;
        new_state.last_update_error = err_text.clone();
        if succeeded {
            new_state.last_updated_at = Some(Utc::now());
        } else {
            new_state.status = ProviderUpdateStatus::UpdateFailed;
        }
        if let Ok(mut guard) = self.states.lock() {
            guard.insert(provider.id.clone(), new_state.clone());
        }

        let check = Some(agent_manager.check_provider(provider, exec, cwd).await);
        let (target_label, discovered) = if succeeded {
            let (label, res) = agent_manager.discover_models(provider, exec, cwd).await;
            (label, res.ok())
        } else {
            (target.label(), None)
        };

        Ok(ProviderUpdateOutcome {
            state: new_state,
            check,
            discovered,
            target_label,
        })
    }
}

struct InFlightGuard {
    set: Arc<Mutex<HashSet<String>>>,
    provider_id: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.set.lock() {
            guard.remove(&self.provider_id);
        }
    }
}

fn compute_status(
    installation: &same_core::ProviderInstallationInfo,
    latest: Option<&same_core::LatestVersionInfo>,
    compatibility: &CompatibilityStatus,
    has_auto_update_cmd: bool,
    had_check_error: bool,
    has_version_source: bool,
) -> ProviderUpdateStatus {
    if !installation.installed {
        return ProviderUpdateStatus::NotInstalled;
    }

    if matches!(compatibility, CompatibilityStatus::Incompatible { .. }) {
        return ProviderUpdateStatus::Incompatible;
    }

    if let (Some(current), Some(latest_info)) = (
        installation.current_version.as_deref(),
        latest,
    ) {
        if is_newer_semver(&latest_info.version, current) {
            return if has_auto_update_cmd {
                ProviderUpdateStatus::UpdateAvailable
            } else {
                ProviderUpdateStatus::ManualUpdateRequired
            };
        }
        return ProviderUpdateStatus::UpToDate;
    }

    if had_check_error {
        return ProviderUpdateStatus::CheckFailed;
    }

    if !has_version_source {
        return if matches!(compatibility, CompatibilityStatus::Unknown) {
            ProviderUpdateStatus::CompatibilityUnknown
        } else {
            ProviderUpdateStatus::UpToDate
        };
    }

    ProviderUpdateStatus::CompatibilityUnknown
}

#[cfg(test)]
mod tests {
    use super::*;
    use same_core::{InstallMethod, LatestVersionInfo, ProviderInstallationInfo};

    fn installed(ver: &str, method: InstallMethod) -> ProviderInstallationInfo {
        ProviderInstallationInfo {
            installed: true,
            executable_path: Some("/usr/local/bin/codex".into()),
            resolved_path: None,
            other_paths: vec![],
            current_version: Some(ver.into()),
            raw_version_output: Some(ver.into()),
            install_method: method,
            install_detail: None,
            target: "Local".into(),
        }
    }

    fn latest(ver: &str) -> LatestVersionInfo {
        LatestVersionInfo {
            version: ver.into(),
            release_notes_url: None,
            source: "npm:@openai/codex".into(),
            published_at: None,
            is_prerelease: false,
        }
    }

    #[test]
    fn computes_expected_statuses() {
        let info = installed("0.172.0", InstallMethod::Volta);
        let lat = latest("0.173.0");
        assert_eq!(
            compute_status(&info, Some(&lat), &CompatibilityStatus::Compatible, true, false, true),
            ProviderUpdateStatus::UpdateAvailable
        );
        assert_eq!(
            compute_status(&info, Some(&lat), &CompatibilityStatus::Compatible, false, false, true),
            ProviderUpdateStatus::ManualUpdateRequired
        );
        assert_eq!(
            compute_status(
                &installed("0.173.0", InstallMethod::Volta),
                Some(&lat),
                &CompatibilityStatus::Compatible,
                true,
                false,
                true
            ),
            ProviderUpdateStatus::UpToDate
        );
        assert_eq!(
            compute_status(
                &info,
                Some(&lat),
                &CompatibilityStatus::Incompatible { reason: "old".into() },
                true,
                false,
                true
            ),
            ProviderUpdateStatus::Incompatible
        );
        assert_eq!(
            compute_status(&info, None, &CompatibilityStatus::Compatible, true, true, true),
            ProviderUpdateStatus::CheckFailed
        );
    }
}
