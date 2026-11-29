//! OS credential store integration for MCP server authentication secrets.
//!
//! Secrets are stored in the platform keyring (macOS Keychain, Windows
//! Credential Manager, Linux Secret Service + kernel keyring) under the
//! `same-mcp` service. Never persisted in plaintext config files, SQLite,
//! logs, or exports.
//!
//! All keyring operations run on a dedicated worker thread so callers on the
//! GPUI main thread or inside a Tokio runtime never deadlock or panic.

use anyhow::{anyhow, Context, Result};
use same_core::McpSecretBundle;
use uuid::Uuid;

const SERVICE_NAME: &str = "same-mcp";

/// Builds a fresh unique credential reference key for staged secret updates.
pub fn new_credential_key(server_id: &str) -> String {
    format!("mcp-server:{server_id}:{}", Uuid::new_v4())
}

fn run_on_worker<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    std::thread::spawn(f)
        .join()
        .map_err(|_| anyhow!("OS credential store worker thread panicked"))?
}

/// Stores a secret in the OS credential store under `key`.
pub fn store_secret(key: &str, secret: &str) -> Result<()> {
    let key = key.to_string();
    let secret = secret.to_string();
    run_on_worker(move || {
        let entry = keyring::Entry::new(SERVICE_NAME, &key)
            .context("Failed to initialize OS keyring entry")?;
        entry
            .set_password(&secret)
            .context("Failed to store MCP secret in OS credential store")?;
        Ok(())
    })
}

/// Loads a secret from the OS credential store, returning `Ok(None)` if no
/// entry exists.
pub fn load_secret(key: &str) -> Result<Option<String>> {
    let key = key.to_string();
    run_on_worker(move || {
        let entry = keyring::Entry::new(SERVICE_NAME, &key)
            .context("Failed to initialize OS keyring entry")?;
        match entry.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(err).context("Failed to read MCP secret from OS credential store"),
        }
    })
}

/// Stores an [`McpSecretBundle`] in the OS credential store under `key`.
pub fn store_secret_bundle(key: &str, bundle: &McpSecretBundle) -> Result<()> {
    let encoded = bundle.encode()?;
    store_secret(key, &encoded)
}

/// Loads an [`McpSecretBundle`] from the OS credential store (backward-compatible
/// with legacy plain-string secrets).
pub fn load_secret_bundle(key: &str) -> Result<Option<McpSecretBundle>> {
    Ok(load_secret(key)?.map(|raw| McpSecretBundle::decode(&raw)))
}

/// Removes a secret from the OS credential store (no-op if absent).
pub fn delete_secret(key: &str) -> Result<()> {
    let key = key.to_string();
    run_on_worker(move || {
        let entry = keyring::Entry::new(SERVICE_NAME, &key)
            .context("Failed to initialize OS keyring entry")?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(err).context("Failed to delete MCP secret from OS credential store"),
        }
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
