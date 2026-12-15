use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use std::cmp::Ordering;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

/// Executable path captured before `self_replace` renames over it (on Linux,
/// `/proc/self/exe` gains a ` (deleted)` suffix after replacement).
static ORIGINAL_EXE: OnceLock<PathBuf> = OnceLock::new();

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GITHUB_REPO: &str = "xsota/same";

/// True for `--release` builds (what CI ships).
pub const IS_RELEASE_BUILD: bool = !cfg!(debug_assertions);
/// Short commit hash the binary was built from ("unknown" without git).
pub const GIT_SHA: &str = env!("SAME_GIT_SHA");

/// The version shown to users: `v0.1.0` for release builds, and
/// `v0.1.0-dev (abc1234)` for debug builds.
pub fn display_version() -> String {
    if IS_RELEASE_BUILD {
        format!("v{CURRENT_VERSION}")
    } else {
        format!("v{CURRENT_VERSION}-dev ({GIT_SHA})")
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub html_url: String,
    pub notes: String,
    pub download_url: Option<String>,
    pub asset_name: Option<String>,
    /// URL of the release's `SHA256SUMS.txt` asset.
    pub checksums_url: Option<String>,
}

/// Name of the checksum manifest the release workflow publishes.
const CHECKSUMS_ASSET_NAME: &str = "SHA256SUMS.txt";

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum UpdateCheckOutcome {
    UpToDate { current: String, latest: String },
    Available(ReleaseInfo),
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
}

pub fn expected_asset_suffix() -> Option<&'static str> {
    asset_suffix_for(
        std::env::consts::OS,
        std::env::consts::ARCH,
        running_app_bundle().is_some(),
    )
}

/// The release asset to update from. On macOS only SAME.app can update
/// itself (from the `.app.zip`); a bare `same` binary there (e.g. built from
/// source) has no release asset and is reinstalled from the DMG instead.
fn asset_suffix_for(os: &str, arch: &str, in_app_bundle: bool) -> Option<&'static str> {
    match (os, arch, in_app_bundle) {
        ("linux", "x86_64", _) => Some("linux-x86_64.tar.gz"),
        ("windows", "x86_64", _) => Some("windows-x86_64.zip"),
        ("macos", "aarch64", true) => Some("macos-aarch64.app.zip"),
        ("macos", "x86_64", true) => Some("macos-x86_64.app.zip"),
        _ => None,
    }
}

/// Bundle identifier of SAME.app (see `scripts/package-macos.sh`).
pub const MACOS_BUNDLE_ID: &str = "rip.shark.same";

/// The SAME.app bundle the running executable lives in (macOS only).
pub fn running_app_bundle() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    static BUNDLE: OnceLock<Option<PathBuf>> = OnceLock::new();
    BUNDLE
        .get_or_init(|| {
            // Resolve symlinks (e.g. `/usr/local/bin/same` pointing into the
            // bundle) so a CLI launch still updates the bundle as a whole.
            let exe = std::env::current_exe().ok()?;
            let exe = fs::canonicalize(&exe).unwrap_or(exe);
            app_bundle_of(&exe)
        })
        .clone()
}

/// `<X>.app` for an executable at `<X>.app/Contents/MacOS/<exe>`.
fn app_bundle_of(exe: &Path) -> Option<PathBuf> {
    let macos_dir = exe.parent()?;
    let contents = macos_dir.parent()?;
    let bundle = contents.parent()?;
    let is_bundle = macos_dir.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app"
        && contents.join("Info.plist").is_file();
    is_bundle.then(|| bundle.to_path_buf())
}

/// Why SAME.app cannot be updated where it is. The UI shows a localized
/// message for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BundleNotWritable {
    /// macOS runs the app from a randomized read-only copy (App
    /// Translocation) because it was opened straight from Downloads or a
    /// disk image without being moved to Applications.
    Translocated,
    /// The bundle is on a read-only volume such as the mounted DMG.
    ReadOnlyVolume(PathBuf),
    /// No write permission for the folder containing SAME.app.
    PermissionDenied(PathBuf),
}

impl std::fmt::Display for BundleNotWritable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Translocated => write!(
                f,
                "SAME is running from a temporary location (App Translocation). \
                 Move SAME.app to the Applications folder, open it from there and update again"
            ),
            Self::ReadOnlyVolume(p) => write!(
                f,
                "{} is on a read-only volume. Copy SAME.app to the Applications folder and update from there",
                p.display()
            ),
            Self::PermissionDenied(p) => write!(
                f,
                "No permission to write to {}. Download the latest DMG and reinstall SAME.app, \
                 or move it to a folder you can write to",
                p.display()
            ),
        }
    }
}

