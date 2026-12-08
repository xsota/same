//! Orchestrates provider CLI detection, version checking, compatibility
//! evaluation, safe updates with session protection, and post-update
//! rediscovery.

use crate::discovery::Discovered;
use crate::manager::{AgentManager, ProviderCheckResult};
use crate::provider_updates::checker::ProviderVersionChecker;
use crate::provider_updates::compatibility::ProviderCompatibilityChecker;
use crate::provider_updates::detector::{executable_identity, ProviderInstallationDetector};
use crate::provider_updates::spec::{installation_key, resolve_spec, resolve_update_command};
use crate::provider_updates::updater::ProviderUpdater;
use anyhow::{bail, Result};
use chrono::Utc;
use same_acp::exec::{clear_path_cache, resolve_target, ExecPreference};
use same_core::{
    is_newer_semver, CompatibilityStatus, ProviderConfig, ProviderEnvScope, ProviderUpdateStatus,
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
    pub previous_version: Option<String>,
    /// `true` when the detected binary version actually changed (or a newer
    /// version was verified) after running the update command.
    pub version_changed: bool,
    /// `true` when the post-update binary was verified (version changed, or it
    /// is confirmed to match the latest upstream release). `false` means the
    /// command succeeded but the result could not be confirmed.
    pub verified: bool,
    pub affected_ids: Vec<String>,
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
    states: Arc<Mutex<HashMap<(ProviderEnvScope, String), ProviderVersionState>>>,
    in_flight_updates: Arc<Mutex<HashSet<(ProviderEnvScope, String)>>>,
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

    pub fn cached_state_for_scope(
        &self,
        scope: ProviderEnvScope,
        provider_id: &str,
    ) -> Option<ProviderVersionState> {
        self.states
            .lock()
            .ok()?
            .get(&(scope, provider_id.to_string()))
            .cloned()
    }

    pub fn cached_state(&self, provider_id: &str) -> Option<ProviderVersionState> {
        self.cached_state_for_scope(ProviderEnvScope::Host, provider_id)
    }

    pub fn is_updating_for_scope(&self, scope: ProviderEnvScope, provider_id: &str) -> bool {
        self.in_flight_updates
            .lock()
            .map(|g| g.contains(&(scope, provider_id.to_string())))
            .unwrap_or(false)
    }

    pub fn is_updating(&self, provider_id: &str) -> bool {
        self.is_updating_for_scope(ProviderEnvScope::Host, provider_id)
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
        let scope = crate::env_scope_for_target(&target);
        let provider = provider.for_scope(scope);
        let installation = self.detector.detect(&provider, &target, cwd).await;
        let spec = resolve_spec(&provider);

        let previous = self.cached_state_for_scope(scope, &provider.id);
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
                &provider,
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
            guard.insert((scope, provider.id.clone()), state.clone());
        }
        state
    }

    /// Executes a safe update for `provider`, enforcing duplicate-run prevention
    /// and active-session protection, then restarts idle provider processes and
    /// re-detects version, auth, capabilities, and models.
    ///
    /// Other configured providers sharing this CLI are protected and restarted together.
    pub async fn update_provider(
        &self,
        provider: &ProviderConfig,
        other_providers: &[ProviderConfig],
        agent_manager: &AgentManager,
        exec: ExecPreference,
        cwd: &Path,
        cache_ttl_minutes: u64,
    ) -> Result<ProviderUpdateOutcome> {
        let target = resolve_target(exec, cwd).await;
        let scope = crate::env_scope_for_target(&target);
        let provider = provider.for_scope(scope);
        let scoped_others: Vec<ProviderConfig> = other_providers
            .iter()
            .map(|other| other.for_scope(scope))
            .collect();
        let identity = executable_identity(&provider, &target, cwd).await;
        let key = installation_key(&provider.command);
        let mut affected = vec![&provider];
        for other in scoped_others.iter().filter(|other| other.id != provider.id) {
            let same_cli = if installation_key(&other.command) == key {
                true
            } else if let Some(identity) = &identity {
                executable_identity(other, &target, cwd)
                    .await
                    .is_some_and(|other| identity.matches(&other))
            } else {
                false
            };
            if same_cli {
                affected.push(other);
            }
        }
        let affected_ids: Vec<String> = affected.iter().map(|p| p.id.clone()).collect();

        // Guard 1: atomically reserve every alias of this installation against
        // new prompt turns and active sessions in `AgentManager`, holding the
        // reservation until the update command and idle restarts both finish.
        let update_reservation = agent_manager.reserve_provider_update(&affected_ids, identity)?;

        // Guard 2: prevent duplicate concurrent updates of the same installation.
        let inflight_key = (scope, installation_key(&provider.command));
        {
            let mut inflight = self.in_flight_updates.lock().unwrap();
            if !inflight.insert(inflight_key.clone()) {
                bail!("An update for '{}' is already in progress.", provider.name);
            }
        }
        let _inflight_guard = InFlightGuard {
            set: self.in_flight_updates.clone(),
            key: inflight_key,
        };

        // Re-detect installation right before updating so we always respect the
        // current installation method.
        let installation = self.detector.detect(&provider, &target, cwd).await;
        if !installation.installed {
            bail!(
                "'{}' is not installed in {}.",
                provider.name,
                target.label()
            );
        }
        let previous_version = installation.current_version.clone();

        let spec = resolve_spec(&provider);
        let Some(cmd_spec) = resolve_update_command(
            &provider,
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

        let exec_res = self
            .updater
            .run_update(&cmd_spec, &target, cwd, &provider.env)
            .await;

        let (succeeded, log_text, err_text) = match exec_res {
            Ok(out) => (out.success, Some(out.log), out.error),
            Err(e) => (
                false,
                Some(format!("$ {}\nError: {e:#}\n", cmd_spec.display)),
                Some(format!("{e:#}")),
            ),
        };

        if succeeded {
            // Restart idle pooled connections for every alias of this
            // installation while the update reservation still blocks new turns.
            for p in &affected {
                agent_manager
                    .restart_provider_processes(&p.id, p.kind)
                    .await;
            }
            clear_path_cache();
        }

        // Release the prompt-blocking reservation before running read-only
        // post-update rediscovery (check_provider / discover_models).
        drop(update_reservation);

        // Re-detect installation, version, auth, capabilities, and models.
        let mut new_state = self
            .check_provider(&provider, exec, cwd, cache_ttl_minutes, true)
            .await;
        let after_version = new_state.installation.current_version.clone();
        let (advanced, downgraded) = match (previous_version.as_deref(), after_version.as_deref()) {
            (Some(before), Some(after)) => (
                is_newer_semver(after, before),
                is_newer_semver(before, after),
            ),
            _ => (false, false),
        };
        let version_changed = advanced || downgraded;
        let confirmed_latest = match (after_version.as_deref(), new_state.latest.as_ref()) {
            (Some(cur), Some(lat)) => Some(!is_newer_semver(&lat.version, cur)),
            _ => None,
        };

        new_state.last_update_log = log_text;
        let mut verified = false;
        if !succeeded {
            new_state.last_update_error = err_text;
            new_state.status = ProviderUpdateStatus::UpdateFailed;
        } else if !new_state.installation.installed || after_version.is_none() {
            new_state.last_update_error = Some(
                "Update command exited successfully, but the active binary is missing or its version could not be read afterwards."
                    .to_string(),
            );
            new_state.status = ProviderUpdateStatus::UpdateFailed;
        } else if downgraded {
            new_state.last_update_error =
                Some("The active CLI version decreased after the update.".to_string());
            new_state.status = ProviderUpdateStatus::UpdateFailed;
        } else if confirmed_latest == Some(false) {
            let cur = after_version.as_deref().unwrap_or("unknown");
            let lat = new_state
                .latest
                .as_ref()
                .map(|l| l.version.as_str())
                .unwrap_or("latest");
            new_state.last_update_error = Some(format!(
                "Update command exited successfully, but the active binary is still v{cur} (latest: v{lat}). Another installation on PATH may take precedence."
            ));
            new_state.status = ProviderUpdateStatus::UpdateFailed;
        } else if confirmed_latest.unwrap_or(advanced) {
            verified = true;
            new_state.last_update_error = None;
            if version_changed {
                new_state.last_updated_at = Some(Utc::now());
            }
        } else {
            // Unchanged version and no upstream release to compare against
            // (e.g. no public feed, or the forced latest check failed).
            let cur = after_version.as_deref().unwrap_or("unknown");
            new_state.last_update_error = Some(format!(
                "Update command completed, but the active version (v{cur}) could not be verified as newer or current."
            ));
        }
        if let Ok(mut guard) = self.states.lock() {
            guard.insert((scope, provider.id.clone()), new_state.clone());
        }

        let check = Some(agent_manager.check_provider(&provider, exec, cwd).await);
        let (target_label, discovered) = if succeeded {
            let (label, res) = agent_manager.discover_models(&provider, exec, cwd).await;
            (label, res.ok())
        } else {
            (target.label(), None)
        };

        Ok(ProviderUpdateOutcome {
            state: new_state,
            check,
            discovered,
            target_label,
            previous_version,
            version_changed,
            verified,
            affected_ids,
        })
    }
}

