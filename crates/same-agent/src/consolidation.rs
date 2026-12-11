//! Isolated, read-only / tool-restricted Memory Consolidation runner for Phase 2.
//!
//! Supports both session-level knowledge extraction (incremental via cursor,
//! honoring Fresh handoff cutoffs) and project-wide memory deduplication /
//! contradiction checks using any configured provider and optional model override.

use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use same_acp::exec::{build_command, ExecTarget};
use same_acp::{AcpClient, AcpEvent, SessionUpdate};
use same_core::{
    apply_consolidation_plan, apply_consolidation_plan_as, build_project_consolidation_prompt,
    build_session_consolidation_prompt, parse_consolidation_output, ConsolidationApplyReport,
    ConsolidationRunRecord, ContextManager, Language, MemoryItem, MemoryScope, MemorySourceKind,
    ProviderConfig, ProviderKind, Storage,
};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

const CONSOLIDATION_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone)]
pub struct ConsolidationOutcome {
    pub project_id: String,
    pub session_id: Option<String>,
    pub group_id: Option<String>,
    pub provider_id: String,
    pub model: Option<String>,
    pub proposals_created: usize,
    pub skipped_duplicates: usize,
    pub skipped_conflicts: usize,
    pub summary: String,
    pub nothing_to_process: bool,
}

/// Extracts durable Project Memory proposals from unsynced messages in `session_id`.
/// All created proposals are saved as `Pending` / `Proposed` for explicit user review.
pub async fn consolidate_session(
    storage: Arc<Storage>,
    provider: &ProviderConfig,
    model_override: Option<&str>,
    target: &ExecTarget,
    project_id: &str,
    session_id: &str,
    language: Language,
) -> Result<ConsolidationOutcome> {
    let model = resolve_model_override(provider, model_override);
    let pid = project_id.to_string();
    let sid = session_id.to_string();

    let (unsynced_messages, existing_memories) = {
        let storage = storage.clone();
        let pid = pid.clone();
        let sid = sid.clone();
        tokio::task::spawn_blocking(move || -> Result<_> {
            let session = storage
                .get_session(&sid)?
                .ok_or_else(|| anyhow!("Session '{sid}' not found"))?;
            if session.project_id != pid {
                bail!("Session '{sid}' does not belong to project '{pid}'");
            }
            let all_msgs = storage.list_messages(&sid)?;
            // 1. Honor the session's persisted Fresh history cutoff first so pre-Fresh
            //    messages are NEVER disclosed during consolidation.
            let post_fresh_slice: &[same_core::Message] =
                match session.handoff_cutoff_message_id.as_deref() {
                    Some(cutoff_id) => match all_msgs.iter().position(|m| m.id == cutoff_id) {
                        Some(pos) => &all_msgs[pos + 1..],
                        None => &all_msgs,
                    },
                    None => &all_msgs,
                };
            // 2. Apply incremental consolidation cursor only if it falls after the Fresh cutoff.
            let cursor = storage.get_last_session_consolidation_cursor(&pid, &sid)?;
            let slice = match cursor.as_deref() {
                Some(cid) => match post_fresh_slice.iter().position(|m| m.id == cid) {
                    Some(pos) => post_fresh_slice[pos + 1..].to_vec(),
                    None => post_fresh_slice.to_vec(),
                },
                None => post_fresh_slice.to_vec(),
            };
            let existing =
                storage.list_memories_for_injection(MemoryScope::Project, Some(&pid), 100)?;
            Ok((slice, existing))
        })
        .await??
    };

    let Some((prompt, included_last_message_id)) =
        build_session_consolidation_prompt(&unsynced_messages, &existing_memories, language)
    else {
        return Ok(ConsolidationOutcome {
            project_id: pid,
            session_id: Some(sid),
            group_id: None,
            provider_id: provider.id.clone(),
            model,
            proposals_created: 0,
            skipped_duplicates: 0,
            skipped_conflicts: 0,
            summary: String::new(),
            nothing_to_process: true,
        });
    };
    let last_message_id = Some(included_last_message_id);

    let raw_res = run_isolated_oneshot(provider, model.as_deref(), target, &prompt).await;
    let raw = match raw_res {
        Ok(text) => text,
        Err(err) => {
            let err_str = ContextManager::sanitize_text(&format!("{err:#}"));
            record_run_blocking(
                storage,
                ConsolidationRunRecord {
                    id: Uuid::new_v4().to_string(),
                    project_id: pid,
                    session_id: Some(sid),
                    provider_id: provider.id.clone(),
                    model,
                    last_message_id: None,
                    proposals_created: 0,
                    summary: String::new(),
                    status: "error".to_string(),
                    error: Some(err_str),
                    created_at: Utc::now(),
                },
            )
            .await;
            return Err(err);
        }
    };

    let plan = match parse_consolidation_output(&raw) {
        Ok(p) => p,
        Err(err) => {
            let err_str = ContextManager::sanitize_text(&format!("{err:#}"));
            record_run_blocking(
                storage,
                ConsolidationRunRecord {
                    id: Uuid::new_v4().to_string(),
                    project_id: pid,
                    session_id: Some(sid),
                    provider_id: provider.id.clone(),
                    model,
                    last_message_id: None,
                    proposals_created: 0,
                    summary: String::new(),
                    status: "error".to_string(),
                    error: Some(err_str),
                    created_at: Utc::now(),
                },
            )
            .await;
            return Err(err);
        }
    };

    let report = apply_and_record(
        storage,
        pid.clone(),
        Some(sid.clone()),
        provider.id.clone(),
        model.clone(),
        last_message_id,
        plan,
    )
    .await?;

    Ok(ConsolidationOutcome {
        project_id: pid,
        session_id: Some(sid),
        group_id: None,
        provider_id: provider.id.clone(),
        model,
        proposals_created: report.created_ids.len(),
        skipped_duplicates: report.skipped_duplicates,
        skipped_conflicts: report.skipped_conflicts,
        summary: report.summary,
        nothing_to_process: false,
    })
}

