use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::fmt;

/// Minimum allowed automatic provider version check interval (minutes).
pub const MIN_PROVIDER_CHECK_INTERVAL_MINUTES: u64 = 15;
/// Maximum allowed automatic provider version check interval (minutes, 7 days).
pub const MAX_PROVIDER_CHECK_INTERVAL_MINUTES: u64 = 10_080;
/// Default automatic provider version check interval (minutes, 6 hours).
pub const DEFAULT_PROVIDER_CHECK_INTERVAL_MINUTES: u64 = 360;
/// Default cache TTL for remote latest-version lookups (minutes).
pub const DEFAULT_PROVIDER_CACHE_TTL_MINUTES: u64 = 30;

/// User-configurable settings for provider CLI version checks and updates.
/// Completely separated from SAME's own application updater.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderUpdateConfig {
    /// Whether to check provider CLI versions on startup and periodically.
    #[serde(default = "default_true")]
    pub auto_check_enabled: bool,
    /// Interval between background provider version checks, in minutes.
    #[serde(default = "default_check_interval_minutes")]
    pub check_interval_minutes: u64,
    /// Whether to automatically apply provider updates (disabled by default).
    #[serde(default)]
    pub auto_update_enabled: bool,
    /// Cache TTL for remote version checks to avoid excessive network requests.
    #[serde(default = "default_cache_ttl_minutes")]
    pub cache_ttl_minutes: u64,
}

fn default_true() -> bool {
    true
}

fn default_check_interval_minutes() -> u64 {
    DEFAULT_PROVIDER_CHECK_INTERVAL_MINUTES
}

fn default_cache_ttl_minutes() -> u64 {
    DEFAULT_PROVIDER_CACHE_TTL_MINUTES
}

impl Default for ProviderUpdateConfig {
    fn default() -> Self {
        Self {
            auto_check_enabled: true,
            check_interval_minutes: DEFAULT_PROVIDER_CHECK_INTERVAL_MINUTES,
            auto_update_enabled: false,
            cache_ttl_minutes: DEFAULT_PROVIDER_CACHE_TTL_MINUTES,
        }
    }
}

impl ProviderUpdateConfig {
    pub fn effective_check_interval_minutes(&self) -> u64 {
        self.check_interval_minutes.clamp(
            MIN_PROVIDER_CHECK_INTERVAL_MINUTES,
            MAX_PROVIDER_CHECK_INTERVAL_MINUTES,
        )
    }

    pub fn effective_cache_ttl_minutes(&self) -> u64 {
        self.cache_ttl_minutes.clamp(1, 1_440)
    }
}

/// Release channel preference (Phase 3 ready; defaults to `Stable`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseChannel {
    #[default]
    Stable,
    Prerelease,
    Nightly,
}

/// Detected installation method for a provider CLI.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallMethod {
    Npm,
    Pnpm,
    Yarn,
    Bun,
    Homebrew,
    Volta,
    Mise,
    Winget,
    Scoop,
    CliSelfUpdater,
    Other(String),
    #[default]
    Unknown,
}

impl InstallMethod {
    pub fn label(&self) -> &str {
        match self {
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::Yarn => "Yarn",
            Self::Bun => "Bun",
            Self::Homebrew => "Homebrew",
            Self::Volta => "Volta",
            Self::Mise => "mise",
            Self::Winget => "WinGet",
            Self::Scoop => "Scoop",
            Self::CliSelfUpdater => "CLI Updater",
            Self::Other(name) => name.as_str(),
            Self::Unknown => "Unknown",
        }
    }
}

/// Result of detecting a provider CLI installation in a target environment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInstallationInfo {
    pub installed: bool,
    /// The executable path actually used by SAME.
    pub executable_path: Option<String>,
    /// Resolved symlink target of `executable_path`, if different.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_path: Option<String>,
    /// Additional copies of the same CLI found on PATH (excluding `executable_path`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_paths: Vec<String>,
    /// Normalized semantic version string (e.g. `2.1.332`).
    pub current_version: Option<String>,
    /// Raw stdout/stderr snippet from `--version`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_version_output: Option<String>,
    pub install_method: InstallMethod,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_detail: Option<String>,
    /// Execution environment label (e.g. `"Local"`, `"Windows"`, `"WSL: Ubuntu"`).
    pub target: String,
}

/// Latest version metadata fetched from an official upstream source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatestVersionInfo {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_notes_url: Option<String>,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub is_prerelease: bool,
}

/// Compatibility evaluation between SAME and a provider CLI version (Phase 3 ready).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompatibilityStatus {
    Compatible,
    Incompatible { reason: String },
    #[default]
    Unknown,
}

/// High-level status displayed for each provider in the version management UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderUpdateStatus {
    #[default]
    Checking,
    UpToDate,
    UpdateAvailable,
    Updating,
    UpdateFailed,
    NotInstalled,
    ManualUpdateRequired,
    Incompatible,
    CompatibilityUnknown,
    CheckFailed,
}

impl ProviderUpdateStatus {
    pub fn has_actionable_update(self) -> bool {
        matches!(self, Self::UpdateAvailable | Self::ManualUpdateRequired)
    }

    pub fn is_auto_updatable(self) -> bool {
        matches!(self, Self::UpdateAvailable)
    }
}

/// Complete version/update snapshot for one provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderVersionState {
    pub provider_id: String,
    pub status: ProviderUpdateStatus,
    pub installation: ProviderInstallationInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<LatestVersionInfo>,
    #[serde(default)]
    pub compatibility: CompatibilityStatus,
    /// Display string of the safe update command that will be executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_command: Option<String>,
    /// Guidance shown when automatic update is not safely possible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_update_hint: Option<String>,
    /// Release notes URL (from latest release or provider spec fallback).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_notes_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_update_log: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_update_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_updated_at: Option<DateTime<Utc>>,
}

