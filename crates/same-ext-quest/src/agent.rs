use crate::{build_quest_consolidation_prompt, QuestCrud};
use anyhow::{anyhow, bail, Context, Result};
use same_agent::consolidation::{resolve_model_override, run_isolated_oneshot};
use same_agent::exec::ExecTarget;
use same_core::{ContextManager, Language, ProviderConfig};
use std::time::Duration;
pub async fn consolidate_quest(
    storage: std::sync::Arc<same_core::Storage>,
    provider: &same_core::ProviderConfig,
    model_override: Option<&str>,
    target: &same_agent::exec::ExecTarget,
    project_id: &str,
    quest_id: &str,
    language: Language,
) -> anyhow::Result<same_agent::ConsolidationOutcome> {
    let pid = project_id.to_owned();
    let qid = quest_id.to_owned();
    let scope_project = pid.clone();
    let scope_quest = qid.clone();
    same_agent::consolidate_group(
        storage,
        provider,
        model_override,
        target,
        same_agent::GroupConsolidation {
            project_id,
            group_id: quest_id,
            source_kind: same_core::MemorySourceKind::QuestExtracted,
            origin: format!("quest:{quest_id}"),
        },
        move |storage, existing| {
            let input = storage.load_quest_consolidation_input(&qid, &pid)?;
            Ok(build_quest_consolidation_prompt(&input, existing, language))
        },
        move |storage| {
            anyhow::ensure!(
                storage
                    .get_quest_scoped(&scope_quest, &scope_project)?
                    .is_some(),
                "Quest '{scope_quest}' not found in project '{scope_project}'"
            );
            Ok(())
        },
    )
    .await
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
    use crate::apply_quest_consolidation_plan;
    use same_core::{MemoryScope, Storage};
    use std::sync::Arc;
    use uuid::Uuid;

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
        Arc::new(Storage::open_with(&db, crate::storage_extensions()).unwrap())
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
        assert_eq!(outcome.group_id.as_deref(), Some(quest.id.as_str()));
        assert_eq!(outcome.proposals_created, 0);
    }

    #[tokio::test]
    async fn quest_consolidation_creates_pending_quest_extracted_proposals_only() {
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

        let report = apply_quest_consolidation_plan(&storage, &p1.id, &quest.id, &plan).unwrap();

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
