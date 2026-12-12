//! Provider-specific version & update metadata, separated from generic update logic.

use same_core::{InstallMethod, ProviderConfig};

/// Official upstream source for checking the latest release of a provider CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamVersionSource {
    PlainText {
        url: &'static str,
    },
    /// npm registry dist-tag endpoint (`https://registry.npmjs.org/<pkg>/latest`).
    NpmRegistry {
        package: &'static str,
    },
    /// GitHub Releases API (`https://api.github.com/repos/<owner>/<repo>/releases/latest`).
    GitHubReleases {
        owner: &'static str,
        repo: &'static str,
    },
}

/// Command template used to update a provider CLI safely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub display: String,
}

impl UpdateCommandSpec {
    pub fn new(
        program: impl Into<String>,
        args: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        let program = program.into();
        let args: Vec<String> = args.into_iter().map(Into::into).collect();
        let display = if args.is_empty() {
            program.clone()
        } else {
            format!("{program} {}", args.join(" "))
        };
        Self {
            program,
            args,
            display,
        }
    }
}

/// Declarative provider specification for version checks, release notes,
/// installation method inference, and safe update commands.
#[derive(Debug, Clone)]
pub struct ProviderUpdateSpec {
    pub canonical_id: &'static str,
    pub command_names: &'static [&'static str],
    /// Ordered upstream sources to try for latest stable version lookup.
    pub version_sources: &'static [UpstreamVersionSource],
    pub release_notes_url: Option<&'static str>,
    /// npm-compatible package name (used for npm / Volta).
    pub npm_package: Option<&'static str>,
    /// Homebrew formula or cask name (`is_cask` indicates `--cask`).
    pub homebrew: Option<(&'static str, bool)>,
    /// WinGet package ID.
    pub winget_id: Option<&'static str>,
    /// Scoop app name.
    pub scoop_app: Option<&'static str>,
    /// CLI built-in self-update arguments (e.g. `["update"]` or `["upgrade"]`).
    pub self_update_args: Option<&'static [&'static str]>,
    /// Minimum compatible CLI version for SAME (Phase 3 ready).
    pub min_compatible_version: Option<&'static str>,
    /// Human-readable manual update fallback guidance.
    pub manual_update_hint: &'static str,
}

const CODEX_SOURCES: &[UpstreamVersionSource] = &[
    UpstreamVersionSource::NpmRegistry {
        package: "@openai/codex",
    },
    UpstreamVersionSource::GitHubReleases {
        owner: "openai",
        repo: "codex",
    },
];

const CLAUDE_SOURCES: &[UpstreamVersionSource] = &[UpstreamVersionSource::NpmRegistry {
    package: "@anthropic-ai/claude-code",
}];

const OPENCODE_SOURCES: &[UpstreamVersionSource] = &[UpstreamVersionSource::GitHubReleases {
    owner: "anomalyco",
    repo: "opencode",
}];

const ANTIGRAVITY_SOURCES: &[UpstreamVersionSource] = &[UpstreamVersionSource::GitHubReleases {
    owner: "google-antigravity",
    repo: "antigravity-cli",
}];

const SELF_UPDATE_UPDATE: &[&str] = &["update"];
const SELF_UPDATE_UPGRADE: &[&str] = &["upgrade"];

