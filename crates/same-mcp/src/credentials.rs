//! OS credential store integration for MCP server authentication secrets.
//!
//! Secrets are stored in the platform keyring (macOS Keychain, Windows
//! Credential Manager, Linux Secret Service + kernel keyring) under the
//! `same-mcp` service. Never persisted in plaintext config files, SQLite,
//! logs, or exports.
//!
//! Multi-secret bundles store a tiny index manifest under the root key and
//! each individual secret value in its own sub-entry (`{key}:primary`,
//! `{key}:h:{i}`, `{key}:e:{i}`) so every entry stays well within Windows
//! Credential Manager's 2,560-byte per-credential blob limit.
//!
//! All keyring operations run on a dedicated worker thread so callers on the
//! GPUI main thread or inside a Tokio runtime never deadlock or panic.

use anyhow::{anyhow, Context, Result};
use same_core::McpSecretBundle;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const SERVICE_NAME: &str = "same-mcp";
const KEY_V2_MARKER: &str = ":v2:";
const MANIFEST_PREFIX: &str = "same-mcp-manifest-v2:";
const LEGACY_BUNDLE_V1_PREFIX: &str = "same-mcp-bundle-v1:";
/// Windows Credential Manager caps each credential blob at 2,560 bytes
/// (`CRED_MAX_CREDENTIAL_BLOB_SIZE`), measured in UTF-16LE bytes by `keyring`.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
const MAX_WINCRED_UTF16_BYTES: usize = 2560;

fn is_v2_key(key: &str) -> bool {
    key.contains(KEY_V2_MARKER)
}

