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
    apply_consolidation_plan, apply_quest_consolidation_plan, build_project_consolidation_prompt,
    build_quest_consolidation_prompt, build_session_consolidation_prompt,
    parse_consolidation_output, ConsolidationApplyReport, ConsolidationRunRecord, ContextManager,
    Language, MemoryScope, ProviderConfig, ProviderKind, Storage,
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
    pub quest_id: Option<String>,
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
            quest_id: None,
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
        quest_id: None,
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
            quest_id: None,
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
        quest_id: None,
        provider_id: provider.id.clone(),
        model,
        proposals_created: report.created_ids.len(),
        skipped_duplicates: report.skipped_duplicates,
        skipped_conflicts: report.skipped_conflicts,
        summary: report.summary,
        nothing_to_process: false,
    })
}

/// Extracts durable Project Memory proposals (`MemorySourceKind::QuestExtracted`) from a
/// completed Quest's structured completion report, decisions, lessons learned, artifacts,
/// and completed task results.
///
/// Always persists proposals as **Pending / Proposed** for explicit user approval — never
/// auto-activates Project Memory. Uses the same isolated, tool-free, read-only runner as
/// session/project consolidation.
pub async fn consolidate_quest(
    storage: Arc<Storage>,
    provider: &ProviderConfig,
    model_override: Option<&str>,
    target: &ExecTarget,
    project_id: &str,
    quest_id: &str,
    language: Language,
) -> Result<ConsolidationOutcome> {
    let model = resolve_model_override(provider, model_override);
    let pid = project_id.to_string();
    let qid = quest_id.to_string();

    let (quest_input, existing_memories) = {
        let storage = storage.clone();
        let pid = pid.clone();
        let qid = qid.clone();
        tokio::task::spawn_blocking(move || -> Result<_> {
            let input = storage.load_quest_consolidation_input(&qid, &pid)?;
            let existing =
                storage.list_memories_for_injection(MemoryScope::Project, Some(&pid), 100)?;
            Ok((input, existing))
        })
        .await??
    };

    let Some(prompt) = build_quest_consolidation_prompt(&quest_input, &existing_memories, language)
    else {
        return Ok(ConsolidationOutcome {
            project_id: pid,
            session_id: None,
            quest_id: Some(qid),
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
                    summary: format!("quest:{qid}"),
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
                    summary: format!("quest:{qid}"),
                    status: "error".to_string(),
                    error: Some(err_str),
                    created_at: Utc::now(),
                },
            )
            .await;
            return Err(err);
        }
    };

    let report = apply_and_record_quest(
        storage,
        pid.clone(),
        qid.clone(),
        provider.id.clone(),
        model.clone(),
        plan,
    )
    .await?;

    Ok(ConsolidationOutcome {
        project_id: pid,
        session_id: None,
        quest_id: Some(qid),
        provider_id: provider.id.clone(),
        model,
        proposals_created: report.created_ids.len(),
        skipped_duplicates: report.skipped_duplicates,
        skipped_conflicts: report.skipped_conflicts,
        summary: report.summary,
        nothing_to_process: false,
    })
}

