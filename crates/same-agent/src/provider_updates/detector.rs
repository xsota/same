//! Detects whether a provider CLI is installed, which executable SAME uses,
//! any duplicate installations, the current version, and the installation method.

use crate::provider_updates::spec::{resolve_spec, ProviderUpdateSpec};
use same_acp::exec::{build_command, ExecTarget};
use same_core::{extract_semver, InstallMethod, ProviderConfig, ProviderInstallationInfo};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

const DETECT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Default, Clone)]
pub struct ProviderInstallationDetector;

impl ProviderInstallationDetector {
    pub fn new() -> Self {
        Self
    }

    pub async fn detect(
        &self,
        provider: &ProviderConfig,
        target: &ExecTarget,
        cwd: &Path,
    ) -> ProviderInstallationInfo {
        let spec = resolve_spec(provider);
        let paths = locate_executables(provider, target, cwd).await;
        let executable_path = paths.first().cloned();
        let other_paths: Vec<String> = paths.iter().skip(1).cloned().collect();

        let resolved_path = match executable_path.as_deref() {
            Some(p) => resolve_symlink_path(p, target, cwd, &provider.env).await,
            None => None,
        };

        let version_probe = probe_version(provider, target, cwd).await;
        let installed = executable_path.is_some() || version_probe.is_some();

        let (current_version, raw_version_output) = match version_probe {
            Some(raw) => {
                let parsed = extract_semver(&raw).map(|v| v.to_string());
                (parsed, Some(raw))
            }
            None => (None, None),
        };

        let (mut install_method, mut install_detail) = if installed {
            classify_install_method(
                executable_path.as_deref(),
                resolved_path.as_deref(),
                spec,
            )
        } else {
            (InstallMethod::Unknown, None)
        };

        // Only treat an npm-looking path as globally updatable via `npm install -g`
        // when it actually lives under the active `npm prefix -g` in this target.
        // This prevents project-local `node_modules/.bin` or another nvm prefix
        // from updating the wrong installation.
        if install_method == InstallMethod::Npm {
            let prefix = npm_global_prefix(target, cwd, &provider.env).await;
            let matches_prefix = prefix.as_deref().is_some_and(|pref| {
                path_under_prefix(executable_path.as_deref(), pref)
                    || path_under_prefix(resolved_path.as_deref(), pref)
            });
            if !matches_prefix {
                install_method = InstallMethod::Unknown;
                install_detail = None;
            }
        }

        ProviderInstallationInfo {
            installed,
            executable_path,
            resolved_path,
            other_paths,
            current_version,
            raw_version_output,
            install_method,
            install_detail,
            target: target.label(),
        }
    }
}

/// Locates all matching executables on PATH in the target environment.
/// The first entry is the executable SAME will actually run.
async fn locate_executables(
    provider: &ProviderConfig,
    target: &ExecTarget,
    cwd: &Path,
) -> Vec<String> {
    let command = provider.command.trim();
    if command.is_empty() {
        return Vec::new();
    }

    // If the user configured an explicit path (contains `/` or `\`), check it directly.
    if command.contains('/') || command.contains('\\') {
        if executable_exists(command, target, cwd, &provider.env).await {
            return vec![command.to_string()];
        }
        return Vec::new();
    }

    let is_windows_host = matches!(target, ExecTarget::Host) && cfg!(windows);
    let (prog, args): (&str, Vec<String>) = if is_windows_host {
        ("where.exe", vec![command.to_string()])
    } else {
        ("which", vec!["-a".to_string(), command.to_string()])
    };

    let mut cmd = build_command(target, prog, &args, cwd, &provider.env).await;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let Ok(Ok(out)) = tokio::time::timeout(DETECT_TIMEOUT, cmd.output()).await else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }

    dedup_paths(&String::from_utf8_lossy(&out.stdout))
}