fn has_reserved_prefix(value: &str) -> bool {
    value.starts_with(MANIFEST_PREFIX) || value.starts_with(LEGACY_BUNDLE_V1_PREFIX)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct BundleManifest {
    #[serde(default)]
    has_primary: bool,
    #[serde(default)]
    headers: Vec<String>,
    #[serde(default)]
    env: Vec<String>,
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn check_wincred_manifest_limit(raw: &str) -> Result<()> {
    let utf16_bytes = raw.encode_utf16().count() * 2;
    if utf16_bytes > MAX_WINCRED_UTF16_BYTES {
        return Err(anyhow!(
            "MCP credential manifest ({utf16_bytes} UTF-16 bytes) exceeds Windows Credential Manager's {MAX_WINCRED_UTF16_BYTES}-byte per-entry limit; reduce the number or length of secret header/env names"
        ));
    }
    Ok(())
}

fn build_manifest_payload(bundle: &McpSecretBundle) -> Result<(BundleManifest, String)> {
    let manifest = BundleManifest {
        has_primary: bundle.primary.as_deref().is_some_and(|s| !s.is_empty()),
        headers: bundle.headers.keys().cloned().collect(),
        env: bundle.env.keys().cloned().collect(),
    };
    let raw = format!("{MANIFEST_PREFIX}{}", serde_json::to_string(&manifest)?);
    #[cfg(target_os = "windows")]
    check_wincred_manifest_limit(&raw)?;
    Ok((manifest, raw))
}

/// Builds a fresh unique v2 credential reference key for staged secret updates.
pub fn new_credential_key(server_id: &str) -> String {
    format!("mcp-server:{server_id}{KEY_V2_MARKER}{}", Uuid::new_v4())
}

fn run_on_worker<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    std::thread::spawn(f)
        .join()
        .map_err(|_| anyhow!("OS credential store worker thread panicked"))?
}

fn set_raw_on_thread(key: &str, value: &str) -> Result<()> {
    let entry =
        keyring::Entry::new(SERVICE_NAME, key).context("Failed to initialize OS keyring entry")?;
    entry
        .set_password(value)
        .context("Failed to store MCP secret in OS credential store")?;
    Ok(())
}

fn get_raw_on_thread(key: &str) -> Result<Option<String>> {
    let entry =
        keyring::Entry::new(SERVICE_NAME, key).context("Failed to initialize OS keyring entry")?;
    match entry.get_password() {
        Ok(secret) => Ok(Some(secret)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(err).context("Failed to read MCP secret from OS credential store"),
    }
}

fn delete_raw_on_thread(key: &str) -> Result<()> {
    let entry =
        keyring::Entry::new(SERVICE_NAME, key).context("Failed to initialize OS keyring entry")?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(err) => Err(err).context("Failed to delete MCP secret from OS credential store"),
    }
}

/// Stores an [`McpSecretBundle`] in the OS credential store under `key`,
/// placing each secret value in its own keyring entry so Windows Credential
/// Manager's per-entry size limit is respected.
pub fn store_secret_bundle(key: &str, bundle: &McpSecretBundle) -> Result<()> {
    let key = key.to_string();
    let bundle = bundle.clone();
    run_on_worker(move || {
        // Fast path: single primary secret only -> store directly without JSON
        // overhead so single tokens near the OS limit always fit, UNLESS the
        // token collides with our manifest or legacy v1 bundle prefix.
        if bundle.headers.is_empty() && bundle.env.is_empty() {
            match bundle.primary.as_deref().filter(|s| !s.is_empty()) {
                Some(primary) if !has_reserved_prefix(primary) => {
                    return set_raw_on_thread(&key, primary);
                }
                None => return Ok(()),
                Some(_) => {
                    // Fall through to v2 split-entry format so the primary
                    // token is stored unambiguously in `{key}:p`.
                }
            }
        }

        // Split-entry bundles require a v2 key so load_secret_bundle and
        // delete_secret can unambiguously recognize the manifest format.
        if !is_v2_key(&key) {
            return Err(anyhow!(
                "MCP split-entry secret bundle requires a v2 credential key from new_credential_key()"
            ));
        }

        // Pre-build and validate the manifest size BEFORE staging any entries
        // so oversized manifests fail fast without touching the OS keyring.
        let (manifest, manifest_raw) = build_manifest_payload(&bundle)?;

        // Write the root manifest FIRST so if the process is interrupted
        // mid-stage (or rollback fails), `delete_secret(&key)` can locate and
        // remove every child entry listed in the manifest on retry.
        set_raw_on_thread(&key, &manifest_raw)?;
        let mut attempted_subkeys: Vec<String> = Vec::new();

        let write_result: Result<()> = (|| {
            if manifest.has_primary {
                if let Some(primary) = bundle.primary.as_deref().filter(|s| !s.is_empty()) {
                    let sub = format!("{key}:p");
                    attempted_subkeys.push(sub.clone());
                    set_raw_on_thread(&sub, primary)?;
                }
            }
            for (idx, name) in manifest.headers.iter().enumerate() {
                if let Some(val) = bundle.headers.get(name) {
                    let sub = format!("{key}:h:{idx}");
                    attempted_subkeys.push(sub.clone());
                    set_raw_on_thread(&sub, val)?;
                }
            }
            for (idx, name) in manifest.env.iter().enumerate() {
                if let Some(val) = bundle.env.get(name) {
                    let sub = format!("{key}:e:{idx}");
                    attempted_subkeys.push(sub.clone());
                    set_raw_on_thread(&sub, val)?;
                }
            }
            Ok(())
        })();

        if let Err(err) = write_result {
            let mut all_children_deleted = true;
            for sub in &attempted_subkeys {
                if delete_raw_on_thread(sub).is_err() {
                    all_children_deleted = false;
                }
            }
            // Only remove the root manifest if all attempted child entries were
            // deleted; otherwise preserve it so pending cleanup can retry.
            if all_children_deleted {
                let _ = delete_raw_on_thread(&key);
            }
            return Err(err);
        }
        Ok(())
    })
}

/// Loads an [`McpSecretBundle`] from the OS credential store (supporting
/// v2 split-entry manifests, legacy v1 inline bundles, and legacy plain strings).
pub fn load_secret_bundle(key: &str) -> Result<Option<McpSecretBundle>> {
    let key = key.to_string();
    run_on_worker(move || {
        let Some(raw) = get_raw_on_thread(&key)? else {
            return Ok(None);
        };
        if is_v2_key(&key) {
            if let Some(json_str) = raw.strip_prefix(MANIFEST_PREFIX) {
                let manifest: BundleManifest = serde_json::from_str(json_str)
                    .context("Failed to parse MCP credential manifest")?;
                let mut bundle = McpSecretBundle::default();
                if manifest.has_primary {
                    let sub = format!("{key}:p");
                    let val = get_raw_on_thread(&sub)?.ok_or_else(|| {
                        anyhow!(
                            "MCP primary credential entry '{sub}' is missing from OS credential store"
                        )
                    })?;
                    bundle.primary = Some(val);
                }
                for (idx, name) in manifest.headers.iter().enumerate() {
                    let sub = format!("{key}:h:{idx}");
                    let val = get_raw_on_thread(&sub)?.ok_or_else(|| {
                        anyhow!("MCP header credential entry '{sub}' (for '{name}') is missing from OS credential store")
                    })?;
                    bundle.headers.insert(name.clone(), val);
                }
                for (idx, name) in manifest.env.iter().enumerate() {
                    let sub = format!("{key}:e:{idx}");
                    let val = get_raw_on_thread(&sub)?.ok_or_else(|| {
                        anyhow!("MCP env credential entry '{sub}' (for '{name}') is missing from OS credential store")
                    })?;
                    bundle.env.insert(name.clone(), val);
                }
                return Ok(Some(bundle));
            }
        }
        Ok(Some(McpSecretBundle::decode(&raw)))
    })
}

/// Removes a secret or split-entry secret bundle from the OS credential store.
///
/// For split-entry bundles, every child entry listed in the manifest is deleted
/// first and any error is propagated while preserving the root manifest so
/// cleanup can be retried without orphaning secrets.
pub fn delete_secret(key: &str) -> Result<()> {
    let key = key.to_string();
    run_on_worker(move || {
        let Some(raw) = get_raw_on_thread(&key)? else {
            return Ok(());
        };
        if is_v2_key(&key) {
            if let Some(json_str) = raw.strip_prefix(MANIFEST_PREFIX) {
                let manifest: BundleManifest = serde_json::from_str(json_str)
                    .context("Failed to parse MCP credential manifest during cleanup")?;
                if manifest.has_primary {
                    delete_raw_on_thread(&format!("{key}:p"))?;
                }
                for idx in 0..manifest.headers.len() {
                    delete_raw_on_thread(&format!("{key}:h:{idx}"))?;
                }
                for idx in 0..manifest.env.len() {
                    delete_raw_on_thread(&format!("{key}:e:{idx}"))?;
                }
            }
        }
        delete_raw_on_thread(&key)
    })
}

/// Redacts a secret value for safe display in logs or UI.
pub fn redact_secret(value: &str) -> String {
    if value.is_empty() {
        String::new()
    } else {
        "••••••••".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_reserved_prefixes_and_v2_keys() {
        assert!(has_reserved_prefix("same-mcp-manifest-v2:{}"));
        assert!(has_reserved_prefix("same-mcp-bundle-v1:{}"));
        assert!(!has_reserved_prefix("ghp_regular_token_123"));

        assert!(is_v2_key(&new_credential_key("srv-1")));
        assert!(!is_v2_key("mcp-server:srv-1:legacy-uuid"));
    }

    #[test]
    fn wincred_limit_rejects_oversized_manifests() {
        let mut bundle = McpSecretBundle::default();
        for i in 0..100 {
            bundle
                .headers
                .insert(format!("X-Very-Long-Header-Name-{i:03}"), "v".into());
        }
        let err = match build_manifest_payload(&bundle) {
            Err(err) => err,
            Ok((_, raw)) => check_wincred_manifest_limit(&raw).unwrap_err(),
        };
        assert!(err.to_string().contains("2560"));
    }
}
