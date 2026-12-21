use crate::host::validate_wasm_component;
use crate::manager::WasmExtensionManager;
use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use flate2::read::GzDecoder;
use same_core::{InstalledExtensionRecord, Storage};
use same_ext_api::{CapabilityGrant, ExtensionLogLevel, ExtensionManifest, ExtensionRuntimeStatus};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

const MAX_ARCHIVE_FILES: usize = 512;
const MAX_UNCOMPRESSED_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DOWNLOAD_BYTES: usize = 32 * 1024 * 1024;
const RESERVED_PREFIXES: &[&str] = &["memory_", "quest_", "party_", "task_"];

#[derive(Debug, Clone)]
pub enum InstallSource {
    Directory(PathBuf),
    Archive(PathBuf),
    Url(String),
}

impl InstallSource {
    pub fn from_input(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            bail!("install source must not be empty");
        }
        if trimmed.starts_with("https://")
            || trimmed.starts_with("http://")
            || trimmed.starts_with("github:")
        {
            return Ok(Self::Url(trimmed.to_string()));
        }
        let path = PathBuf::from(trimmed);
        if path.is_dir() {
            Ok(Self::Directory(path))
        } else if path.is_file() {
            Ok(Self::Archive(path))
        } else {
            bail!("install source not found: {}", path.display());
        }
    }
}

#[derive(Debug, Clone)]
pub struct InstallResult {
    pub record: InstalledExtensionRecord,
    pub manifest: ExtensionManifest,
    pub requested_capabilities: usize,
}

#[derive(Debug, Clone)]
pub struct UpdateOutcome {
    pub extension_id: String,
    pub previous_version: String,
    pub new_version: String,
    pub requires_permission_review: bool,
}

#[derive(Clone)]
pub struct ExtensionPackageManager {
    storage: Arc<Storage>,
    extensions_root: PathBuf,
    manager: WasmExtensionManager,
}

impl ExtensionPackageManager {
    pub fn new(
        storage: Arc<Storage>,
        extensions_root: PathBuf,
        manager: WasmExtensionManager,
    ) -> Self {
        Self {
            storage,
            extensions_root,
            manager,
        }
    }

    pub fn extensions_root(&self) -> &Path {
        &self.extensions_root
    }

    pub fn install(&self, source: InstallSource) -> Result<InstallResult> {
        let staged = self.stage_source(&source)?;
        let res = self.commit_install(&staged, false);
        let _ = fs::remove_dir_all(&staged.dir);
        res
    }

    /// Convenience helper for CLI / tests: installs and immediately grants all
    /// declared capabilities (after validation).
    pub fn install_and_grant_all(&self, source: InstallSource) -> Result<InstallResult> {
        let result = self.install(source)?;
        let grants: Vec<CapabilityGrant> = result
            .manifest
            .requested_capabilities()
            .into_iter()
            .map(|req| CapabilityGrant {
                capability: req.key.as_str().to_string(),
                scope: req.scope,
                granted: true,
            })
            .collect();
        self.storage
            .set_extension_capabilities(&result.record.id, &grants)?;
        Ok(result)
    }