struct InFlightGuard {
    set: Arc<Mutex<HashSet<(ProviderEnvScope, String)>>>,
    key: (ProviderEnvScope, String),
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.set.lock() {
            guard.remove(&self.key);
        }
    }
}

fn compute_status(
    installation: &same_core::ProviderInstallationInfo,
    latest: Option<&same_core::LatestVersionInfo>,
    compatibility: &CompatibilityStatus,
    has_auto_update_cmd: bool,
    had_check_error: bool,
) -> ProviderUpdateStatus {
    if !installation.installed {
        return ProviderUpdateStatus::NotInstalled;
    }

    if matches!(compatibility, CompatibilityStatus::Incompatible { .. }) {
        return ProviderUpdateStatus::Incompatible;
    }

    if let (Some(current), Some(latest_info)) = (installation.current_version.as_deref(), latest) {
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
            compute_status(
                &info,
                Some(&lat),
                &CompatibilityStatus::Compatible,
                true,
                false
            ),
            ProviderUpdateStatus::UpdateAvailable
        );
        assert_eq!(
            compute_status(
                &info,
                Some(&lat),
                &CompatibilityStatus::Compatible,
                false,
                false
            ),
            ProviderUpdateStatus::ManualUpdateRequired
        );
        assert_eq!(
            compute_status(
                &installed("0.173.0", InstallMethod::Volta),
                Some(&lat),
                &CompatibilityStatus::Compatible,
                true,
                false
            ),
            ProviderUpdateStatus::UpToDate
        );
        assert_eq!(
            compute_status(
                &info,
                Some(&lat),
                &CompatibilityStatus::Incompatible {
                    reason: "old".into()
                },
                true,
                false
            ),
            ProviderUpdateStatus::Incompatible
        );
        assert_eq!(
            compute_status(&info, None, &CompatibilityStatus::Compatible, true, true),
            ProviderUpdateStatus::CheckFailed
        );
        assert_eq!(
            compute_status(&info, None, &CompatibilityStatus::Compatible, true, false),
            ProviderUpdateStatus::CompatibilityUnknown
        );
    }
}
