//! Executes safe, predefined provider CLI update commands and captures logs.

use crate::provider_updates::spec::UpdateCommandSpec;
use anyhow::{anyhow, Context, Result};
use same_acp::exec::{build_command, ExecTarget};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

const UPDATE_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone)]
pub struct ProviderUpdateExecution {
    pub command: String,
    pub success: bool,
    pub exit_code: Option<i32>,
    pub log: String,
    pub error: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct ProviderUpdater;

impl ProviderUpdater {
    pub fn new() -> Self {
        Self
    }

    /// Runs a predefined update command inside `target` without privilege
    /// escalation, capturing stdout and stderr for the UI log viewer.
    pub async fn run_update(
        &self,
        spec: &UpdateCommandSpec,
        target: &ExecTarget,
        cwd: &Path,
        env: &BTreeMap<String, String>,
    ) -> Result<ProviderUpdateExecution> {
        let mut cmd = build_command(target, &spec.program, &spec.args, cwd, env).await;
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let output = tokio::time::timeout(UPDATE_TIMEOUT, cmd.output())
            .await
            .map_err(|_| {
                anyhow!(
                    "Update command timed out after {}s",
                    UPDATE_TIMEOUT.as_secs()
                )
            })?
            .with_context(|| format!("Failed to execute update command '{}'", spec.display))?;

        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let mut log = format!("$ {}\n", spec.display);
        if !stdout.is_empty() {
            log.push_str(&stdout);
            log.push('\n');
        }
        if !stderr.is_empty() {
            if !stdout.is_empty() {
                log.push_str("\n--- stderr ---\n");
            }
            log.push_str(&stderr);
            log.push('\n');
        }

        let success = output.status.success();
        let exit_code = output.status.code();
        let error = if success {
            None
        } else {
            let summary = if !stderr.is_empty() {
                stderr.lines().last().unwrap_or(&stderr).trim().to_string()
            } else if !stdout.is_empty() {
                stdout.lines().last().unwrap_or(&stdout).trim().to_string()
            } else {
                format!("Exited with status {:?}", exit_code)
            };
            Some(summary)
        };

        Ok(ProviderUpdateExecution {
            command: spec.display.clone(),
            success,
            exit_code,
            log,
            error,
        })
    }
}