    pub fn update(&self, extension_id: &str, source: InstallSource) -> Result<UpdateOutcome> {
        let existing = self
            .storage
            .get_installed_extension(extension_id)?
            .ok_or_else(|| anyhow!("extension '{extension_id}' is not installed"))?;
        let old_manifest = ExtensionManifest::from_third_party_toml_str(&existing.manifest_toml)?;
        let old_grants = self.storage.get_extension_capabilities(extension_id)?;
        let was_enabled = self
            .storage
            .is_extension_enabled(extension_id)
            .unwrap_or(false);

        let staged = self.stage_source(&source)?;
        if staged.manifest.id.as_str() != extension_id {
            let _ = fs::remove_dir_all(&staged.dir);
            bail!(
                "update package ID ({}) does not match installed extension ({extension_id})",
                staged.manifest.id
            );
        }

        // Check tool name collisions excluding this extension itself.
        if let Err(err) = self.check_tool_collisions(&staged.manifest, Some(extension_id)) {
            let _ = fs::remove_dir_all(&staged.dir);
            return Err(err);
        }

        // Merge capabilities: keep existing grants; new capabilities start ungranted.
        let mut new_grants = Vec::new();
        let mut has_new_unapproved = false;
        for req in staged.manifest.requested_capabilities() {
            let cap = req.key.as_str().to_string();
            let previously_granted = old_grants
                .iter()
                .find(|g| g.capability == cap && g.scope == req.scope)
                .is_some_and(|g| g.granted);
            if !previously_granted {
                has_new_unapproved = true;
            }
            new_grants.push(CapabilityGrant {
                capability: cap,
                scope: req.scope,
                granted: previously_granted,
            });
        }

        // Stop active worker cleanly first so in-flight work and on_disable/on_unload
        // finish persisting KV/settings before we take the rollback snapshot.
        self.manager.stop_extension(extension_id);

        // Snapshot DB state AFTER stopping the old worker and BEFORE swapping package files
        // so shutdown writes are preserved and a DB read error cannot leave an old DB record
        // pointing at a new package directory.
        let (state_snap, old_schema_ver) = match (|| -> Result<_> {
            let snap = self.storage.snapshot_extension_state(extension_id)?;
            let schema_ver = self
                .storage
                .current_extension_schema_version(extension_id)?;
            Ok((snap, schema_ver))
        })() {
            Ok(v) => v,
            Err(err) => {
                let _ = fs::remove_dir_all(&staged.dir);
                if was_enabled {
                    let _ = self.manager.start_extension(extension_id);
                }
                return Err(err);
            }
        };
        let new_schema_ver = old_schema_ver.saturating_add(1);

        let ext_root = self.extensions_root.join(extension_id);
        let current_dir = ext_root.join("current");
        let backup_dir = ext_root.join("backup");
        if backup_dir.exists() {
            let _ = fs::remove_dir_all(&backup_dir);
        }
        if current_dir.exists() {
            if let Err(err) =
                fs::rename(&current_dir, &backup_dir).context("failed to backup current package")
            {
                let _ = fs::remove_dir_all(&staged.dir);
                if was_enabled {
                    let _ = self.manager.start_extension(extension_id);
                }
                return Err(err);
            }
        }
        if let Err(err) = copy_dir_recursive(&staged.dir, &current_dir) {
            let _ = fs::remove_dir_all(&current_dir);
            if backup_dir.exists() {
                let _ = fs::rename(&backup_dir, &current_dir);
            }
            let _ = fs::remove_dir_all(&staged.dir);
            if was_enabled {
                let _ = self.manager.start_extension(extension_id);
            }
            return Err(err);
        }
        let _ = fs::remove_dir_all(&staged.dir);

        let hook_result = (|| -> Result<()> {
            self.storage
                .set_extension_capabilities(extension_id, &new_grants)?;
            self.manager.run_update_hooks(
                &staged.manifest,
                &staged.wasm_bytes,
                old_schema_ver,
                new_schema_ver,
            )?;
            self.storage
                .record_extension_schema_version(extension_id, new_schema_ver)?;

            let now = Utc::now().to_rfc3339();
            let next_enabled = was_enabled && !has_new_unapproved;
            let updated_rec = InstalledExtensionRecord {
                id: extension_id.to_string(),
                kind: "wasm".to_string(),
                version: staged.manifest.version.clone(),
                manifest_toml: staged.manifest_toml.clone(),
                package_dir: current_dir.to_string_lossy().to_string(),
                sha256: staged.sha256.clone(),
                runtime_status: if next_enabled {
                    ExtensionRuntimeStatus::Enabled
                } else {
                    ExtensionRuntimeStatus::Disabled
                },
                fault_reason: None,
                installed_at: existing.installed_at.clone(),
                updated_at: now,
                previous_version: Some(old_manifest.version.clone()),
                previous_backup_dir: Some(backup_dir.to_string_lossy().to_string()),
            };
            self.storage.upsert_installed_extension(&updated_rec)?;
            self.storage
                .set_extension_enabled(extension_id, next_enabled)?;
            Ok(())
        })();

        if let Err(err) = hook_result {
            // Rollback directory, DB metadata, capabilities, KV, migrations, and settings!
            let _ = fs::remove_dir_all(&current_dir);
            if backup_dir.exists() {
                let _ = fs::rename(&backup_dir, &current_dir);
            }
            let _ = self
                .storage
                .restore_extension_state(extension_id, &state_snap);
            let _ = self
                .storage
                .set_extension_capabilities(extension_id, &old_grants);
            let _ = self.storage.upsert_installed_extension(&existing);
            let _ = self
                .storage
                .set_extension_enabled(extension_id, was_enabled);
            let _ = self.storage.append_extension_log(
                extension_id,
                ExtensionLogLevel::Error,
                &format!(
                    "Update to v{} failed and rolled back to v{}: {err:#}",
                    staged.manifest.version, old_manifest.version
                ),
            );
            if was_enabled {
                let _ = self.manager.start_extension(extension_id);
            }
            return Err(err.context(format!(
                "update failed and safely rolled back to v{}",
                old_manifest.version
            )));
        }

        let _ = fs::remove_dir_all(&backup_dir);
        let _ = self.storage.append_extension_log(
            extension_id,
            ExtensionLogLevel::Info,
            &format!(
                "Updated from v{} to v{}",
                old_manifest.version, staged.manifest.version
            ),
        );
        if was_enabled && !has_new_unapproved {
            self.manager.start_extension(extension_id)?;
        }

        Ok(UpdateOutcome {
            extension_id: extension_id.to_string(),
            previous_version: old_manifest.version,
            new_version: staged.manifest.version,
            requires_permission_review: has_new_unapproved,
        })
    }