impl std::error::Error for BundleNotWritable {}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SemVer {
    major: u64,
    minor: u64,
    patch: u64,
    /// Empty means a stable release (higher precedence than any prerelease).
    prerelease: Vec<String>,
}

fn parse_semver(v: &str) -> Option<SemVer> {
    let trimmed = v.trim().trim_start_matches('v').trim_start_matches('V');
    let without_build = trimmed.split('+').next()?;
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let prerelease = match pre {
        Some(p) if !p.is_empty() => p.split('.').map(str::to_string).collect(),
        _ => Vec::new(),
    };
    Some(SemVer {
        major,
        minor,
        patch,
        prerelease,
    })
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(
                || match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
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
                },
            )
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub fn is_newer_version(latest: &str, current: &str) -> bool {
    match (parse_semver(latest), parse_semver(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

fn build_http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(format!("same/{CURRENT_VERSION}"))
        .timeout(Duration::from_secs(30))
        .build()
        .context("Failed to create HTTP client")
}

pub async fn check_for_updates() -> Result<UpdateCheckOutcome> {
    let client = build_http_client()?;
    let url = format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest");
    let resp = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .context("Failed to reach GitHub Releases API")?;

    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(UpdateCheckOutcome::UpToDate {
            current: CURRENT_VERSION.to_string(),
            latest: CURRENT_VERSION.to_string(),
        });
    }

    if !resp.status().is_success() {
        bail!("GitHub API returned HTTP {}", resp.status());
    }

    let release: GithubRelease = resp
        .json()
        .await
        .context("Failed to parse GitHub release response")?;

    let latest_version = release
        .tag_name
        .trim()
        .trim_start_matches('v')
        .trim_start_matches('V')
        .to_string();

    if !is_newer_version(&latest_version, CURRENT_VERSION) {
        return Ok(UpdateCheckOutcome::UpToDate {
            current: CURRENT_VERSION.to_string(),
            latest: latest_version,
        });
    }

    let suffix = expected_asset_suffix();
    let matched_asset =
        suffix.and_then(|suf| release.assets.iter().find(|a| a.name.ends_with(suf)));
    let checksums_asset = release
        .assets
        .iter()
        .find(|a| a.name == CHECKSUMS_ASSET_NAME);

    Ok(UpdateCheckOutcome::Available(ReleaseInfo {
        version: latest_version,
        tag: release.tag_name,
        html_url: release.html_url,
        notes: release.body.unwrap_or_default(),
        download_url: matched_asset.map(|a| a.browser_download_url.clone()),
        asset_name: matched_asset.map(|a| a.name.clone()),
        checksums_url: checksums_asset.map(|a| a.browser_download_url.clone()),
    }))
}

pub async fn download_and_install(release: &ReleaseInfo) -> Result<()> {
    // Check where SAME.app would be replaced before downloading anything.
    let bundle = running_app_bundle();
    if let Some(bundle) = &bundle {
        let bundle = bundle.clone();
        tokio::task::spawn_blocking(move || check_bundle_writable(&bundle))
            .await
            .context("Update task panicked")??;
    }

    let download_url = release
        .download_url
        .as_deref()
        .ok_or_else(|| anyhow!("No release archive found for this platform"))?;
    let asset_name = release
        .asset_name
        .as_deref()
        .ok_or_else(|| anyhow!("No release archive found for this platform"))?;
    // Refuse to install anything we cannot verify.
    let checksums_url = release.checksums_url.as_deref().ok_or_else(|| {
        anyhow!("Release has no {CHECKSUMS_ASSET_NAME}; refusing to install unverified update")
    })?;

    let client = reqwest::Client::builder()
        .user_agent(format!("same/{CURRENT_VERSION}"))
        .timeout(Duration::from_secs(300))
        .build()
        .context("Failed to create HTTP client")?;

    let sums_resp = client
        .get(checksums_url)
        .send()
        .await
        .context("Failed to download checksum manifest")?;
    if !sums_resp.status().is_success() {
        bail!(
            "Checksum manifest download failed with HTTP {}",
            sums_resp.status()
        );
    }
    let sums_text = sums_resp
        .text()
        .await
        .context("Failed to read checksum manifest")?;
    let expected_sha256 = find_checksum(&sums_text, asset_name)
        .ok_or_else(|| anyhow!("{asset_name} is not listed in {CHECKSUMS_ASSET_NAME}"))?;

    let resp = client
        .get(download_url)
        .send()
        .await
        .context("Failed to download update archive")?;

    if !resp.status().is_success() {
        bail!("Download failed with HTTP {}", resp.status());
    }

    let bytes = resp
        .bytes()
        .await
        .context("Failed to read update archive body")?
        .to_vec();

    let actual_sha256 = sha256_hex(&bytes);
    if !actual_sha256.eq_ignore_ascii_case(&expected_sha256) {
        bail!(
            "Checksum mismatch for {asset_name}: expected {expected_sha256}, got {actual_sha256}"
        );
    }

    let asset_name = asset_name.to_string();
    let version = release.version.clone();
    tokio::task::spawn_blocking(move || match bundle {
        Some(bundle) if asset_name.ends_with(".app.zip") => {
            install_app_bundle(&bytes, &bundle, &version)
        }
        _ => extract_and_replace(&bytes, &asset_name),
    })
    .await
    .context("Update task panicked")??;

    Ok(())
}

/// Fails with [`BundleNotWritable`] when SAME.app at `bundle` cannot be
/// replaced in place.
fn check_bundle_writable(bundle: &Path) -> Result<()> {
    if bundle
        .components()
        .any(|c| c.as_os_str() == "AppTranslocation")
    {
        return Err(BundleNotWritable::Translocated.into());
    }
    let parent = bundle
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent folder", bundle.display()))?;
    let probe = parent.join(format!(".same-write-test-{}", uuid::Uuid::new_v4()));
    match fs::create_dir(&probe) {
        Ok(()) => {
            let _ = fs::remove_dir(&probe);
        }
        Err(err) => return Err(not_writable_error(parent, err)),
    }
    Ok(())
}

fn not_writable_error(dir: &Path, err: std::io::Error) -> anyhow::Error {
    // EROFS (30 on Linux and macOS): read-only file system.
    if err.raw_os_error() == Some(30) {
        return BundleNotWritable::ReadOnlyVolume(dir.to_path_buf()).into();
    }
    match err.kind() {
        std::io::ErrorKind::PermissionDenied => {
            BundleNotWritable::PermissionDenied(dir.to_path_buf()).into()
        }
        _ => anyhow::Error::new(err).context(format!("Cannot write to {}", dir.display())),
    }
}

/// Replaces SAME.app at `installed` with the one in `archive_bytes` (a
/// `.app.zip`). The new bundle is unpacked and checked next to the old one
/// first; the old bundle is only moved aside once the new one is known to
/// be complete and runnable, and is put back if the swap fails.
fn install_app_bundle(archive_bytes: &[u8], installed: &Path, version: &str) -> Result<()> {
    let parent = installed
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent folder", installed.display()))?;
    remove_stale_update_dirs(parent);
    let staging = parent.join(format!(".same-update-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&staging).map_err(|e| not_writable_error(parent, e))?;

    let result = (|| -> Result<()> {
        extract_zip_tree(archive_bytes, &staging)?;
        let staged = find_staged_app(&staging)?;
        // Make sure the executable bit survived the archive, whatever tool
        // created it.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let exe = staged.join("Contents/MacOS/same");
            if exe.is_file() {
                fs::set_permissions(&exe, fs::Permissions::from_mode(0o755))?;
            }
        }
        validate_app_bundle(&staged, version)?;
        swap_app_bundle(installed, &staged)
    })();

    let _ = fs::remove_dir_all(&staging);
    result
}

/// Removes leftovers of an earlier update that was interrupted (e.g. the
/// app was killed mid-update) next to SAME.app.
fn remove_stale_update_dirs(parent: &Path) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".same-update-") || name.starts_with(".same-previous-") {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// The single `*.app` directory at the top of an unpacked `.app.zip`.
fn find_staged_app(staging: &Path) -> Result<PathBuf> {
    let mut apps = fs::read_dir(staging)
        .context("Failed to read unpacked update")?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir() && p.extension().is_some_and(|x| x == "app"));
    let app = apps
        .next()
        .ok_or_else(|| anyhow!("Update archive does not contain an .app bundle"))?;
    if apps.next().is_some() {
        bail!("Update archive contains more than one .app bundle");
    }
    Ok(app)
}

/// Checks that `app` is a complete SAME.app for `version` and that its
/// executable runs on this Mac.
fn validate_app_bundle(app: &Path, version: &str) -> Result<()> {
    let plist_path = app.join("Contents/Info.plist");
    let exe = app.join("Contents/MacOS/same");
    for required in [&plist_path, &exe, &app.join("Contents/Resources/same.icns")] {
        if !required.is_file() {
            bail!(
                "Update is incomplete: {} is missing",
                required.strip_prefix(app).unwrap_or(required).display()
            );
        }
    }
    let plist = fs::read_to_string(&plist_path).context("Failed to read Info.plist of update")?;
    let bundle_id = plist_string(&plist, "CFBundleIdentifier");
    if bundle_id.as_deref() != Some(MACOS_BUNDLE_ID) {
        bail!(
            "Update has unexpected bundle identifier {:?}",
            bundle_id.unwrap_or_default()
        );
    }
    let bundle_version = plist_string(&plist, "SAMEVersion");
    if bundle_version.as_deref() != Some(version) {
        bail!(
            "Update bundle is version {:?}, expected {version}",
            bundle_version.unwrap_or_default()
        );
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&exe)?.permissions().mode();
        if mode & 0o111 == 0 {
            bail!("Update executable is not marked executable");
        }
    }

    // Run the new executable before touching the installed app (catches a
    // wrong architecture or a truncated download that still unzipped).
    let mut probe_cmd = std::process::Command::new(&exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        probe_cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let probe = probe_cmd
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .output()
        .context("Downloaded app could not be executed on this system")?;
    let reported = String::from_utf8_lossy(&probe.stdout);
    if !probe.status.success() || reported.trim() != format!("same v{version}") {
        bail!(
            "Downloaded app failed its check (exit {:?}): {}",
            probe.status.code(),
            reported.trim()
        );
    }
    Ok(())
}

/// The `<string>` value following `<key>{key}</key>` in an XML plist.
fn plist_string(plist: &str, key: &str) -> Option<String> {
    let rest = &plist[plist.find(&format!("<key>{key}</key>"))?..];
    let start = rest.find("<string>")? + "<string>".len();
    let end = rest[start..].find("</string>")? + start;
    // Only accept the value directly after the key.
    let between = &rest[format!("<key>{key}</key>").len()..start - "<string>".len()];
    between
        .trim()
        .is_empty()
        .then(|| rest[start..end].trim().to_string())
}

/// Moves `staged` into place at `installed`, keeping the old bundle until
/// the new one is there and restoring it if anything fails.
fn swap_app_bundle(installed: &Path, staged: &Path) -> Result<()> {
    let parent = installed
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent folder", installed.display()))?;
    let backup = parent.join(format!(".same-previous-{}.app", uuid::Uuid::new_v4()));
    fs::rename(installed, &backup).map_err(|e| {
        not_writable_error(parent, e).context("Failed to move the installed SAME.app aside")
    })?;
    if let Err(err) = fs::rename(staged, installed) {
        if let Err(restore_err) = fs::rename(&backup, installed) {
            bail!(
                "Failed to install the update ({err}) and to restore the previous app \
                 ({restore_err}); it was kept at {}",
                backup.display()
            );
        }
        return Err(
            anyhow::Error::new(err).context("Failed to move the updated SAME.app into place")
        );
    }
    if let Err(err) = fs::remove_dir_all(&backup) {
        tracing::warn!(
            "Could not remove the previous app at {}: {err}",
            backup.display()
        );
    }
    Ok(())
}

/// Unpacks a zip archive into `dest`, keeping Unix permissions and
/// symlinks and refusing entries that would land outside `dest`.
fn extract_zip_tree(archive_bytes: &[u8], dest: &Path) -> Result<()> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(archive_bytes)).context("Failed to open zip archive")?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).context("Failed to read zip entry")?;
        let rel = entry
            .enclosed_name()
            .ok_or_else(|| anyhow!("Unsafe path in update archive: {}", entry.name()))?;
        // macOS metadata that `ditto` may add; not part of the bundle.
        if rel.starts_with("__MACOSX") {
            continue;
        }
        let out = dest.join(&rel);
        let mode = entry.unix_mode();
        const S_IFMT: u32 = 0o170000;
        const S_IFLNK: u32 = 0o120000;
        if entry.is_dir() {
            fs::create_dir_all(&out)?;
            continue;
        }
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        if mode.is_some_and(|m| m & S_IFMT == S_IFLNK) {
            let mut target = String::new();
            std::io::Read::read_to_string(&mut entry, &mut target)
                .context("Failed to read symlink in update archive")?;
            // Links must stay inside the bundle. `..` is refused outright:
            // lexical normalization cannot see through an earlier link, so
            // `a -> ../..` followed by `b -> a/../..` would escape `dest`.
            let resolved = out.parent().unwrap_or(dest).join(&target);
            let has_parent_dir = Path::new(&target)
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir));
            if Path::new(&target).is_absolute()
                || has_parent_dir
                || !normalize(&resolved).starts_with(dest)
            {
                bail!("Unsafe symlink in update archive: {}", rel.display());
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(&target, &out)?;
            #[cfg(not(unix))]
            bail!("Symlinks in update archives are not supported on this platform");
            #[cfg(unix)]
            continue;
        }
        let mut file = fs::File::create(&out)
            .with_context(|| format!("Failed to create {}", out.display()))?;
        std::io::copy(&mut entry, &mut file)
            .with_context(|| format!("Failed to extract {}", rel.display()))?;
        #[cfg(unix)]
        if let Some(m) = mode {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&out, fs::Permissions::from_mode(m & 0o777))?;
        }
    }
    Ok(())
}