impl ProviderVersionState {
    pub fn checking(provider_id: impl Into<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            status: ProviderUpdateStatus::Checking,
            installation: ProviderInstallationInfo::default(),
            latest: None,
            compatibility: CompatibilityStatus::Unknown,
            update_command: None,
            manual_update_hint: None,
            release_notes_url: None,
            checked_at: None,
            check_error: None,
            last_update_log: None,
            last_update_error: None,
            last_updated_at: None,
        }
    }
}

/// Parsed semantic version supporting comparison and prerelease detection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    /// Empty means a stable release (higher precedence than any prerelease).
    pub prerelease: Vec<String>,
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw
            .trim()
            .trim_start_matches('v')
            .trim_start_matches('V');
        let without_build = trimmed.split('+').next()?;
        let (core, pre) = match without_build.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next().unwrap_or("0").parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        let prerelease = match pre {
            Some(p) if !p.is_empty() => p.split('.').map(str::to_string).collect(),
            _ => Vec::new(),
        };
        Some(Self {
            major,
            minor,
            patch,
            prerelease,
        })
    }

    pub fn is_prerelease(&self) -> bool {
        !self.prerelease.is_empty()
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.prerelease.is_empty() {
            write!(f, "-{}", self.prerelease.join("."))?;
        }
        Ok(())
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| {
                match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
                    (true, true) => Ordering::Equal,
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    (false, false) => {
                        for (a, b) in self.prerelease.iter().zip(other.prerelease.iter()) {
                            let ord = match (a.parse::<u64>(), b.parse::<u64>()) {
                                (Ok(na), Ok(nb)) => na.cmp(&nb),
                                (Ok(_), Err(_)) => Ordering::Less,
                                (Err(_), Ok(_)) => Ordering::Greater,
                                (Err(_), Err(_)) => a.cmp(b),
                            };
                            if ord != Ordering::Equal {
                                return ord;
                            }
                        }
                        self.prerelease.len().cmp(&other.prerelease.len())
                    }
                }
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Extracts the first semantic version token from arbitrary CLI `--version` output
/// such as `2.1.332 (Claude Code)`, `codex-cli 0.172.0`, `opencode v2.4.2`, or `1.5.18`.
pub fn extract_semver(output: &str) -> Option<SemVer> {
    for line in output.lines() {
        for raw_token in line.split_whitespace() {
            let token = raw_token.trim_matches(|c: char| {
                matches!(c, '(' | ')' | '[' | ']' | ',' | ';' | ':' | '"' | '\'')
            });
            if token.is_empty() {
                continue;
            }
            // Strip common prefixes like `v`, `V`, or `codex-cli/`
            let candidate = token
                .rsplit('/')
                .next()
                .unwrap_or(token)
                .trim_start_matches('v')
                .trim_start_matches('V');
            if candidate
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_digit())
            {
                if let Some(sv) = SemVer::parse(candidate) {
                    return Some(sv);
                }
            }
        }
    }
    None
}

/// Returns `true` when `latest` is strictly newer than `current`.
pub fn is_newer_semver(latest: &str, current: &str) -> bool {
    match (SemVer::parse(latest), SemVer::parse(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_semver_from_real_cli_outputs() {
        assert_eq!(
            extract_semver("2.1.332 (Claude Code)").map(|v| v.to_string()),
            Some("2.1.332".to_string())
        );
        assert_eq!(
            extract_semver("codex-cli 0.172.0").map(|v| v.to_string()),
            Some("0.172.0".to_string())
        );
        assert_eq!(
            extract_semver("opencode v2.4.2").map(|v| v.to_string()),
            Some("2.4.2".to_string())
        );
        assert_eq!(
            extract_semver("1.5.18").map(|v| v.to_string()),
            Some("1.5.18".to_string())
        );
        assert_eq!(
            extract_semver("claude v2.2.0-beta.1 (build 123)").map(|v| v.to_string()),
            Some("2.2.0-beta.1".to_string())
        );
    }

    #[test]
    fn compares_semver_and_prereleases() {
        assert!(is_newer_semver("0.173.0", "0.172.0"));
        assert!(is_newer_semver("v2.5.0", "2.4.2"));
        assert!(!is_newer_semver("2.4.2", "2.4.2"));
        assert!(!is_newer_semver("2.4.1", "2.4.2"));
        assert!(is_newer_semver("2.0.0", "2.0.0-rc.1"));
        assert!(!is_newer_semver("2.0.0-rc.1", "2.0.0"));
        assert!(is_newer_semver("2.0.0-rc.10", "2.0.0-rc.2"));
        assert!(SemVer::parse("1.0.0-nightly.1").unwrap().is_prerelease());
        assert!(!SemVer::parse("1.0.0").unwrap().is_prerelease());
    }

    #[test]
    fn provider_update_config_defaults_and_clamping() {
        let cfg = ProviderUpdateConfig::default();
        assert!(cfg.auto_check_enabled);
        assert!(!cfg.auto_update_enabled);
        assert_eq!(cfg.effective_check_interval_minutes(), 360);

        let mut clamped = cfg.clone();
        clamped.check_interval_minutes = 1;
        assert_eq!(
            clamped.effective_check_interval_minutes(),
            MIN_PROVIDER_CHECK_INTERVAL_MINUTES
        );
        clamped.check_interval_minutes = 999_999;
        assert_eq!(
            clamped.effective_check_interval_minutes(),
            MAX_PROVIDER_CHECK_INTERVAL_MINUTES
        );
    }
}