    pub fn uninstall(&self, extension_id: &str, delete_user_data: bool) -> Result<()> {
        self.manager.stop_extension(extension_id);
        let ext_root = self.extensions_root.join(extension_id);
        if ext_root.exists() {
            fs::remove_dir_all(&ext_root)
                .with_context(|| format!("failed to remove {}", ext_root.display()))?;
        }
        self.storage
            .delete_extension_on_uninstall(extension_id, delete_user_data)?;
        Ok(())
    }

    fn commit_install(
        &self,
        staged: &StagedPackage,
        allow_overwrite: bool,
    ) -> Result<InstallResult> {
        let id = staged.manifest.id.as_str();
        if !allow_overwrite && self.storage.get_installed_extension(id)?.is_some() {
            bail!("extension '{id}' is already installed (use update instead)");
        }
        self.check_tool_collisions(&staged.manifest, None)?;

        let current_dir = self.extensions_root.join(id).join("current");
        if current_dir.exists() {
            fs::remove_dir_all(&current_dir)?;
        }
        copy_dir_recursive(&staged.dir, &current_dir)?;

        let now = Utc::now().to_rfc3339();
        let rec = InstalledExtensionRecord {
            id: id.to_string(),
            kind: "wasm".to_string(),
            version: staged.manifest.version.clone(),
            manifest_toml: staged.manifest_toml.clone(),
            package_dir: current_dir.to_string_lossy().to_string(),
            sha256: staged.sha256.clone(),
            runtime_status: ExtensionRuntimeStatus::Disabled,
            fault_reason: None,
            installed_at: now.clone(),
            updated_at: now,
            previous_version: None,
            previous_backup_dir: None,
        };
        let reqs = staged.manifest.requested_capabilities();
        let grants: Vec<CapabilityGrant> = reqs
            .iter()
            .map(|r| CapabilityGrant {
                capability: r.key.as_str().to_string(),
                scope: r.scope.clone(),
                granted: false,
            })
            .collect();
        self.storage.upsert_installed_extension(&rec)?;
        self.storage.set_extension_enabled(id, false)?;
        self.storage.set_extension_capabilities(id, &grants)?;
        let _ = self.storage.append_extension_log(
            id,
            ExtensionLogLevel::Info,
            &format!("Installed package v{}", staged.manifest.version),
        );

        Ok(InstallResult {
            record: rec,
            manifest: staged.manifest.clone(),
            requested_capabilities: reqs.len(),
        })
    }