async fn apply_and_record_quest(
    storage: Arc<Storage>,
    project_id: String,
    quest_id: String,
    provider_id: String,
    model: Option<String>,
    plan: same_core::ConsolidationPlan,
) -> Result<ConsolidationApplyReport> {
    tokio::task::spawn_blocking(move || {
        let report = apply_quest_consolidation_plan(&storage, &project_id, &quest_id, &plan)?;
        let summary = if report.summary.trim().is_empty() {
            format!("quest:{quest_id}")
        } else {
            report.summary.clone()
        };
        let run = ConsolidationRunRecord {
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
        };
        storage.insert_consolidation_run(&run)?;
        Ok(report)
    })
    .await?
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

fn resolve_model_override(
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

async fn run_isolated_oneshot(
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaderPermissionTriageDecision {
    /// Routine operation safely within the approved Quest goal, plan, and member constraints.
    Approve,
    /// Requires genuine human judgment (destructive/external side-effects, scope/goal change,
    /// or ambiguous product decision).
    Escalate,
    /// Explicitly violates Quest or member constraints.
    Deny,
}

#[derive(Debug, Clone)]
pub struct LeaderPermissionTriageInput {
    pub quest_title: String,
    pub quest_goal: String,
    pub quest_constraints: Vec<String>,
    pub member_name: String,
    pub member_role: String,
    pub member_constraints: Vec<String>,
    pub task_title: Option<String>,
    pub request_title: String,
    pub request_description: String,
    pub language: Language,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaderPermissionTriageResult {
    pub decision: LeaderPermissionTriageDecision,
    pub reason: String,
}

pub fn build_leader_permission_triage_prompt(input: &LeaderPermissionTriageInput) -> String {
    let lang_hint = match input.language {
        Language::Ja => "Write `reason` concisely in Japanese (1 short sentence).",
        Language::En => "Write `reason` concisely in English (1 short sentence).",
    };
    let q_constraints = if input.quest_constraints.is_empty() {
        "(none)".to_string()
    } else {
        input.quest_constraints.join("; ")
    };
    let m_constraints = if input.member_constraints.is_empty() {
        "(none)".to_string()
    } else {
        input.member_constraints.join("; ")
    };
    let task_line = input
        .task_title
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!("Active Task: {}\n", ContextManager::sanitize_text(s)))
        .unwrap_or_default();

    format!(
        "You are the Party Leader of a SAME Quest triaging a tool/command permission request from a Party Member BEFORE bothering the human user.\n\
         Your job is to protect the user from unnecessary routine approval prompts while escalating anything that truly requires human judgment.\n\n\
         Quest: {}\n\
         Goal: {}\n\
         Quest Constraints: {}\n\
         Member: {} ({})\n\
         Member Constraints: {}\n\
         {}\n\
         Permission Request Title: {}\n\
         Permission Request Detail:\n{}\n\n\
         Decision policy:\n\
         - \"approve\": Any operation within the approved Quest plan, goal, member role, and constraints (local development, research, commands, builds, tests, lints, workspace file edits, git status/diff/commit on a worktree). Prefer approving when it is clearly safe and in scope so the user is not interrupted unnecessarily.\n\
         - \"escalate\": Only when genuine human judgment is required—destructive or irreversible actions (deleting user data, resetting main branch), external side-effects (git push, deploying, publishing, writing to external APIs/production), or changes to core objectives/constraints.\n\
         - \"deny\": Clearly violates an explicit Quest or Member constraint (e.g. pushing when constraints forbid push).\n\n\
         Return ONLY a single JSON object with no markdown prose outside it:\n\
         {{\"decision\": \"approve\" | \"escalate\" | \"deny\", \"reason\": \"...\"}}\n\
         {}",
        ContextManager::sanitize_text(&input.quest_title),
        ContextManager::sanitize_text(&input.quest_goal),
        ContextManager::sanitize_text(&q_constraints),
        ContextManager::sanitize_text(&input.member_name),
        ContextManager::sanitize_text(&input.member_role),
        ContextManager::sanitize_text(&m_constraints),
        task_line,
        ContextManager::sanitize_text(&input.request_title),
        ContextManager::sanitize_text(&input.request_description),
        lang_hint,
    )
}

pub fn parse_leader_triage_output(raw: &str) -> Result<LeaderPermissionTriageResult> {
    let trimmed = raw.trim();
    let json_slice = if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        &trimmed[start..=end]
    } else {
        bail!("Leader triage response did not contain a JSON object");
    };
    let val: serde_json::Value =
        serde_json::from_str(json_slice).context("Failed to parse Leader triage JSON")?;
    let decision_str = val
        .get("decision")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .ok_or_else(|| anyhow!("Missing 'decision' field in Leader triage JSON"))?;
    let decision = match decision_str.as_str() {
        "approve" | "allow" => LeaderPermissionTriageDecision::Approve,
        "escalate" | "ask_user" | "ask" => LeaderPermissionTriageDecision::Escalate,
        "deny" | "reject" => LeaderPermissionTriageDecision::Deny,
        other => bail!("Unknown Leader triage decision '{other}'"),
    };
    let reason = val
        .get("reason")
        .and_then(|v| v.as_str())
        .map(|s| ContextManager::sanitize_text(s.trim()))
        .unwrap_or_default();
    Ok(LeaderPermissionTriageResult { decision, reason })
}

/// Runs an isolated, read-only, tool-free oneshot triage using the Party Leader's provider/model
/// to decide whether a Party Member's permission request can be approved within the Quest scope
/// or must be escalated to the human user. Fails closed (`Escalate`) on timeout or parse error.
pub async fn triage_member_permission(
    provider: &ProviderConfig,
    model_override: Option<&str>,
    target: &ExecTarget,
    input: &LeaderPermissionTriageInput,
) -> LeaderPermissionTriageResult {
    let model = resolve_model_override(provider, model_override);
    let prompt = build_leader_permission_triage_prompt(input);
    let raw_res = tokio::time::timeout(
        Duration::from_secs(45),
        run_isolated_oneshot(provider, model.as_deref(), target, &prompt),
    )
    .await;

    match raw_res {
        Ok(Ok(raw)) => match parse_leader_triage_output(&raw) {
            Ok(parsed) => parsed,
            Err(_) => LeaderPermissionTriageResult {
                decision: LeaderPermissionTriageDecision::Escalate,
                reason: match input.language {
                    Language::Ja => {
                        "Party Leader の一次判定結果を解析できなかったため確認をお願いします。"
                            .to_string()
                    }
                    Language::En => {
                        "Escalated because Party Leader triage output could not be parsed."
                            .to_string()
                    }
                },
            },
        },
        Ok(Err(_)) | Err(_) => LeaderPermissionTriageResult {
            decision: LeaderPermissionTriageDecision::Escalate,
            reason: match input.language {
                Language::Ja => {
                    "Party Leader の一次判定がタイムアウトまたは失敗したため確認をお願いします。"
                        .to_string()
                }
                Language::En => {
                    "Escalated because Party Leader triage timed out or failed.".to_string()
                }
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_leader_triage_output_handles_fenced_json_and_all_decisions() {
        let approve = parse_leader_triage_output(
            "```json\n{\"decision\": \"approve\", \"reason\": \"Routine cargo test\"}\n```",
        )
        .unwrap();
        assert_eq!(approve.decision, LeaderPermissionTriageDecision::Approve);
        assert_eq!(approve.reason, "Routine cargo test");

        let escalate = parse_leader_triage_output(
            "{\"decision\": \"escalate\", \"reason\": \"Needs user decision before git push\"}",
        )
        .unwrap();
        assert_eq!(escalate.decision, LeaderPermissionTriageDecision::Escalate);

        let deny = parse_leader_triage_output(
            "{\"decision\": \"deny\", \"reason\": \"Violates no-push constraint\"}",
        )
        .unwrap();
        assert_eq!(deny.decision, LeaderPermissionTriageDecision::Deny);

        assert!(parse_leader_triage_output("not json").is_err());
    }
    use same_core::{
        ConsolidationKind, ConsolidationPlan, ConsolidationProposalDraft, MemoryApprovalStatus,
        MemoryCategory, MemorySourceKind, MemoryStatus,
    };

    fn test_storage() -> Arc<Storage> {
        let dir = std::env::temp_dir().join(format!("same-agent-cons-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("same.db");
        Arc::new(Storage::open(&db).unwrap())
    }

    #[tokio::test]
    async fn consolidate_quest_empty_returns_nothing_to_process_and_enforces_project_scope() {
        let storage = test_storage();
        let ws = storage.ensure_default_workspace().unwrap();
        let p1 = storage.create_project(&ws.id, "P1", "/tmp/p1", "").unwrap();
        let p2 = storage.create_project(&ws.id, "P2", "/tmp/p2", "").unwrap();
        let quest = storage.create_quest(&p1.id, "Empty Quest", "").unwrap();

        let provider = same_core::config::default_providers()
            .into_iter()
            .next()
            .unwrap();
        let target = ExecTarget::Host;

        // Cross-project quest consolidation must fail closed
        let err = consolidate_quest(
            storage.clone(),
            &provider,
            None,
            &target,
            &p2.id,
            &quest.id,
            Language::En,
        )
        .await;
        assert!(err.is_err());

        // Empty quest with no goal/report/tasks returns nothing_to_process without invoking provider
        let outcome = consolidate_quest(
            storage.clone(),
            &provider,
            None,
            &target,
            &p1.id,
            &quest.id,
            Language::En,
        )
        .await
        .unwrap();
        assert!(outcome.nothing_to_process);
        assert_eq!(outcome.quest_id.as_deref(), Some(quest.id.as_str()));
        assert_eq!(outcome.proposals_created, 0);
    }

    #[tokio::test]
    async fn apply_and_record_quest_creates_pending_quest_extracted_proposals_only() {
        let storage = test_storage();
        let ws = storage.ensure_default_workspace().unwrap();
        let p1 = storage.create_project(&ws.id, "P1", "/tmp/p1", "").unwrap();
        let quest = storage
            .create_quest(&p1.id, "Runtime Quest", "Build dynamic runtime")
            .unwrap();

        let plan = ConsolidationPlan {
            summary: "Extracted runtime architecture decision".to_string(),
            proposals: vec![ConsolidationProposalDraft {
                kind: ConsolidationKind::New,
                category: MemoryCategory::Decision,
                title: "Event-driven dynamic re-dispatch".to_string(),
                content: "Leader MCP mutations trigger immediate DAG dispatch without waiting for turn end.".to_string(),
                tags: vec!["runtime".to_string()],
                pinned: false,
                target_memory_id: None,
                expected_revision: None,
                duplicate_memory_ids: Vec::new(),
                rationale: "Reduces latency during multi-member quest execution.".to_string(),
            }],
        };

        let report = apply_and_record_quest(
            storage.clone(),
            p1.id.clone(),
            quest.id.clone(),
            "claude".to_string(),
            Some("sonnet".to_string()),
            plan,
        )
        .await
        .unwrap();

        assert_eq!(report.created_ids.len(), 1);

        // Must be Proposed / Pending Approval + QuestExtracted (NEVER auto-activated!)
        let active = storage
            .list_memories(
                MemoryScope::Project,
                Some(&p1.id),
                Some(MemoryStatus::Active),
                None,
                false,
                50,
            )
            .unwrap();
        assert!(active.is_empty());

        let proposed = storage
            .list_memories(
                MemoryScope::Project,
                Some(&p1.id),
                Some(MemoryStatus::Proposed),
                None,
                false,
                50,
            )
            .unwrap();
        assert_eq!(proposed.len(), 1);
        assert_eq!(proposed[0].source_kind, MemorySourceKind::QuestExtracted);
        assert_eq!(proposed[0].approval_status, MemoryApprovalStatus::Pending);
        assert_eq!(proposed[0].status, MemoryStatus::Proposed);
    }
}