/// Reviews existing active Project Memories to detect duplicates, contradictions,
/// or consolidation opportunities and queues pending proposals for user review.
pub async fn consolidate_project_memories(
    storage: Arc<Storage>,
    provider: &ProviderConfig,
    model_override: Option<&str>,
    target: &ExecTarget,
    project_id: &str,
    language: Language,
) -> Result<ConsolidationOutcome> {
    let model = resolve_model_override(provider, model_override);
    let pid = project_id.to_string();

    let existing_memories = {
        let storage = storage.clone();
        let pid = pid.clone();
        tokio::task::spawn_blocking(move || {
            storage.list_memories_for_injection(MemoryScope::Project, Some(&pid), 100)
        })
        .await??
    };

    let Some(prompt) = build_project_consolidation_prompt(&existing_memories, language) else {
        return Ok(ConsolidationOutcome {
            project_id: pid,
            session_id: None,
            group_id: None,
            provider_id: provider.id.clone(),
            model,
            proposals_created: 0,
            skipped_duplicates: 0,
            skipped_conflicts: 0,
            summary: String::new(),
            nothing_to_process: true,
        });
    };

    let raw_res = run_isolated_oneshot(provider, model.as_deref(), target, &prompt).await;
    let raw = match raw_res {
        Ok(text) => text,
        Err(err) => {
            let err_str = ContextManager::sanitize_text(&format!("{err:#}"));
            record_run_blocking(
                storage,
                ConsolidationRunRecord {
                    id: Uuid::new_v4().to_string(),
                    project_id: pid,
                    session_id: None,
                    provider_id: provider.id.clone(),
                    model,
                    last_message_id: None,
                    proposals_created: 0,
                    summary: String::new(),
                    status: "error".to_string(),
                    error: Some(err_str),
                    created_at: Utc::now(),
                },
            )
            .await;
            return Err(err);
        }
    };

    let plan = match parse_consolidation_output(&raw) {
        Ok(p) => p,
        Err(err) => {
            let err_str = ContextManager::sanitize_text(&format!("{err:#}"));
            record_run_blocking(
                storage,
                ConsolidationRunRecord {
                    id: Uuid::new_v4().to_string(),
                    project_id: pid,
                    session_id: None,
                    provider_id: provider.id.clone(),
                    model,
                    last_message_id: None,
                    proposals_created: 0,
                    summary: String::new(),
                    status: "error".to_string(),
                    error: Some(err_str),
                    created_at: Utc::now(),
                },
            )
            .await;
            return Err(err);
        }
    };

    let report = apply_and_record(
        storage,
        pid.clone(),
        None,
        provider.id.clone(),
        model.clone(),
        None,
        plan,
    )
    .await?;

    Ok(ConsolidationOutcome {
        project_id: pid,
        session_id: None,
        group_id: None,
        provider_id: provider.id.clone(),
        model,
        proposals_created: report.created_ids.len(),
        skipped_duplicates: report.skipped_duplicates,
        skipped_conflicts: report.skipped_conflicts,
        summary: report.summary,
        nothing_to_process: false,
    })
}