    fn check_tool_collisions(
        &self,
        manifest: &ExtensionManifest,
        self_id: Option<&str>,
    ) -> Result<()> {
        for tool in &manifest.contributions.mcp_tools {
            if RESERVED_PREFIXES
                .iter()
                .any(|prefix| tool.name.starts_with(prefix))
            {
                bail!("MCP tool '{}' uses reserved SAME prefix", tool.name);
            }
        }
        let installed = self.storage.list_installed_extensions()?;
        for rec in installed {
            if self_id == Some(rec.id.as_str()) {
                continue;
            }
            if let Ok(other) = ExtensionManifest::from_third_party_toml_str(&rec.manifest_toml) {
                for tool in &manifest.contributions.mcp_tools {
                    if other
                        .contributions
                        .mcp_tools
                        .iter()
                        .any(|t| t.name == tool.name)
                    {
                        bail!(
                            "MCP tool '{}' collides with already-installed extension '{}'",
                            tool.name,
                            rec.id
                        );
                    }
                }
            }
        }
        Ok(())
    }

    fn stage_source(&self, source: &InstallSource) -> Result<StagedPackage> {
        let staging_dir = self
            .extensions_root
            .join(".staging")
            .join(Uuid::new_v4().to_string());
        fs::create_dir_all(&staging_dir)?;

        let load_res = (|| -> Result<StagedPackage> {
            match source {
                InstallSource::Directory(dir) => {
                    if !dir.is_dir() {
                        bail!("package directory does not exist: {}", dir.display());
                    }
                    copy_dir_recursive(dir, &staging_dir)?;
                }
                InstallSource::Archive(path) => {
                    let bytes = fs::read(path)
                        .with_context(|| format!("failed to read archive {}", path.display()))?;
                    extract_archive_bytes(&bytes, path, &staging_dir)?;
                }
                InstallSource::Url(url) => {
                    let (bytes, hint_name) = download_remote_package(url)?;
                    extract_archive_bytes(&bytes, Path::new(&hint_name), &staging_dir)?;
                }
            }

            let pkg_root = unwrap_single_root_dir(&staging_dir)?;
            if pkg_root != staging_dir {
                let flattened = self
                    .extensions_root
                    .join(".staging")
                    .join(Uuid::new_v4().to_string());
                copy_dir_recursive(&pkg_root, &flattened)?;
                let _ = fs::remove_dir_all(&staging_dir);
                return validate_staged_dir(flattened, self.manager.engine());
            }
            validate_staged_dir(staging_dir.clone(), self.manager.engine())
        })();

        if load_res.is_err() {
            let _ = fs::remove_dir_all(&staging_dir);
        }
        load_res
    }
}

struct StagedPackage {
    dir: PathBuf,
    manifest: ExtensionManifest,
    manifest_toml: String,
    wasm_bytes: Vec<u8>,
    sha256: String,
}

fn validate_staged_dir(dir: PathBuf, engine: &wasmtime::Engine) -> Result<StagedPackage> {
    let manifest_path = dir.join("extension.toml");
    if !manifest_path.is_file() {
        bail!("extension package is missing extension.toml");
    }
    let manifest_toml =
        fs::read_to_string(&manifest_path).context("failed to read extension.toml")?;
    let manifest = ExtensionManifest::from_third_party_toml_str(&manifest_toml)?;

    let wasm_path = dir.join(&manifest.runtime.entrypoint);
    if !wasm_path.is_file() {
        bail!(
            "extension package is missing WASM entrypoint '{}'",
            manifest.runtime.entrypoint
        );
    }
    let wasm_bytes = fs::read(&wasm_path).context("failed to read WASM entrypoint")?;
    validate_wasm_component(engine, &wasm_bytes)?;

    let mut hasher = Sha256::new();
    hasher.update(manifest_toml.as_bytes());
    hasher.update(&wasm_bytes);
    let sha256 = format!("{:x}", hasher.finalize());

    Ok(StagedPackage {
        dir,
        manifest,
        manifest_toml,
        wasm_bytes,
        sha256,
    })
}

