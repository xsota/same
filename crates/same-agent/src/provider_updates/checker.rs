//! Fetches the latest official version of each provider CLI with caching.

use crate::provider_updates::spec::{ProviderUpdateSpec, UpstreamVersionSource};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use same_core::{LatestVersionInfo, ReleaseChannel, SemVer};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const HTTP_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedLatest {
    info: LatestVersionInfo,
    fetched_at: DateTime<Utc>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct DiskCache {
    entries: HashMap<String, CachedLatest>,
}

/// Fetches latest provider versions from official distribution endpoints,
/// caching results in memory and optionally on disk to prevent excessive requests.
#[derive(Clone)]
pub struct ProviderVersionChecker {
    client: reqwest::Client,
    cache: Arc<Mutex<HashMap<String, CachedLatest>>>,
    cache_path: Option<PathBuf>,
}

impl ProviderVersionChecker {
    pub fn new(cache_path: Option<PathBuf>) -> Self {
        let client = reqwest::Client::builder()
            .user_agent(format!("same/{}", env!("CARGO_PKG_VERSION")))
            .timeout(HTTP_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let initial = cache_path
            .as_deref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|raw| serde_json::from_str::<DiskCache>(&raw).ok())
            .map(|d| d.entries)
            .unwrap_or_default();

        Self {
            client,
            cache: Arc::new(Mutex::new(initial)),
            cache_path,
        }
    }

    /// Fetches the latest version for `spec`. Returns `Ok(None)` when the
    /// provider has no public upstream version feed configured.
    pub async fn fetch_latest(
        &self,
        spec: &ProviderUpdateSpec,
        channel: ReleaseChannel,
        cache_ttl_minutes: u64,
        force: bool,
    ) -> Result<Option<LatestVersionInfo>> {
        if spec.version_sources.is_empty() {
            return Ok(None);
        }

        let cache_key = format!("{}:{:?}", spec.canonical_id, channel);
        if !force {
            if let Some(cached) = self.get_fresh_cache(&cache_key, cache_ttl_minutes) {
                return Ok(Some(cached));
            }
        }

        let mut last_err = None;
        for source in spec.version_sources {
            match self
                .fetch_from_source(source, channel, spec.release_notes_url)
                .await
            {
                Ok(info) => {
                    self.store_cache(&cache_key, info.clone());
                    return Ok(Some(info));
                }
                Err(e) => {
                    last_err = Some(e);
                }
            }
        }

        Err(last_err.unwrap_or_else(|| anyhow!("No upstream version source succeeded")))
    }

    fn get_fresh_cache(&self, key: &str, ttl_minutes: u64) -> Option<LatestVersionInfo> {
        let guard = self.cache.lock().ok()?;
        let entry = guard.get(key)?;
        let age = Utc::now().signed_duration_since(entry.fetched_at);
        if age < ChronoDuration::minutes(ttl_minutes as i64) {
            Some(entry.info.clone())
        } else {
            None
        }
    }

    fn store_cache(&self, key: &str, info: LatestVersionInfo) {
        let Ok(mut guard) = self.cache.lock() else {
            return;
        };
        guard.insert(
            key.to_string(),
            CachedLatest {
                info,
                fetched_at: Utc::now(),
            },
        );
        if let Some(path) = &self.cache_path {
            let snapshot = DiskCache {
                entries: guard.clone(),
            };
            if let Err(err) = (|| -> Result<()> {
                let mut file = tempfile::NamedTempFile::new_in(
                    path.parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or_else(|| std::path::Path::new(".")),
                )?;
                serde_json::to_writer_pretty(&mut file, &snapshot)?;
                file.flush()?;
                file.persist(path)?;
                Ok(())
            })() {
                eprintln!("Failed to persist provider version cache: {err:#}");
            }
        }
    }

    async fn fetch_from_source(
        &self,
        source: &UpstreamVersionSource,
        channel: ReleaseChannel,
        fallback_notes_url: Option<&str>,
    ) -> Result<LatestVersionInfo> {
        match source {
            UpstreamVersionSource::PlainText { url } => {
                let body = self
                    .client
                    .get(*url)
                    .send()
                    .await?
                    .error_for_status()?
                    .text()
                    .await?;
                let parsed = SemVer::parse(body.trim())
                    .ok_or_else(|| anyhow!("Invalid version from {url}"))?;
                if channel == ReleaseChannel::Stable && parsed.is_prerelease() {
                    bail!("Upstream version from {url} is a prerelease");
                }
                Ok(LatestVersionInfo {
                    version: parsed.to_string(),
                    release_notes_url: fallback_notes_url.map(str::to_string),
                    source: url.to_string(),
                    published_at: None,
                    is_prerelease: parsed.is_prerelease(),
                })
            }
            UpstreamVersionSource::NpmRegistry { package } => {
                self.fetch_npm_latest(package, channel, fallback_notes_url)
                    .await
            }
            UpstreamVersionSource::GitHubReleases { owner, repo } => {
                self.fetch_github_latest(owner, repo, channel, fallback_notes_url)
                    .await
            }
        }
    }

    async fn fetch_npm_latest(
        &self,
        package: &str,
        channel: ReleaseChannel,
        fallback_notes_url: Option<&str>,
    ) -> Result<LatestVersionInfo> {
        let url = format!("https://registry.npmjs.org/{package}/latest");
        let resp = self
            .client
            .get(&url)
            .header("Accept", "application/json")
            .send()
            .await
            .with_context(|| format!("Failed to reach npm registry for {package}"))?;
        if !resp.status().is_success() {
            bail!("npm registry returned HTTP {} for {package}", resp.status());
        }
        let body: NpmLatestResponse = resp
            .json()
            .await
            .with_context(|| format!("Failed to parse npm metadata for {package}"))?;

        let parsed = SemVer::parse(&body.version)
            .ok_or_else(|| anyhow!("Invalid semver '{}' from npm for {package}", body.version))?;
        if channel == ReleaseChannel::Stable && parsed.is_prerelease() {
            bail!("Upstream npm latest '{}' is a prerelease", body.version);
        }

        Ok(LatestVersionInfo {
            version: parsed.to_string(),
            release_notes_url: fallback_notes_url
                .map(str::to_string)
                .or_else(|| Some(format!("https://www.npmjs.com/package/{package}"))),
            source: format!("npm:{package}"),
            published_at: None,
            is_prerelease: parsed.is_prerelease(),
        })
    }

    async fn fetch_github_latest(
        &self,
        owner: &str,
        repo: &str,
        channel: ReleaseChannel,
        fallback_notes_url: Option<&str>,
    ) -> Result<LatestVersionInfo> {
        let url = format!("https://api.github.com/repos/{owner}/{repo}/releases/latest");
        let resp = self
            .client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .with_context(|| format!("Failed to reach GitHub Releases for {owner}/{repo}"))?;
        if !resp.status().is_success() {
            bail!(
                "GitHub Releases API returned HTTP {} for {owner}/{repo}",
                resp.status()
            );
        }
        let release: GithubReleaseResponse = resp
            .json()
            .await
            .with_context(|| format!("Failed to parse GitHub release for {owner}/{repo}"))?;

        let parsed = parse_github_tag(owner, repo, &release.tag_name).ok_or_else(|| {
            anyhow!(
                "Invalid semver '{}' from GitHub release {owner}/{repo}",
                release.tag_name
            )
        })?;
        let is_pre = release.prerelease || parsed.is_prerelease();
        if channel == ReleaseChannel::Stable && is_pre {
            bail!("GitHub release '{}' is a prerelease", release.tag_name);
        }

        let published_at = release
            .published_at
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc));

        Ok(LatestVersionInfo {
            version: parsed.to_string(),
            release_notes_url: Some(release.html_url)
                .filter(|u| !u.is_empty())
                .or_else(|| fallback_notes_url.map(str::to_string)),
            source: format!("github:{owner}/{repo}"),
            published_at,
            is_prerelease: is_pre,
        })
    }
}

fn parse_github_tag(owner: &str, repo: &str, tag: &str) -> Option<SemVer> {
    let tag = tag.trim();
    let tag = if (owner, repo) == ("openai", "codex") {
        tag.strip_prefix("rust-").unwrap_or(tag)
    } else {
        tag
    };
    SemVer::parse(tag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_codex_rust_release_tags() {
        assert_eq!(
            parse_github_tag("openai", "codex", "rust-v0.172.0")
                .unwrap()
                .to_string(),
            "0.172.0"
        );
        assert!(parse_github_tag("other", "repo", "rust-v0.172.0").is_none());
        assert!(parse_github_tag("other", "repo", "v0.172.0").is_some());
    }
}

#[derive(Debug, Deserialize)]
struct NpmLatestResponse {
    version: String,
}

#[derive(Debug, Deserialize)]
struct GithubReleaseResponse {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    published_at: Option<String>,
}