/// Source and scope for consolidation of an extension-owned session group.
pub struct GroupConsolidation<'a> {
    pub project_id: &'a str,
    pub group_id: &'a str,
    pub source_kind: MemorySourceKind,
    pub origin: String,
}

/// Runs extension-provided input through the isolated consolidation worker.
/// Proposals go through the standard pending-memory review flow.
pub async fn consolidate_group(
    storage: Arc<Storage>,
    provider: &ProviderConfig,
    model_override: Option<&str>,
    target: &ExecTarget,
    group: GroupConsolidation<'_>,
    build_prompt: impl FnOnce(&Storage, &[MemoryItem]) -> Result<Option<String>> + Send + 'static,
    validate_scope: impl FnOnce(&Storage) -> Result<()> + Send + 'static,
) -> Result<ConsolidationOutcome> {
    let model = resolve_model_override(provider, model_override);
    let pid = group.project_id.to_string();
    let gid = group.group_id.to_string();
    let origin = group.origin;
    let prompt = {
        let storage = storage.clone();
        let pid = pid.clone();
        tokio::task::spawn_blocking(move || -> Result<_> {
            let existing =
                storage.list_memories_for_injection(MemoryScope::Project, Some(&pid), 100)?;
            build_prompt(&storage, &existing)
        })
        .await??
    };

    let Some(prompt) = prompt else {
        return Ok(ConsolidationOutcome {
            project_id: pid,
            session_id: None,
            group_id: Some(gid),
            provider_id: provider.id.clone(),
            model,
            proposals_created: 0,
            skipped_duplicates: 0,
            skipped_conflicts: 0,
            summary: String::new(),
            nothing_to_process: true,
        });
    };

    let raw_res = run_isolated_oneshot(provider, model.as_deref(), target, &prompt).await;
    let raw = match raw_res {
        Ok(text) => text,
        Err(err) => {
            let err_str = ContextManager::sanitize_text(&format!("{err:#}"));
            record_run_blocking(
                storage,
                ConsolidationRunRecord {
                    id: Uuid::new_v4().to_string(),
                    project_id: pid,
                    session_id: None,
                    provider_id: provider.id.clone(),
                    model,
                    last_message_id: None,
                    proposals_created: 0,
                    summary: origin,
                    status: "error".to_string(),
                    error: Some(err_str),
                    created_at: Utc::now(),
                },
            )
            .await;
            return Err(err);
        }
    };

    let plan = match parse_consolidation_output(&raw) {
        Ok(p) => p,
        Err(err) => {
            let err_str = ContextManager::sanitize_text(&format!("{err:#}"));
            record_run_blocking(
                storage,
                ConsolidationRunRecord {
                    id: Uuid::new_v4().to_string(),
                    project_id: pid,
                    session_id: None,
                    provider_id: provider.id.clone(),
                    model,
                    last_message_id: None,
                    proposals_created: 0,
                    summary: origin,
                    status: "error".to_string(),
                    error: Some(err_str),
                    created_at: Utc::now(),
                },
            )
            .await;
            return Err(err);
        }
    };

    let report = {
        let project_id = pid.clone();
        let provider_id = provider.id.clone();
        let model = model.clone();
        tokio::task::spawn_blocking(move || {
            validate_scope(&storage)?;
            let report = apply_consolidation_plan_as(
                &storage,
                &project_id,
                group.source_kind,
                &origin,
                &plan,
            )?;
            let summary = if report.summary.trim().is_empty() {
                origin
            } else {
                report.summary.clone()
            };
            storage.insert_consolidation_run(&ConsolidationRunRecord {
                id: Uuid::new_v4().to_string(),
                project_id,
                session_id: None,
                provider_id,
                model,
                last_message_id: None,
                proposals_created: report.created_ids.len(),
                summary,
                status: "ok".to_string(),
                error: None,
                created_at: Utc::now(),
            })?;
            Ok::<_, anyhow::Error>(report)
        })
        .await??
    };

    Ok(ConsolidationOutcome {
        project_id: pid,
        session_id: None,
        group_id: Some(gid),
        provider_id: provider.id.clone(),
        model,
        proposals_created: report.created_ids.len(),
        skipped_duplicates: report.skipped_duplicates,
        skipped_conflicts: report.skipped_conflicts,
        summary: report.summary,
        nothing_to_process: false,
    })
}