fn unwrap_single_root_dir(dir: &Path) -> Result<PathBuf> {
    if dir.join("extension.toml").is_file() {
        return Ok(dir.to_path_buf());
    }
    let mut subdirs = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            subdirs.push(entry.path());
        }
    }
    if subdirs.len() == 1 && subdirs[0].join("extension.toml").is_file() {
        return Ok(subdirs.remove(0));
    }
    Ok(dir.to_path_buf())
}

fn extract_archive_bytes(bytes: &[u8], hint: &Path, dest: &Path) -> Result<()> {
    let name = hint
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name.ends_with(".zip") || bytes.starts_with(b"PK\x03\x04") {
        extract_zip_safely(bytes, dest)
    } else if name.ends_with(".tar.gz")
        || name.ends_with(".tgz")
        || bytes.starts_with(&[0x1f, 0x8b])
    {
        extract_targz_safely(bytes, dest)
    } else {
        bail!("unsupported extension package format (expected directory, .tar.gz/.tgz, or .zip)");
    }
}

fn validate_rel_archive_path(rel: &Path) -> Result<()> {
    if rel.is_absolute() {
        bail!("archive contains absolute path: {}", rel.display());
    }
    for comp in rel.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            _ => bail!("archive contains unsafe path component: {}", rel.display()),
        }
    }
    Ok(())
}

fn extract_targz_safely(bytes: &[u8], dest: &Path) -> Result<()> {
    let gz = GzDecoder::new(Cursor::new(bytes));
    let mut archive = tar::Archive::new(gz);
    let mut count = 0usize;
    let mut total_bytes = 0u64;
    for entry in archive.entries()? {
        let mut entry = entry?;
        count += 1;
        if count > MAX_ARCHIVE_FILES {
            bail!("archive exceeds maximum file count ({MAX_ARCHIVE_FILES})");
        }
        let kind = entry.header().entry_type();
        if kind.is_symlink() || kind.is_hard_link() {
            bail!("archive contains disallowed symlink or hardlink");
        }
        let rel = entry.path()?.into_owned();
        validate_rel_archive_path(&rel)?;
        let out_path = dest.join(&rel);
        if kind.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else if kind.is_file() {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let size = entry.size();
            total_bytes = total_bytes.saturating_add(size);
            if total_bytes > MAX_UNCOMPRESSED_BYTES {
                bail!("archive exceeds maximum uncompressed size (64 MiB)");
            }
            let mut out = fs::File::create(&out_path)?;
            std::io::copy(&mut entry.by_ref().take(MAX_UNCOMPRESSED_BYTES), &mut out)?;
        }
    }
    Ok(())
}

