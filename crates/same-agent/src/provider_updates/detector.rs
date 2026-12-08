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
                (parsed, Some(raw.chars().take(512).collect()))
            }
            None => (None, None),
        };

        let (mut install_method, mut install_detail) = if installed {
            classify_install_method(executable_path.as_deref(), resolved_path.as_deref(), spec)
        } else {
            (InstallMethod::Unknown, None)
        };

        // Only treat an npm-looking path as globally updatable via `npm install -g`
        // when the executable (or its symlink target) is owned by the active npm
        // global installation in this target. Project-local `node_modules/.bin`,
        // another nvm prefix, or ambiguous shims fall back to manual guidance.
        if install_method == InstallMethod::Npm {
            match verify_npm_global_package(
                target,
                cwd,
                &provider.env,
                executable_path.as_deref(),
                resolved_path.as_deref(),
                spec.and_then(|s| s.npm_package),
            )
            .await
            {
                Some(pkg) => install_detail = Some(pkg),
                None => {
                    install_method = InstallMethod::Unknown;
                    install_detail = None;
                }
            }
        }

        if install_method == InstallMethod::Homebrew {
            if let Some(brew) = install_detail.as_deref() {
                if !executable_exists(brew, target, cwd, &provider.env).await {
                    install_detail = None;
                }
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExecutableIdentity {
    target: ExecTarget,
    paths: Vec<String>,
}

impl ExecutableIdentity {
    pub(crate) fn new(target: ExecTarget, paths: Vec<String>) -> Self {
        Self { target, paths }
    }

    pub(crate) fn matches(&self, other: &Self) -> bool {
        self.target == other.target && self.paths.iter().any(|path| other.paths.contains(path))
    }
}

/// Resolves the active executable without invoking its CLI.
pub(crate) async fn executable_identity(
    provider: &ProviderConfig,
    target: &ExecTarget,
    cwd: &Path,
) -> Option<ExecutableIdentity> {
    let path = locate_executables(provider, target, cwd)
        .await
        .into_iter()
        .next()?;
    let launcher = match target {
        ExecTarget::Wsl { .. } if !path.starts_with('/') => {
            format!(
                "{}/{}",
                target.to_target_path(cwd).trim_end_matches('/'),
                path
            )
        }
        _ => path,
    };
    let mut paths = match target {
        ExecTarget::Host => {
            let mut paths = Vec::new();
            let mut current = Path::new(&launcher).to_path_buf();
            for hop in 0..=40 {
                if let Some((parent, name)) = current.parent().zip(current.file_name()) {
                    if let Ok(parent) = std::fs::canonicalize(parent) {
                        paths.push(parent.join(name).to_string_lossy().into_owned());
                    }
                }
                if hop == 40 {
                    break;
                }
                let Ok(link) = std::fs::read_link(&current) else {
                    break;
                };
                let Some(parent) = current.parent() else {
                    break;
                };
                current = parent.join(link);
            }
            paths
        }
        ExecTarget::Wsl { .. } => wsl_symlink_paths(&launcher, target, cwd, &provider.env).await,
    };
    paths.push(launcher);
    paths.sort_unstable();
    paths.dedup();
    Some(ExecutableIdentity::new(target.clone(), paths))
}

async fn wsl_symlink_paths(
    launcher: &str,
    target: &ExecTarget,
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> Vec<String> {
    let script = r#"
        path=$1
        count=0
        while [ "$count" -le 40 ]; do
            parent=${path%/*}
            name=${path##*/}
            parent=$(readlink -f -- "${parent:-/}") || break
            path="${parent%/}/$name"
            printf '%s\0' "$path"
            [ "$count" -eq 40 ] && break
            link=$(readlink -- "$path") || break
            case "$link" in
                /*) path=$link ;;
                *) path="${parent%/}/$link" ;;
            esac
            count=$((count + 1))
        done
    "#;
    let args = ["-c", script, "sh", launcher].map(str::to_owned);
    let mut cmd = build_command(target, "sh", &args, cwd, env).await;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(5), cmd.output()).await {
        Ok(Ok(output)) if output.status.success() => String::from_utf8_lossy(&output.stdout)
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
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

    // If the user configured an explicit path (contains `/` or `\`), check it
    // directly. Host-relative paths are resolved against the launch `cwd` so
    // detection inspects the same file the version probe and agent run. (WSL
    // commands already run with `--cd cwd`.)
    if command.contains('/') || command.contains('\\') {
        let explicit = match target {
            ExecTarget::Host => {
                let p = Path::new(command);
                if p.is_absolute() {
                    command.to_string()
                } else {
                    cwd.join(p).to_string_lossy().to_string()
                }
            }
            ExecTarget::Wsl { .. } => command.to_string(),
        };
        if executable_exists(&explicit, target, cwd, &provider.env).await {
            return vec![explicit];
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

pub(crate) async fn probe_version(
    provider: &ProviderConfig,
    target: &ExecTarget,
    cwd: &Path,
) -> Option<String> {
    // A version flag on a launcher describes the launcher itself. Running its
    // configured arguments can install packages or start the agent.
    if matches!(
        super::spec::normalized_command_name(&provider.command).as_str(),
        "npx"
            | "npm"
            | "pnpm"
            | "pnpx"
            | "yarn"
            | "bun"
            | "bunx"
            | "node"
            | "uv"
            | "uvx"
            | "pipx"
            | "python"
            | "python3"
            | "deno"
            | "env"
            | "sh"
            | "bash"
            | "zsh"
            | "cmd"
            | "powershell"
            | "pwsh"
    ) {
        return None;
    }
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
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let mut lines = stdout.lines().chain(stderr.lines()).map(str::trim);
    lines
        .clone()
        .find(|line| extract_semver(line).is_some())
        .or_else(|| lines.find(|line| !line.is_empty()))
        .map(str::to_owned)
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
            extract_npm_package_from_paths(&paths)
                .or_else(|| spec.and_then(|s| s.npm_package).map(str::to_string)),
        );
    }
    if contains("/mise/installs/") || contains("/.local/share/mise/") {
        return (InstallMethod::Mise, None);
    }
    if contains("/.bun/") || contains("/bun/bin/") {
        return (InstallMethod::Bun, extract_npm_package_from_paths(&paths));
    }
    if contains("/pnpm/") || contains("/.pnpm/") {
        return (InstallMethod::Pnpm, extract_npm_package_from_paths(&paths));
    }
    if contains("/.yarn/") || contains("/yarn/global/") || contains("/yarn/bin/") {
        return (InstallMethod::Yarn, extract_npm_package_from_paths(&paths));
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
        return (InstallMethod::Npm, extract_npm_package_from_paths(&paths));
    }

    if let Some((package, is_cask)) = spec.and_then(|s| s.homebrew) {
        let directory = if is_cask { "caskroom" } else { "cellar" };
        let owned_path = format!("/{directory}/{package}/");
        for path in [resolved_path, executable_path].into_iter().flatten() {
            if let Some(offset) = path.to_ascii_lowercase().find(&owned_path) {
                let prefix = &path[..offset];
                if prefix.starts_with('/') {
                    return (InstallMethod::Homebrew, Some(format!("{prefix}/bin/brew")));
                }
            }
        }
    }

    // Native / standalone CLI installations that support built-in self-update.
    let is_native_self_managed = contains("/.local/bin/")
        || contains("/.opencode/bin/")
        || contains("/.claude/local/")
        || contains("/.antigravity/")
        || (spec.is_some_and(|spec| spec.canonical_id == "grok") && contains("/.grok/bin/"));
    if is_native_self_managed && spec.and_then(|s| s.self_update_args).is_some() {
        return (InstallMethod::CliSelfUpdater, None);
    }

    (InstallMethod::Unknown, None)
}

/// Runs `npm <args>` in `target` and returns trimmed stdout on success.
async fn npm_query(
    target: &ExecTarget,
    cwd: &Path,
    env: &BTreeMap<String, String>,
    args: &[&str],
) -> Option<String> {
    let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let mut cmd = build_command(target, "npm", &owned, cwd, env).await;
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
    let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!value.is_empty()).then_some(value)
}

/// Confirms that the executable belongs to a package installed in the active
/// npm global `node_modules` (`npm root -g`) and returns that package name.
///
/// - Unix: the global bin symlink resolves into `<npm root -g>/<pkg>/...`.
/// - Native Windows: npm writes `.cmd` / `.ps1` shims directly into
///   `npm prefix -g`; accepted only if the expected package directory exists
///   under `npm root -g`.
async fn verify_npm_global_package(
    target: &ExecTarget,
    cwd: &Path,
    env: &BTreeMap<String, String>,
    executable_path: Option<&str>,
    resolved_path: Option<&str>,
    spec_package: Option<&str>,
) -> Option<String> {
    let root = npm_query(target, cwd, env, &["root", "-g"]).await?;
    for candidate in [resolved_path, executable_path].into_iter().flatten() {
        if let Some(pkg) = package_under_npm_root(candidate, &root) {
            return Some(pkg);
        }
    }

    if matches!(target, ExecTarget::Host) && cfg!(windows) {
        let prefix = npm_query(target, cwd, env, &["prefix", "-g"]).await?;
        let pkg = spec_package?;
        let exe = executable_path?;
        let parent = Path::new(exe).parent()?.to_string_lossy().to_string();
        if norm_path(&parent) == norm_path(&prefix) && Path::new(&root).join(pkg).exists() {
            return Some(pkg.to_string());
        }
    }
    None
}

fn norm_path(s: &str) -> String {
    let unified = s.replace('\\', "/");
    let trimmed = unified.trim_end_matches('/');
    if cfg!(windows) || trimmed.get(1..2) == Some(":") {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}

/// Checks whether `candidate` resides under `prefix` using normalized path
/// separators and a directory boundary check.
pub fn path_under_prefix(candidate: Option<&str>, prefix: &str) -> bool {
    let Some(candidate) = candidate else {
        return false;
    };
    let c = norm_path(candidate);
    let p = norm_path(prefix);
    if p.is_empty() {
        return false;
    }
    c == p || (c.starts_with(&p) && c.as_bytes().get(p.len()) == Some(&b'/'))
}

/// Returns the npm package name owning `candidate` when it lives inside the
/// global `node_modules` directory `root` (supports `@scope/name`).
pub fn package_under_npm_root(candidate: &str, root: &str) -> Option<String> {
    if !path_under_prefix(Some(candidate), root) {
        return None;
    }
    let c = norm_path(candidate);
    let r = norm_path(root);
    let tail = c.get(r.len() + 1..)?;
    let mut segs = tail.split('/');
    let first = segs
        .next()
        .filter(|s| !s.is_empty() && !s.starts_with('.'))?;
    if first.starts_with('@') {
        let second = segs.next().filter(|s| !s.is_empty())?;
        Some(format!("{first}/{second}"))
    } else {
        Some(first.to_string())
    }
}

/// Extracts an npm package name (including `@scope/name`) from a `node_modules` path.
fn extract_npm_package_from_paths(paths: &[String]) -> Option<String> {
    for p in paths {
        if let Some((_, tail)) = p.rsplit_once("/node_modules/") {
            let mut segs = tail.split('/');
            let first = segs.next()?;
            if first.starts_with('.') {
                // `.bin` shims do not identify the owning package.
                continue;
            }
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
            wsl: None,
            default_model: None,
            default_effort: None,
            models: vec![],
            description: String::new(),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn executable_identity_retains_retargeted_shared_symlink() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let launcher = dir.path().join("opencode");
        let alias = dir.path().join("custom-cli");
        for name in ["v1", "v2"] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        symlink("v1", &launcher).unwrap();
        symlink("opencode", &alias).unwrap();
        let before = executable_identity(
            &provider("alias", alias.to_str().unwrap()),
            &ExecTarget::Host,
            dir.path(),
        )
        .await
        .unwrap();

        std::fs::remove_file(&launcher).unwrap();
        symlink("v2", &launcher).unwrap();
        let after = executable_identity(
            &provider("opencode", launcher.to_str().unwrap()),
            &ExecTarget::Host,
            dir.path(),
        )
        .await
        .unwrap();

        assert!(before.matches(&after));
    }

    // A 40-hop symlink chain matches Linux's SYMLOOP_MAX; macOS caps symlink
    // traversal at MAXSYMLINKS (32), so `Path::exists()` returns ELOOP there.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn executable_identity_includes_final_target_at_symlink_limit() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let direct = dir.path().join("cli-40");
        std::fs::write(&direct, "").unwrap();
        for hop in 0..40 {
            symlink(
                format!("cli-{}", hop + 1),
                dir.path().join(format!("cli-{hop}")),
            )
            .unwrap();
        }
        let first = dir.path().join("cli-0");
        let first = executable_identity(
            &provider("alias", first.to_str().unwrap()),
            &ExecTarget::Host,
            dir.path(),
        )
        .await
        .unwrap();
        let direct = executable_identity(
            &provider("direct", direct.to_str().unwrap()),
            &ExecTarget::Host,
            dir.path(),
        )
        .await
        .unwrap();
        assert!(first.matches(&direct));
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
        let (m, pkg) =
            classify_install_method(Some("/home/sota/.volta/bin/codex"), None, codex_spec);
        assert_eq!(m, InstallMethod::Volta);
        assert_eq!(pkg.as_deref(), Some("@openai/codex"));

        let (m, pkg) = classify_install_method(
            Some("/usr/local/bin/codex"),
            Some("/usr/local/lib/node_modules/@openai/codex/bin/codex.js"),
            codex_spec,
        );
        assert_eq!(m, InstallMethod::Npm);
        assert_eq!(pkg.as_deref(), Some("@openai/codex"));

        let install_method = |resolved| {
            classify_install_method(Some("/opt/homebrew/bin/codex"), resolved, codex_spec).0
        };
        assert_eq!(install_method(None), InstallMethod::Unknown);
        assert_eq!(
            install_method(Some(
                "/opt/homebrew/lib/node_modules/@openai/codex/bin/codex.js"
            )),
            InstallMethod::Npm
        );
        assert_eq!(
            classify_install_method(
                Some("/opt/homebrew/bin/codex"),
                Some("/opt/homebrew/Caskroom/codex/0.172.0/codex"),
                codex_spec,
            ),
            (
                InstallMethod::Homebrew,
                Some("/opt/homebrew/bin/brew".into())
            )
        );

        let claude_spec = resolve_spec(&provider("claude", "claude"));
        let (m, _) =
            classify_install_method(Some("/home/sota/.local/bin/claude"), None, claude_spec);
        assert_eq!(m, InstallMethod::CliSelfUpdater);

        let opencode_spec = resolve_spec(&provider("opencode", "opencode"));
        let (m, _) = classify_install_method(
            Some("/home/sota/.opencode/bin/opencode"),
            None,
            opencode_spec,
        );
        assert_eq!(m, InstallMethod::CliSelfUpdater);

        let (m, _) = classify_install_method(Some("/usr/bin/codex"), None, codex_spec);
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

    #[test]
    fn resolves_package_only_inside_global_npm_root() {
        let root = "/home/alice/.nvm/versions/node/v22/lib/node_modules";
        assert_eq!(
            package_under_npm_root(
                "/home/alice/.nvm/versions/node/v22/lib/node_modules/@openai/codex/bin/codex.js",
                root
            )
            .as_deref(),
            Some("@openai/codex")
        );
        assert_eq!(
            package_under_npm_root(
                "/home/alice/.nvm/versions/node/v22/lib/node_modules/opencode-ai/bin/opencode",
                root
            )
            .as_deref(),
            Some("opencode-ai")
        );
        // A project-local install under the user's home (which may equal
        // `npm prefix -g`) is not owned by the global root.
        assert_eq!(
            package_under_npm_root("/home/alice/work/project/node_modules/.bin/codex", root),
            None
        );
        assert_eq!(
            package_under_npm_root(
                "/home/alice/.nvm/versions/node/v22/lib/node_modules/.bin/codex",
                root
            ),
            None
        );
    }

    #[test]
    fn bin_shims_do_not_become_package_names() {
        let paths = vec!["/home/alice/work/project/node_modules/.bin/codex".to_string()];
        assert_eq!(extract_npm_package_from_paths(&paths), None);
    }
}