async fn apply_and_record(
    storage: Arc<Storage>,
    project_id: String,
    session_id: Option<String>,
    provider_id: String,
    model: Option<String>,
    last_message_id: Option<String>,
    plan: same_core::ConsolidationPlan,
) -> Result<ConsolidationApplyReport> {
    tokio::task::spawn_blocking(move || {
        let report = apply_consolidation_plan(&storage, &project_id, session_id.as_deref(), &plan)?;
        let run = ConsolidationRunRecord {
            id: Uuid::new_v4().to_string(),
            project_id,
            session_id,
            provider_id,
            model,
            last_message_id,
            proposals_created: report.created_ids.len(),
            summary: report.summary.clone(),
            status: "ok".to_string(),
            error: None,
            created_at: Utc::now(),
        };
        storage.insert_consolidation_run(&run)?;
        Ok(report)
    })
    .await?
}

async fn record_run_blocking(storage: Arc<Storage>, run: ConsolidationRunRecord) {
    let _ = tokio::task::spawn_blocking(move || {
        let _ = storage.insert_consolidation_run(&run);
    })
    .await;
}

pub fn resolve_model_override(
    provider: &ProviderConfig,
    model_override: Option<&str>,
) -> Option<String> {
    model_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            provider
                .default_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        })
}

struct IsolatedTempDir(PathBuf);

impl IsolatedTempDir {
    fn create() -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("same-mem-cons-{}", Uuid::new_v4()));
        // Atomic mkdir (fails if directory already exists).
        std::fs::create_dir(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for IsolatedTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub async fn run_isolated_oneshot(
    provider: &ProviderConfig,
    model: Option<&str>,
    target: &ExecTarget,
    prompt: &str,
) -> Result<String> {
    if !crate::AgentManager::provider_capabilities(provider).supports_read_only {
        bail!(
            "Provider '{}' cannot enforce tool restrictions for memory consolidation",
            provider.name
        );
    }
    let isolated_dir = IsolatedTempDir::create()?;
    match provider.kind {
        ProviderKind::ClaudeCli => tokio::time::timeout(
            CONSOLIDATION_TIMEOUT,
            run_claude_oneshot(provider, model, target, isolated_dir.path(), prompt),
        )
        .await
        .map_err(|_| {
            anyhow!(
                "Memory consolidation timed out after {}s",
                CONSOLIDATION_TIMEOUT.as_secs()
            )
        })?,
        ProviderKind::CodexCli => tokio::time::timeout(
            CONSOLIDATION_TIMEOUT,
            run_codex_oneshot(provider, model, target, isolated_dir.path(), prompt),
        )
        .await
        .map_err(|_| {
            anyhow!(
                "Memory consolidation timed out after {}s",
                CONSOLIDATION_TIMEOUT.as_secs()
            )
        })?,
        // ACP manages its own internal timeout so `client.shutdown().await` always
        // terminates the child process and releases its reader tasks on timeout.
        ProviderKind::Acp => {
            run_acp_oneshot(provider, model, target, isolated_dir.path(), prompt).await
        }
    }
}

async fn run_claude_oneshot(
    provider: &ProviderConfig,
    model: Option<&str>,
    target: &ExecTarget,
    cwd: &Path,
    prompt: &str,
) -> Result<String> {
    let mut args = provider.args.clone();
    args.extend([
        "-p".to_string(),
        "--output-format".to_string(),
        "text".to_string(),
        "--permission-mode".to_string(),
        "plan".to_string(),
        "--tools".to_string(),
        String::new(),
        "--mcp-config".to_string(),
        r#"{"mcpServers":{}}"#.to_string(),
        "--strict-mcp-config".to_string(),
    ]);
    if let Some(m) = model {
        args.push("--model".to_string());
        args.push(m.to_string());
    }
    let mut cmd = build_command(target, &provider.command, &args, cwd, &provider.env).await;
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .with_context(|| format!("Failed to start '{}'", provider.command))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(prompt.as_bytes()).await?;
        let _ = stdin.shutdown().await;
    }
    let out = child.wait_with_output().await?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        bail!(
            "Claude CLI consolidation failed ({}): {}",
            out.status.code().unwrap_or(-1),
            if stderr.is_empty() { &stdout } else { &stderr }
        );
    }
    Ok(stdout)
}