fn extract_zip_safely(bytes: &[u8], dest: &Path) -> Result<()> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
    if archive.len() > MAX_ARCHIVE_FILES {
        bail!("zip archive exceeds maximum file count ({MAX_ARCHIVE_FILES})");
    }
    let mut total_bytes = 0u64;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        if file.is_symlink() {
            bail!("zip archive contains disallowed symlink");
        }
        let Some(rel) = file.enclosed_name() else {
            bail!("zip archive contains unsafe entry path");
        };
        validate_rel_archive_path(&rel)?;
        let out_path = dest.join(&rel);
        if file.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            total_bytes = total_bytes.saturating_add(file.size());
            if total_bytes > MAX_UNCOMPRESSED_BYTES {
                bail!("zip archive exceeds maximum uncompressed size (64 MiB)");
            }
            let mut out = fs::File::create(&out_path)?;
            std::io::copy(&mut file.by_ref().take(MAX_UNCOMPRESSED_BYTES), &mut out)?;
        }
    }
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path())?;
        if meta.file_type().is_symlink() {
            bail!("symlinks are not permitted inside extension packages");
        }
        let target = dst.join(entry.file_name());
        if meta.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if meta.is_file() {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct GithubReleaseJson {
    assets: Vec<GithubAssetJson>,
}

#[derive(Deserialize)]
struct GithubAssetJson {
    name: String,
    browser_download_url: String,
}

fn download_remote_package(raw_url: &str) -> Result<(Vec<u8>, String)> {
    type DownloadFuture =
        std::pin::Pin<Box<dyn std::future::Future<Output = Result<(Vec<u8>, String)>> + Send>>;
    let run_async = |fut: DownloadFuture| -> Result<(Vec<u8>, String)> {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            tokio::task::block_in_place(|| handle.block_on(fut))
        } else {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(fut)
        }
    };
    let url = raw_url.to_string();
    run_async(Box::pin(async move { fetch_remote_async(&url).await }))
}

async fn fetch_remote_async(raw_url: &str) -> Result<(Vec<u8>, String)> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("SAME-Extension-Installer/1.0")
        .build()?;

    let (asset_url, asset_name, checksum_url) = if let Some(spec) = raw_url.strip_prefix("github:")
    {
        let (repo, tag) = match spec.split_once('@') {
            Some((r, t)) => (r.trim(), Some(t.trim())),
            None => (spec.trim(), None),
        };
        if !repo.contains('/') {
            bail!("invalid GitHub release spec '{raw_url}' (expected github:owner/repo[@tag])");
        }
        let api_url = match tag {
            Some(t) => format!("https://api.github.com/repos/{repo}/releases/tags/{t}"),
            None => format!("https://api.github.com/repos/{repo}/releases/latest"),
        };
        let release: GithubReleaseJson = client
            .get(&api_url)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let asset = release
            .assets
            .iter()
            .find(|a| {
                a.name.ends_with(".tar.gz") || a.name.ends_with(".tgz") || a.name.ends_with(".zip")
            })
            .ok_or_else(|| anyhow!("no .tar.gz or .zip asset found in GitHub release {repo}"))?;
        let checksum = release
            .assets
            .iter()
            .find(|a| a.name == "SHA256SUMS.txt" || a.name == format!("{}.sha256", asset.name))
            .map(|a| a.browser_download_url.clone());
        (
            asset.browser_download_url.clone(),
            asset.name.clone(),
            checksum,
        )
    } else {
        if !raw_url.starts_with("https://") {
            bail!("remote extension downloads require HTTPS");
        }
        let name = raw_url
            .split('/')
            .next_back()
            .unwrap_or("extension.tar.gz")
            .split('?')
            .next()
            .unwrap_or("extension.tar.gz")
            .to_string();
        (raw_url.to_string(), name, None)
    };

    let bytes = client
        .get(&asset_url)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    if bytes.len() > MAX_DOWNLOAD_BYTES {
        bail!("downloaded package exceeds {MAX_DOWNLOAD_BYTES} bytes");
    }

    if let Some(sum_url) = checksum_url {
        let sum_text = client
            .get(&sum_url)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let actual_hex = format!("{:x}", hasher.finalize());
        let matched = sum_text.lines().any(|line| {
            let mut parts = line.split_whitespace();
            let Some(expected) = parts.next() else {
                return false;
            };
            expected.eq_ignore_ascii_case(&actual_hex)
                && parts
                    .next()
                    .is_none_or(|fname| fname.trim_start_matches('*') == asset_name)
        });
        if !matched {
            bail!("SHA-256 verification failed for downloaded asset '{asset_name}'");
        }
    }

    Ok((bytes.to_vec(), asset_name))
}