/// Lexically resolves `.` and `..` (the path may not exist yet).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Looks up `asset_name` in `sha256sum` output (`<hex>  <name>`, or
/// `<hex> *<name>` in binary mode) and returns its hex digest.
fn find_checksum(manifest: &str, asset_name: &str) -> Option<String> {
    manifest.lines().find_map(|line| {
        let (hash, name) = line.trim().split_once(char::is_whitespace)?;
        let name = name.trim_start().trim_start_matches('*');
        let valid_hash = hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit());
        (valid_hash && name == asset_name).then(|| hash.to_ascii_lowercase())
    })
}

fn expected_binary_name() -> &'static str {
    if cfg!(windows) {
        "same.exe"
    } else {
        "same"
    }
}

fn extract_and_replace(archive_bytes: &[u8], asset_name: &str) -> Result<()> {
    let exe_path = std::env::current_exe().ok();
    // Stage on the same filesystem as the installed binary when possible so
    // the compatibility probe works even if /tmp is mounted `noexec`.
    let staging_base = exe_path
        .as_deref()
        .and_then(|p| p.parent())
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    let tmp_dir = staging_base.join(format!(".same-update-{}", uuid::Uuid::new_v4()));
    let tmp_dir = if fs::create_dir_all(&tmp_dir).is_ok() {
        tmp_dir
    } else {
        let fallback = std::env::temp_dir().join(format!("same-update-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&fallback).context("Failed to create temporary update directory")?;
        fallback
    };

    let result = (|| -> Result<()> {
        let bin_path = if asset_name.ends_with(".zip") {
            extract_zip_binary(archive_bytes, &tmp_dir)?
        } else if asset_name.ends_with(".tar.gz") || asset_name.ends_with(".tgz") {
            extract_tar_gz_binary(archive_bytes, &tmp_dir)?
        } else {
            bail!("Unsupported archive format: {asset_name}");
        };

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&bin_path)?.permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&bin_path, perms)?;
        }

        // Verify the downloaded binary actually executes on this system
        // (catches glibc / loader mismatches before replacing the working app).
        let mut probe_cmd = std::process::Command::new(&bin_path);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            probe_cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let probe = probe_cmd
            .arg("--version")
            .output()
            .context("Downloaded binary could not be executed on this system")?;
        if !probe.status.success() {
            let stderr = String::from_utf8_lossy(&probe.stderr);
            bail!(
                "Downloaded binary failed compatibility check (exit {:?}): {}",
                probe.status.code(),
                stderr.trim()
            );
        }

        if let Ok(exe) = std::env::current_exe() {
            let _ = ORIGINAL_EXE.set(exe);
        }

        self_replace::self_replace(&bin_path).context("Failed to replace current executable")?;
        Ok(())
    })();

    let _ = fs::remove_dir_all(&tmp_dir);
    result
}