static BUILTIN_SPECS: &[ProviderUpdateSpec] = &[
    ProviderUpdateSpec {
        canonical_id: "codex",
        command_names: &["codex"],
        version_sources: CODEX_SOURCES,
        release_notes_url: Some("https://github.com/openai/codex/releases"),
        npm_package: Some("@openai/codex"),
        homebrew: Some(("codex", true)),
        winget_id: None,
        scoop_app: None,
        self_update_args: Some(SELF_UPDATE_UPDATE),
        min_compatible_version: Some("0.1.0"),
        manual_update_hint: "Update Codex via your package manager (e.g. `npm install -g @openai/codex@latest`, `volta install @openai/codex@latest`, or `brew upgrade --cask codex`).",
    },
    ProviderUpdateSpec {
        canonical_id: "claude",
        command_names: &["claude"],
        version_sources: CLAUDE_SOURCES,
        release_notes_url: Some(
            "https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md",
        ),
        npm_package: Some("@anthropic-ai/claude-code"),
        homebrew: Some(("claude-code", true)),
        winget_id: Some("Anthropic.ClaudeCode"),
        scoop_app: None,
        self_update_args: Some(SELF_UPDATE_UPDATE),
        min_compatible_version: Some("1.0.0"),
        manual_update_hint: "Run `claude update` (native install) or update via your package manager (e.g. `npm install -g @anthropic-ai/claude-code@latest`, `brew upgrade --cask --greedy claude-code`).",
    },
    ProviderUpdateSpec {
        canonical_id: "opencode",
        command_names: &["opencode"],
        version_sources: OPENCODE_SOURCES,
        release_notes_url: Some("https://github.com/anomalyco/opencode/releases"),
        npm_package: Some("opencode-ai"),
        homebrew: Some(("opencode", false)),
        winget_id: None,
        scoop_app: Some("opencode"),
        self_update_args: Some(SELF_UPDATE_UPGRADE),
        min_compatible_version: Some("0.1.0"),
        manual_update_hint: "Run `opencode upgrade` or update via your package manager (e.g. `brew upgrade opencode`).",
    },
    ProviderUpdateSpec {
        canonical_id: "grok",
        command_names: &["grok"],
        version_sources: &[UpstreamVersionSource::PlainText { url: "https://x.ai/cli/stable" }],
        release_notes_url: Some("https://x.ai/cli/changelog"),
        npm_package: None,
        homebrew: None,
        winget_id: Some("xAI.GrokBuild"),
        scoop_app: None,
        self_update_args: Some(SELF_UPDATE_UPDATE),
        min_compatible_version: None,
        manual_update_hint: "Run `grok update` for a native installation, or update using your installation method.",
    },
    ProviderUpdateSpec {
        canonical_id: "antigravity",
        command_names: &["agy"],
        version_sources: ANTIGRAVITY_SOURCES,
        release_notes_url: Some("https://github.com/google-antigravity/antigravity-cli/releases"),
        npm_package: None,
        homebrew: None,
        winget_id: None,
        scoop_app: None,
        self_update_args: Some(SELF_UPDATE_UPDATE),
        min_compatible_version: Some("1.0.0"),
        manual_update_hint: "Run `agy update` to update the Antigravity CLI.",
    },
];

/// Normalizes a command path such as `/usr/local/bin/codex` or `C:\...\agy.exe` to `codex` / `agy`.
pub fn normalized_command_name(command: &str) -> String {
    let base = command
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(command)
        .to_ascii_lowercase();
    base.strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".cmd"))
        .or_else(|| base.strip_suffix(".bat"))
        .unwrap_or(&base)
        .to_string()
}

/// Identity used to group provider configurations that run the same CLI
/// installation (e.g. the built-in `opencode` provider and a custom ACP alias
/// that also launches `opencode`). Conservative: groups by executable name.
pub fn installation_key(command: &str) -> String {
    normalized_command_name(command.trim())
}

/// Resolves the built-in [`ProviderUpdateSpec`] for a [`ProviderConfig`], if known.
pub fn resolve_spec(provider: &ProviderConfig) -> Option<&'static ProviderUpdateSpec> {
    let cmd = normalized_command_name(&provider.command);
    BUILTIN_SPECS.iter().find(|spec| {
        if spec.canonical_id == crate::grok::COMMAND {
            crate::grok::is_grok(provider)
        } else {
            spec.canonical_id == provider.id || spec.command_names.iter().any(|name| *name == cmd)
        }
    })
}