async fn run_codex_oneshot(
    provider: &ProviderConfig,
    model: Option<&str>,
    target: &ExecTarget,
    cwd: &Path,
    prompt: &str,
) -> Result<String> {
    // Fail closed: disable every effective Codex MCP server before sending untrusted
    // transcripts/memories to Codex so consolidation cannot invoke external MCP tools.
    let lockdown = crate::mcp::McpDeliveryPlan::read_only_lockdown(provider, cwd, target).await?;
    let mut args = provider.args.clone();
    args.extend([
        "exec".to_string(),
        "--sandbox".to_string(),
        "read-only".to_string(),
        "--skip-git-repo-check".to_string(),
        "-c".to_string(),
        "features.shell_tool=false".to_string(),
    ]);
    args.extend(lockdown.codex_args);
    if let Some(m) = model {
        args.push("-m".to_string());
        args.push(m.to_string());
    }
    args.push("-".to_string());

    let mut cmd = build_command(target, &provider.command, &args, cwd, &provider.env).await;
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .with_context(|| format!("Failed to start '{}'", provider.command))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(prompt.as_bytes()).await?;
        let _ = stdin.shutdown().await;
    }
    let out = child.wait_with_output().await?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        bail!(
            "Codex CLI consolidation failed ({}): {}",
            out.status.code().unwrap_or(-1),
            if stderr.is_empty() { &stdout } else { &stderr }
        );
    }
    Ok(stdout)
}

async fn run_acp_oneshot(
    provider: &ProviderConfig,
    model: Option<&str>,
    target: &ExecTarget,
    cwd: &Path,
    prompt: &str,
) -> Result<String> {
    let deadline = tokio::time::Instant::now() + CONSOLIDATION_TIMEOUT;
    let (client, mut rx) = AcpClient::spawn_no_tools_with_timeout(
        crate::acp_profile::client_config(provider, cwd, target, false),
        CONSOLIDATION_TIMEOUT,
    )
    .await?;

    let session = match tokio::time::timeout_at(deadline, client.new_session(cwd)).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            client.shutdown().await;
            return Err(e);
        }
        Err(_) => {
            client.shutdown().await;
            bail!(
                "Memory consolidation timed out after {}s",
                CONSOLIDATION_TIMEOUT.as_secs()
            );
        }
    };

    if let Some(m) = model {
        let set_res = tokio::time::timeout_at(
            deadline,
            client.set_model(&session.session_id, session.model_state.as_ref(), m),
        )
        .await;
        match set_res {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                client.shutdown().await;
                return Err(e).with_context(|| format!("Failed to select ACP model '{m}'"));
            }
            Err(_) => {
                client.shutdown().await;
                bail!(
                    "Memory consolidation timed out after {}s while selecting model '{m}'",
                    CONSOLIDATION_TIMEOUT.as_secs()
                );
            }
        }
    }

    let mut collector = tokio::spawn(async move {
        let mut buf = String::new();
        while let Some(ev) = rx.recv().await {
            if let AcpEvent::SessionUpdate {
                update: SessionUpdate::AgentMessageChunk { text },
                ..
            } = ev
            {
                buf.push_str(&text);
            }
        }
        buf
    });

    let prompt_res =
        tokio::time::timeout_at(deadline, client.prompt(&session.session_id, prompt)).await;
    client.shutdown().await;
    match prompt_res {
        Ok(Ok(_)) => {
            // Bound post-shutdown output drain so a grandchild holding stdout open
            // can never hang the UI indefinitely.
            let text = match tokio::time::timeout(Duration::from_secs(2), &mut collector).await {
                Ok(Ok(buf)) => buf,
                _ => {
                    collector.abort();
                    bail!("Timed out draining ACP consolidation output after shutdown");
                }
            };
            Ok(text.trim().to_string())
        }
        Ok(Err(e)) => {
            collector.abort();
            Err(e)
        }
        Err(_) => {
            collector.abort();
            bail!(
                "Memory consolidation timed out after {}s",
                CONSOLIDATION_TIMEOUT.as_secs()
            );
        }
    }
}