async fn executable_exists(
    path: &str,
    target: &ExecTarget,
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> bool {
    match target {
        ExecTarget::Host => Path::new(path).exists(),
        ExecTarget::Wsl { .. } => {
            let mut cmd = build_command(
                target,
                "test",
                &["-x".to_string(), path.to_string()],
                cwd,
                env,
            )
            .await;
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            tokio::time::timeout(Duration::from_secs(5), cmd.status())
                .await
                .ok()
                .and_then(|r| r.ok())
                .is_some_and(|s| s.success())
        }
    }
}

async fn resolve_symlink_path(
    path: &str,
    target: &ExecTarget,
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> Option<String> {
    match target {
        ExecTarget::Host => {
            let canon = std::fs::canonicalize(path).ok()?;
            let s = canon.to_string_lossy().to_string();
            (s != path).then_some(s)
        }
        ExecTarget::Wsl { .. } => {
            let mut cmd = build_command(
                target,
                "readlink",
                &["-f".to_string(), path.to_string()],
                cwd,
                env,
            )
            .await;
            cmd.stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            let out = tokio::time::timeout(Duration::from_secs(5), cmd.output())
                .await
                .ok()?
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let resolved = String::from_utf8_lossy(&out.stdout).trim().to_string();
            (!resolved.is_empty() && resolved != path).then_some(resolved)
        }
    }
}

async fn probe_version(
    provider: &ProviderConfig,
    target: &ExecTarget,
    cwd: &Path,
) -> Option<String> {
    let mut cmd = build_command(
        target,
        &provider.command,
        &["--version".to_string()],
        cwd,
        &provider.env,
    )
    .await;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let out = tokio::time::timeout(DETECT_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let combined = if !stdout.is_empty() { stdout } else { stderr };
    let first_line = combined.lines().next().unwrap_or("").trim().to_string();
    (!first_line.is_empty()).then_some(first_line)
}

fn dedup_paths(stdout: &str) -> Vec<String> {
    let mut unique = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !unique.iter().any(|existing: &String| existing == trimmed) {
            unique.push(trimmed.to_string());
        }
    }
    unique
}

/// Infers how the CLI was installed from its executable path and symlink target.
/// Returns `(InstallMethod, optional package detail)`.
pub fn classify_install_method(
    executable_path: Option<&str>,
    resolved_path: Option<&str>,
    spec: Option<&ProviderUpdateSpec>,
) -> (InstallMethod, Option<String>) {
    let paths: Vec<String> = [executable_path, resolved_path]
        .into_iter()
        .flatten()
        .map(|p| p.replace('\\', "/").to_ascii_lowercase())
        .collect();

    if paths.is_empty() {
        return (InstallMethod::Unknown, None);
    }

    let contains = |needle: &str| paths.iter().any(|p| p.contains(needle));

    if contains("/.volta/") || contains("/volta/bin/") {
        return (
            InstallMethod::Volta,
            extract_npm_package_from_paths(&paths).or_else(|| {
                spec.and_then(|s| s.npm_package).map(str::to_string)
            }),
        );
    }
    if contains("/mise/installs/") || contains("/.local/share/mise/") {
        return (InstallMethod::Mise, None);
    }
    if contains("/opt/homebrew/")
        || contains("/usr/local/cellar/")
        || contains("/home/linuxbrew/")
        || contains("/homebrew/")
    {
        return (InstallMethod::Homebrew, None);
    }
    if contains("/.bun/") || contains("/bun/bin/") {
        return (
            InstallMethod::Bun,
            extract_npm_package_from_paths(&paths),
        );
    }
    if contains("/pnpm/") || contains("/.local/share/pnpm/") {
        return (
            InstallMethod::Pnpm,
            extract_npm_package_from_paths(&paths),
        );
    }
    if contains("/.yarn/") || contains("/yarn/global/") || contains("/yarn/bin/") {
        return (
            InstallMethod::Yarn,
            extract_npm_package_from_paths(&paths),
        );
    }
    if contains("/scoop/shims/") || contains("/scoop/apps/") {
        return (InstallMethod::Scoop, None);
    }
    if contains("/winget/packages/") || contains("/microsoft/winget/") {
        return (InstallMethod::Winget, None);
    }
    if contains("/node_modules/")
        || contains("/appdata/roaming/npm/")
        || contains("/.npm-global/")
        || contains("/.nvm/versions/node/")
    {
        return (
            InstallMethod::Npm,
            extract_npm_package_from_paths(&paths),
        );
    }

    // Native / standalone CLI installations that support built-in self-update.
    let is_native_self_managed = contains("/.local/bin/")
        || contains("/.opencode/bin/")
        || contains("/.claude/local/")
        || contains("/.antigravity/");
    if is_native_self_managed && spec.and_then(|s| s.self_update_args).is_some() {
        return (InstallMethod::CliSelfUpdater, None);
    }

    (InstallMethod::Unknown, None)
}

/// Queries `npm prefix -g` in `target` to verify which global prefix `npm`
/// manages on the active PATH.
async fn npm_global_prefix(
    target: &ExecTarget,
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> Option<String> {
    let mut cmd = build_command(
        target,
        "npm",
        &["prefix".to_string(), "-g".to_string()],
        cwd,
        env,
    )
    .await;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(10), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let prefix = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!prefix.is_empty()).then_some(prefix)
}

/// Checks whether `candidate` resides under `prefix` using normalized path
/// separators and a directory boundary check.
pub fn path_under_prefix(candidate: Option<&str>, prefix: &str) -> bool {
    let Some(candidate) = candidate else {
        return false;
    };
    let norm = |s: &str| {
        let unified = s.replace('\\', "/");
        let trimmed = unified.trim_end_matches('/');
        if cfg!(windows) || trimmed.get(1..2) == Some(":") {
            trimmed.to_ascii_lowercase()
        } else {
            trimmed.to_string()
        }
    };
    let c = norm(candidate);
    let p = norm(prefix);
    if p.is_empty() {
        return false;
    }
    c == p || (c.starts_with(&p) && c.as_bytes().get(p.len()) == Some(&b'/'))
}

/// Extracts an npm package name (including `@scope/name`) from a `node_modules` path.
fn extract_npm_package_from_paths(paths: &[String]) -> Option<String> {
    for p in paths {
        if let Some((_, tail)) = p.rsplit_once("/node_modules/") {
            let mut segs = tail.split('/');
            let first = segs.next()?;
            if first.starts_with('@') {
                let second = segs.next()?;
                return Some(format!("{first}/{second}"));
            } else if !first.is_empty() {
                return Some(first.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_updates::spec::resolve_spec;
    use same_core::ProviderKind;

    fn provider(id: &str, cmd: &str) -> ProviderConfig {
        ProviderConfig {
            id: id.into(),
            name: id.into(),
            kind: ProviderKind::CodexCli,
            enabled: true,
            command: cmd.into(),
            args: vec![],
            env: BTreeMap::new(),
            default_model: None,
            models: vec![],
            description: String::new(),
        }
    }

    #[test]
    fn dedups_duplicate_which_lines() {
        let out = "/home/u/.local/bin/claude\n/home/u/.local/bin/claude\n/usr/local/bin/claude\n";
        assert_eq!(
            dedup_paths(out),
            vec!["/home/u/.local/bin/claude", "/usr/local/bin/claude"]
        );
    }

    #[test]
    fn classifies_common_package_managers() {
        let codex_spec = resolve_spec(&provider("codex", "codex"));
        let (m, pkg) = classify_install_method(
            Some("/home/sota/.volta/bin/codex"),
            None,
            codex_spec,
        );
        assert_eq!(m, InstallMethod::Volta);
        assert_eq!(pkg.as_deref(), Some("@openai/codex"));

        let (m, pkg) = classify_install_method(
            Some("/usr/local/bin/codex"),
            Some("/usr/local/lib/node_modules/@openai/codex/bin/codex.js"),
            codex_spec,
        );
        assert_eq!(m, InstallMethod::Npm);
        assert_eq!(pkg.as_deref(), Some("@openai/codex"));

        let (m, _) = classify_install_method(
            Some("/opt/homebrew/bin/codex"),
            None,
            codex_spec,
        );
        assert_eq!(m, InstallMethod::Homebrew);

        let claude_spec = resolve_spec(&provider("claude", "claude"));
        let (m, _) = classify_install_method(
            Some("/home/sota/.local/bin/claude"),
            None,
            claude_spec,
        );
        assert_eq!(m, InstallMethod::CliSelfUpdater);

        let opencode_spec = resolve_spec(&provider("opencode", "opencode"));
        let (m, _) = classify_install_method(
            Some("/home/sota/.opencode/bin/opencode"),
            None,
            opencode_spec,
        );
        assert_eq!(m, InstallMethod::CliSelfUpdater);

        let (m, _) = classify_install_method(
            Some("/usr/bin/codex"),
            None,
            codex_spec,
        );
        assert_eq!(m, InstallMethod::Unknown);
    }

    #[test]
    fn checks_npm_prefix_boundaries() {
        assert!(path_under_prefix(
            Some("/home/u/.nvm/versions/node/v22/bin/codex"),
            "/home/u/.nvm/versions/node/v22"
        ));
        assert!(!path_under_prefix(
            Some("/home/u/.nvm/versions/node/v220/bin/codex"),
            "/home/u/.nvm/versions/node/v22"
        ));
        assert!(!path_under_prefix(
            Some("/home/u/project/node_modules/.bin/codex"),
            "/usr/local"
        ));
    }
}