/// Resolves a safe, predefined update command that respects the existing
/// [`InstallMethod`] without migrating between package managers.
pub fn resolve_update_command(
    provider: &ProviderConfig,
    spec: Option<&ProviderUpdateSpec>,
    method: &InstallMethod,
    install_detail: Option<&str>,
) -> Option<UpdateCommandSpec> {
    let spec = spec?;
    let npm_pkg = install_detail
        .filter(|d| !d.trim().is_empty())
        .or(spec.npm_package);

    match method {
        InstallMethod::CliSelfUpdater => {
            let args = spec.self_update_args?;
            Some(UpdateCommandSpec::new(
                provider.command.clone(),
                args.iter().copied(),
            ))
        }
        InstallMethod::Npm => {
            let pkg = npm_pkg?;
            Some(UpdateCommandSpec::new(
                "npm",
                ["install", "-g", &format!("{pkg}@latest")],
            ))
        }
        // These layouts can represent local dependencies or global installs.
        InstallMethod::Pnpm | InstallMethod::Yarn | InstallMethod::Bun => None,
        InstallMethod::Volta => {
            let pkg = npm_pkg?;
            Some(UpdateCommandSpec::new(
                "volta",
                ["install", &format!("{pkg}@latest")],
            ))
        }
        InstallMethod::Homebrew => {
            let (name, is_cask) = spec.homebrew?;
            let brew = install_detail?;
            if is_cask {
                Some(UpdateCommandSpec::new(
                    brew,
                    ["upgrade", "--cask", "--greedy", name],
                ))
            } else {
                Some(UpdateCommandSpec::new(brew, ["upgrade", name]))
            }
        }
        InstallMethod::Winget => {
            let id = spec.winget_id?;
            Some(UpdateCommandSpec::new(
                "winget",
                [
                    "upgrade",
                    "--id",
                    id,
                    "--exact",
                    "--accept-package-agreements",
                    "--accept-source-agreements",
                ],
            ))
        }
        InstallMethod::Scoop => {
            let app = spec.scoop_app?;
            Some(UpdateCommandSpec::new("scoop", ["update", app]))
        }
        // mise and unknown/other methods fall back safely to manual update guidance
        // to avoid mutating user-managed tool version pins or elevating privileges.
        InstallMethod::Mise | InstallMethod::Other(_) | InstallMethod::Unknown => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use same_core::ProviderKind;
    use std::collections::BTreeMap;

    fn sample_provider(id: &str, command: &str, kind: ProviderKind) -> ProviderConfig {
        ProviderConfig {
            id: id.into(),
            name: id.into(),
            kind,
            enabled: true,
            command: command.into(),
            args: vec![],
            env: BTreeMap::new(),
            wsl: None,
            default_model: None,
            default_effort: None,
            models: vec![],
            description: String::new(),
        }
    }

    #[test]
    fn resolves_builtin_specs_by_id_or_command() {
        let codex = sample_provider("codex", "codex", ProviderKind::CodexCli);
        assert_eq!(resolve_spec(&codex).unwrap().canonical_id, "codex");

        let custom_claude = sample_provider(
            "my-claude",
            "/usr/local/bin/claude",
            ProviderKind::ClaudeCli,
        );
        assert_eq!(resolve_spec(&custom_claude).unwrap().canonical_id, "claude");

        let unknown = sample_provider("custom-acp", "my-agent", ProviderKind::Acp);
        assert!(resolve_spec(&unknown).is_none());
    }

    #[test]
    fn grok_update_requires_the_grok_executable() {
        let unrelated = sample_provider("grok", "my-agent", ProviderKind::Acp);
        assert!(resolve_spec(&unrelated).is_none());
        let grok = sample_provider("custom", r"C:\Users\a\grok.exe", ProviderKind::Acp);
        assert_eq!(resolve_spec(&grok).unwrap().canonical_id, "grok");
    }

    #[test]
    fn antigravity_acp_uses_official_cli_releases() {
        let mut provider = sample_provider("custom-acp", r"C:\Users\a\agy.exe", ProviderKind::Acp);
        provider.args.push("acp".into());
        let spec = resolve_spec(&provider).unwrap();
        assert_eq!(spec.canonical_id, "antigravity");
        assert_eq!(
            spec.version_sources,
            &[UpstreamVersionSource::GitHubReleases {
                owner: "google-antigravity",
                repo: "antigravity-cli",
            }]
        );
    }

    #[test]
    fn update_command_respects_install_method() {
        let codex = sample_provider("codex", "codex", ProviderKind::CodexCli);
        let spec = resolve_spec(&codex);
        let volta_cmd = resolve_update_command(&codex, spec, &InstallMethod::Volta, None).unwrap();
        assert_eq!(volta_cmd.display, "volta install @openai/codex@latest");

        let npm_cmd = resolve_update_command(&codex, spec, &InstallMethod::Npm, None).unwrap();
        assert_eq!(npm_cmd.display, "npm install -g @openai/codex@latest");

        let brew_cmd = resolve_update_command(
            &codex,
            spec,
            &InstallMethod::Homebrew,
            Some("/opt/homebrew/bin/brew"),
        )
        .unwrap();
        assert_eq!(
            brew_cmd.display,
            "/opt/homebrew/bin/brew upgrade --cask --greedy codex"
        );

        let claude = sample_provider("claude", "claude", ProviderKind::ClaudeCli);
        let claude_brew = resolve_update_command(
            &claude,
            resolve_spec(&claude),
            &InstallMethod::Homebrew,
            Some("/usr/local/bin/brew"),
        )
        .unwrap();
        assert_eq!(
            claude_brew.display,
            "/usr/local/bin/brew upgrade --cask --greedy claude-code"
        );
        for method in [
            InstallMethod::Homebrew,
            InstallMethod::Pnpm,
            InstallMethod::Yarn,
            InstallMethod::Bun,
        ] {
            assert!(resolve_update_command(&codex, spec, &method, None).is_none());
        }

        // Unknown method must not guess or migrate package managers.
        assert!(resolve_update_command(&codex, spec, &InstallMethod::Unknown, None).is_none());
    }
}