fn extract_tar_gz_binary(archive_bytes: &[u8], dest_dir: &Path) -> Result<PathBuf> {
    let gz = flate2::read::GzDecoder::new(Cursor::new(archive_bytes));
    let mut archive = tar::Archive::new(gz);
    let target_name = expected_binary_name();

    for entry in archive.entries().context("Failed to read tar entries")? {
        let mut entry = entry.context("Failed to read tar entry")?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().context("Invalid path in tar archive")?;
        if path.file_name().and_then(|n| n.to_str()) == Some(target_name) {
            let out_path = dest_dir.join(target_name);
            entry
                .unpack(&out_path)
                .context("Failed to extract binary from tar.gz")?;
            return Ok(out_path);
        }
    }

    bail!("Binary '{target_name}' not found in archive")
}

fn extract_zip_binary(archive_bytes: &[u8], dest_dir: &Path) -> Result<PathBuf> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(archive_bytes)).context("Failed to open zip archive")?;
    let target_name = expected_binary_name();

    for i in 0..archive.len() {
        let mut file = archive.by_index(i).context("Failed to read zip entry")?;
        if !file.is_file() {
            continue;
        }
        let name = file.name().to_string();
        if Path::new(&name).file_name().and_then(|n| n.to_str()) == Some(target_name) {
            let out_path = dest_dir.join(target_name);
            let mut out_file =
                fs::File::create(&out_path).context("Failed to create extracted binary file")?;
            std::io::copy(&mut file, &mut out_file).context("Failed to extract binary from zip")?;
            return Ok(out_path);
        }
    }

    bail!("Binary '{target_name}' not found in zip archive")
}

pub fn restart_self() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(bundle) = running_app_bundle() {
        // Relaunch through Launch Services so the new bundle is registered
        // (icon, Info.plist) and runs as a fresh instance (`-n`) while this
        // one quits.
        // Launch Services starts the app in `/` (SAME then moves to $HOME),
        // so a relative project path from a terminal launch must be made
        // absolute against our working directory first.
        let args: Vec<String> = args
            .into_iter()
            .filter(|a| !a.starts_with("-psn_"))
            .map(|a| {
                let p = Path::new(&a);
                if !a.starts_with('-') && p.is_relative() && p.exists() {
                    std::path::absolute(p)
                        .map(|abs| abs.to_string_lossy().into_owned())
                        .unwrap_or(a)
                } else {
                    a
                }
            })
            .collect();
        let mut cmd = std::process::Command::new("/usr/bin/open");
        cmd.arg("-n").arg(&bundle);
        if !args.is_empty() {
            cmd.arg("--args").args(&args);
        }
        cmd.spawn().context("Failed to relaunch SAME")?;
        return Ok(());
    }
    let exe = match ORIGINAL_EXE.get() {
        Some(path) => path.clone(),
        None => std::env::current_exe().context("Failed to locate current executable")?,
    };
    std::process::Command::new(exe)
        .args(args)
        .spawn()
        .context("Failed to relaunch SAME")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_versions() {
        assert!(is_newer_version("0.2.0", "0.1.0"));
        assert!(is_newer_version("v0.1.1", "0.1.0"));
        assert!(is_newer_version("1.0.0", "0.9.9"));
        assert!(!is_newer_version("0.1.0", "0.1.0"));
        assert!(!is_newer_version("0.0.9", "0.1.0"));
        assert!(is_newer_version("0.2.0-rc.1", "0.1.0"));
        assert!(is_newer_version("0.2.0", "0.2.0-rc.1"));
        assert!(!is_newer_version("0.2.0-rc.1", "0.2.0"));
        assert!(is_newer_version("0.2.0-rc.2", "0.2.0-rc.1"));
        assert!(is_newer_version("0.2.0-rc.10", "0.2.0-rc.2"));
    }

    #[test]
    fn sha256_hex_matches_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn finds_checksum_in_sha256sum_output() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let manifest = format!("{a}  same-linux-x86_64.tar.gz\n{b} *same-windows-x86_64.zip\n");
        assert_eq!(
            find_checksum(&manifest, "same-linux-x86_64.tar.gz"),
            Some(a.clone())
        );
        assert_eq!(
            find_checksum(&manifest, "same-windows-x86_64.zip"),
            Some(b.to_ascii_lowercase())
        );
        assert_eq!(find_checksum(&manifest, "same-macos-aarch64.tar.gz"), None);
        // A suffix of a listed name must not match.
        assert_eq!(find_checksum(&manifest, "x86_64.tar.gz"), None);
        // Malformed hashes are ignored.
        assert_eq!(
            find_checksum(
                "deadbeef  same-linux-x86_64.tar.gz",
                "same-linux-x86_64.tar.gz"
            ),
            None
        );
    }

    #[test]
    fn selects_release_asset_per_platform() {
        assert_eq!(
            asset_suffix_for("macos", "aarch64", true),
            Some("macos-aarch64.app.zip")
        );
        assert_eq!(
            asset_suffix_for("macos", "x86_64", true),
            Some("macos-x86_64.app.zip")
        );
        assert_eq!(asset_suffix_for("macos", "aarch64", false), None);
        assert_eq!(
            asset_suffix_for("linux", "x86_64", false),
            Some("linux-x86_64.tar.gz")
        );
        assert_eq!(
            asset_suffix_for("windows", "x86_64", false),
            Some("windows-x86_64.zip")
        );
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("same-updater-{tag}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        // Canonical, like the bundle path the updater works with.
        fs::canonicalize(&dir).unwrap()
    }

    fn info_plist(id: &str, version: &str) -> String {
        format!(
            "<?xml version=\"1.0\"?>\n<plist version=\"1.0\">\n<dict>\n\
             \t<key>CFBundleIdentifier</key>\n\t<string>{id}</string>\n\
             \t<key>CFBundleExecutable</key>\n\t<string>same</string>\n\
             \t<key>SAMEVersion</key>\n\t<string>{version}</string>\n</dict>\n</plist>\n"
        )
    }

    /// A zip of `SAME.app` whose executable is a shell script printing
    /// `same v{reported}`.
    #[cfg(unix)]
    fn app_zip(id: &str, version: &str, reported: &str) -> Vec<u8> {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            let opts =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            for dir in [
                "SAME.app/",
                "SAME.app/Contents/",
                "SAME.app/Contents/MacOS/",
                "SAME.app/Contents/Resources/",
            ] {
                zw.add_directory(dir, opts.unix_permissions(0o755)).unwrap();
            }
            zw.start_file("SAME.app/Contents/Info.plist", opts.unix_permissions(0o644))
                .unwrap();
            zw.write_all(info_plist(id, version).as_bytes()).unwrap();
            zw.start_file(
                "SAME.app/Contents/Resources/same.icns",
                opts.unix_permissions(0o644),
            )
            .unwrap();
            zw.write_all(b"icns").unwrap();
            zw.start_file("SAME.app/Contents/MacOS/same", opts.unix_permissions(0o755))
                .unwrap();
            zw.write_all(format!("#!/bin/sh\necho 'same v{reported}'\n").as_bytes())
                .unwrap();
            zw.finish().unwrap();
        }
        buf.into_inner()
    }

    fn installed_app(root: &Path, marker: &str) -> PathBuf {
        let app = root.join("SAME.app");
        fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        fs::write(
            app.join("Contents/Info.plist"),
            info_plist(MACOS_BUNDLE_ID, "0.1.0"),
        )
        .unwrap();
        fs::write(app.join("Contents/MacOS/same"), marker).unwrap();
        app
    }

    #[test]
    fn detects_app_bundle_from_executable_path() {
        let root = temp_dir("bundle");
        let app = installed_app(&root, "old");
        assert_eq!(
            app_bundle_of(&app.join("Contents/MacOS/same")),
            Some(app.clone())
        );
        // Not a bundle: bare binary, or a lookalike without Info.plist.
        assert_eq!(app_bundle_of(&root.join("same")), None);
        let fake = root.join("Fake.app/Contents/MacOS");
        fs::create_dir_all(&fake).unwrap();
        assert_eq!(app_bundle_of(&fake.join("same")), None);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn reads_plist_strings() {
        let plist = info_plist("rip.shark.same", "1.2.3-rc.1");
        assert_eq!(
            plist_string(&plist, "CFBundleIdentifier").as_deref(),
            Some("rip.shark.same")
        );
        assert_eq!(
            plist_string(&plist, "SAMEVersion").as_deref(),
            Some("1.2.3-rc.1")
        );
        assert_eq!(plist_string(&plist, "Missing"), None);
        // A key without a string value must not borrow the next key's value.
        let odd = "<key>A</key><true/><key>B</key><string>b</string>";
        assert_eq!(plist_string(odd, "A"), None);
    }

    #[cfg(unix)]
    #[test]
    fn installs_app_bundle_and_keeps_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_dir("install");
        let app = installed_app(&root, "old");
        install_app_bundle(&app_zip(MACOS_BUNDLE_ID, "1.2.3", "1.2.3"), &app, "1.2.3").unwrap();
        let exe = app.join("Contents/MacOS/same");
        assert!(fs::read_to_string(&exe).unwrap().contains("same v1.2.3"));
        assert_eq!(
            fs::metadata(&exe).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert!(app.join("Contents/Resources/same.icns").is_file());
        // Only SAME.app is left: no staging or backup directories.
        let names: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["SAME.app".to_string()]);
        fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn installs_from_zip_without_unix_modes() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            // No unix_permissions(): entries carry no mode bits.
            let opts = SimpleFileOptions::default();
            for (name, body) in [
                (
                    "SAME.app/Contents/Info.plist",
                    info_plist(MACOS_BUNDLE_ID, "2.0.0"),
                ),
                ("SAME.app/Contents/Resources/same.icns", "icns".to_string()),
                (
                    "SAME.app/Contents/MacOS/same",
                    "#!/bin/sh\necho 'same v2.0.0'\n".to_string(),
                ),
            ] {
                zw.start_file(name, opts).unwrap();
                zw.write_all(body.as_bytes()).unwrap();
            }
            zw.finish().unwrap();
        }
        let root = temp_dir("nomode");
        let app = installed_app(&root, "old");
        install_app_bundle(buf.get_ref(), &app, "2.0.0").unwrap();
        assert!(fs::read_to_string(app.join("Contents/MacOS/same"))
            .unwrap()
            .contains("2.0.0"));
        fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn rejected_update_leaves_installed_app_untouched() {
        let cases = [
            // Wrong bundle id.
            app_zip("com.example.other", "1.2.3", "1.2.3"),
            // Info.plist version differs from the release.
            app_zip(MACOS_BUNDLE_ID, "1.2.2", "1.2.3"),
            // Executable reports another version.
            app_zip(MACOS_BUNDLE_ID, "1.2.3", "0.0.1"),
            // Not a zip at all.
            b"garbage".to_vec(),
        ];
        for (i, zip_bytes) in cases.iter().enumerate() {
            let root = temp_dir("reject");
            let app = installed_app(&root, "old");
            assert!(
                install_app_bundle(zip_bytes, &app, "1.2.3").is_err(),
                "case {i} should fail"
            );
            assert_eq!(
                fs::read_to_string(app.join("Contents/MacOS/same")).unwrap(),
                "old",
                "case {i} changed the installed app"
            );
            let count = fs::read_dir(&root).unwrap().count();
            assert_eq!(count, 1, "case {i} left files behind");
            fs::remove_dir_all(&root).unwrap();
        }
    }

    #[test]
    fn swap_restores_previous_app_when_new_one_cannot_be_moved() {
        let root = temp_dir("swap");
        let app = installed_app(&root, "old");
        // The staged bundle does not exist, so moving it into place fails.
        let err = swap_app_bundle(&app, &root.join("missing.app")).unwrap_err();
        assert!(format!("{err:#}").contains("into place"));
        assert_eq!(
            fs::read_to_string(app.join("Contents/MacOS/same")).unwrap(),
            "old"
        );
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn refuses_zip_entries_outside_destination() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            zw.start_file("../evil", SimpleFileOptions::default())
                .unwrap();
            zw.write_all(b"x").unwrap();
            zw.finish().unwrap();
        }
        let root = temp_dir("traversal");
        let dest = root.join("dest");
        fs::create_dir_all(&dest).unwrap();
        assert!(extract_zip_tree(buf.get_ref(), &dest).is_err());
        assert!(!root.join("evil").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn reports_unwritable_folder() {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            check_bundle_writable(Path::new(
                "/private/var/folders/x/AppTranslocation/ABC/d/SAME.app"
            ))
            .unwrap_err()
            .downcast_ref::<BundleNotWritable>(),
            Some(&BundleNotWritable::Translocated)
        );
        // Root ignores directory permissions.
        if running_as_root() {
            return;
        }
        let root = temp_dir("readonly");
        let app = installed_app(&root, "old");
        fs::set_permissions(&root, fs::Permissions::from_mode(0o555)).unwrap();
        let result = check_bundle_writable(&app);
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        let err = result.unwrap_err();
        assert!(matches!(
            err.downcast_ref::<BundleNotWritable>(),
            Some(BundleNotWritable::PermissionDenied(_))
        ));
        fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    fn running_as_root() -> bool {
        std::process::Command::new("id")
            .arg("-u")
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
            .unwrap_or(false)
    }
}
