use crate::{
    InstructionSender, LeaderEvent, LeaderEventKind, MemberInstruction, PartyMemberRuntime, Quest,
    QuestRun, QuestTaskRuntime, TaskAttempt,
};
use same_core::ContextManager;
use std::collections::HashMap;

fn escape_runtime_delimiters(input: &str) -> String {
    input
        .replace("</same_task_context>", "<\\/same_task_context>")
        .replace("<same_task_context>", "<\\same_task_context>")
        .replace("</same_leader_events>", "<\\/same_leader_events>")
        .replace("<same_leader_events>", "<\\same_leader_events>")
        .replace(
            "</same_member_instructions>",
            "<\\/same_member_instructions>",
        )
        .replace("<same_member_instructions>", "<\\same_member_instructions>")
}

/// Builds the structured execution prompt for a Party Member working on a specific task attempt.
pub struct TaskContextBuilder;

impl TaskContextBuilder {
    pub fn build_member_task_prompt(
        quest: &Quest,
        run: &QuestRun,
        member: &PartyMemberRuntime,
        task: &QuestTaskRuntime,
        attempt: &TaskAttempt,
        prerequisite_tasks: &[QuestTaskRuntime],
        all_members: &[PartyMemberRuntime],
        is_plan_mode: bool,
    ) -> String {
        let mut out = String::new();
        out.push_str("<same_task_context>\n");
        out.push_str(&format!(
            "Quest: {} (id={})\nRun: {} (plan rev v{})\n",
            escape_runtime_delimiters(&ContextManager::sanitize_text(&quest.title)),
            escape_runtime_delimiters(&quest.id),
            escape_runtime_delimiters(&run.id),
            run.plan_revision,
        ));
        if !quest.goal.trim().is_empty() {
            out.push_str(&format!(
                "Quest Objective: {}\n",
                escape_runtime_delimiters(&ContextManager::sanitize_text(&quest.goal))
            ));
        }
        if !quest.constraints.is_empty() {
            out.push_str("Quest Constraints:\n");
            for c in &quest.constraints {
                out.push_str(&format!(
                    "- {}\n",
                    escape_runtime_delimiters(&ContextManager::sanitize_text(c))
                ));
            }
        }
        out.push_str(&format!(
            "\nYour Party Member Role: {} [role={} | id={}]\n",
            escape_runtime_delimiters(&ContextManager::sanitize_text(&member.name)),
            escape_runtime_delimiters(&ContextManager::sanitize_text(&member.role)),
            escape_runtime_delimiters(&member.planned_member_id),
        ));
        if !member.skills.is_empty() {
            out.push_str(&format!(
                "Approved Member Skills: {}\n",
                member
                    .skills
                    .iter()
                    .map(|s| escape_runtime_delimiters(&ContextManager::sanitize_text(s)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !member.constraints.is_empty() {
            out.push_str("Member Constraints:\n");
            for c in &member.constraints {
                out.push_str(&format!(
                    "- {}\n",
                    escape_runtime_delimiters(&ContextManager::sanitize_text(c))
                ));
            }
        }
        if let Some(ref wd) = attempt.workdir_path {
            out.push_str(&format!(
                "Assigned Workdir: {}{}\n",
                escape_runtime_delimiters(&ContextManager::sanitize_text(wd)),
                attempt
                    .branch_name
                    .as_deref()
                    .map(|b| format!(" (branch: {})", escape_runtime_delimiters(b)))
                    .unwrap_or_default()
            ));
        }
        if let Some(ref base) = run.base_commit {
            out.push_str(&format!(
                "Run Base Commit: {}\n",
                escape_runtime_delimiters(base)
            ));
        }

        out.push_str(&format!(
            "\nAssigned Task: [{}] {} (attempt #{})\n",
            escape_runtime_delimiters(&task.planned_task_id),
            escape_runtime_delimiters(&ContextManager::sanitize_text(&task.title)),
            attempt.attempt_number,
        ));
        if !task.description.trim().is_empty() {
            out.push_str(&format!(
                "Task Description:\n{}\n",
                escape_runtime_delimiters(&ContextManager::sanitize_text(&task.description))
            ));
        }
        if !task.acceptance_criteria.is_empty() {
            out.push_str("Acceptance Criteria:\n");
            for ac in &task.acceptance_criteria {
                out.push_str(&format!(
                    "- {}\n",
                    escape_runtime_delimiters(&ContextManager::sanitize_text(ac))
                ));
            }
        }
        if !task.progress_notes.is_empty() {
            out.push_str("\nPrevious Progress Notes (from earlier attempt):\n");
            for note in &task.progress_notes {
                out.push_str(&format!(
                    "- {}\n",
                    escape_runtime_delimiters(&ContextManager::sanitize_text(note))
                ));
            }
        }

        if !prerequisite_tasks.is_empty() {
            out.push_str("\nPrerequisite Task Results & Artifacts:\n");
            let member_by_id: HashMap<&str, &PartyMemberRuntime> =
                all_members.iter().map(|m| (m.id.as_str(), m)).collect();
            for pre in prerequisite_tasks {
                let owner_info = member_by_id
                    .get(pre.assigned_party_member_id.as_str())
                    .map(|m| {
                        let wd = m
                            .workdir_path
                            .as_deref()
                            .map(|w| format!(" | workdir={}", escape_runtime_delimiters(w)))
                            .unwrap_or_default();
                        let br = m
                            .branch_name
                            .as_deref()
                            .map(|b| format!(" | branch={}", escape_runtime_delimiters(b)))
                            .unwrap_or_default();
                        format!(" ({}{}{})", escape_runtime_delimiters(&m.name), wd, br)
                    })
                    .unwrap_or_default();
                out.push_str(&format!(
                    "- [{}] {}{}: {}\n",
                    escape_runtime_delimiters(&pre.planned_task_id),
                    escape_runtime_delimiters(&ContextManager::sanitize_text(&pre.title)),
                    owner_info,
                    escape_runtime_delimiters(&ContextManager::sanitize_text(
                        pre.result_summary
                            .as_deref()
                            .unwrap_or("(completed without summary)")
                    )),
                ));
                for art in &pre.artifacts {
                    let clean = art.sanitized();
                    let loc = clean
                        .workdir_path
                        .as_deref()
                        .map(|w| format!(" @ {}", escape_runtime_delimiters(w)))
                        .unwrap_or_default();
                    let br = clean
                        .branch_name
                        .as_deref()
                        .map(|b| format!(" [{}]", escape_runtime_delimiters(b)))
                        .unwrap_or_default();
                    out.push_str(&format!(
                        "  * artifact [{}] {}: {}{}{}\n",
                        clean.kind.as_str(),
                        escape_runtime_delimiters(&clean.label),
                        escape_runtime_delimiters(&clean.value),
                        loc,
                        br,
                    ));
                }
            }
        }
        out.push_str("</same_task_context>\n\n");

        out.push_str("[SAME Party Member Execution Rules]\n");
        if is_plan_mode {
            out.push_str(
                "- You are operating in Plan mode. Inspect the project and any prerequisite worktree/artifact paths listed above without editing workspace files.\n",
            );
        } else {
            out.push_str(
                "- Work strictly within your assigned workdir/scope. Do not push, merge, or perform destructive actions outside the approved plan.\n",
            );
        }
        out.push_str(
            "- Use `task_get` to re-read your task or prerequisite artifacts at any time.\n\
             - Use `task_report_progress` for meaningful milestones or partial artifacts.\n\
             - When your task meets its acceptance criteria, you MUST call `task_complete` with a clear `result_summary` and any `artifacts` (files, commits, diffs, text, URLs). Ending your turn without calling `task_complete` will mark the task as Blocked rather than Completed.\n\
             - If you hit a blocker or need a decision, call `task_report_blocked` with a clear reason.\n\n\
             Please execute the assigned task now.",
        );
        out
    }

    /// Formats queued additional mid-run instructions for delivery to a Party Member
    /// (either appended to the next task attempt or sent as a follow-up prompt).
    pub fn format_additional_instructions(instructions: &[MemberInstruction]) -> String {
        if instructions.is_empty() {
            return String::new();
        }
        let mut out = String::new();
        out.push_str("<same_member_instructions>\n");
        out.push_str(
            "Additional Mid-Run Instructions (stay within your approved scope and permissions):\n",
        );
        for inst in instructions {
            let sender = match inst.sender {
                InstructionSender::User => "User",
                InstructionSender::Leader => "Party Leader",
            };
            out.push_str(&format!(
                "- [{}] {}\n",
                sender,
                escape_runtime_delimiters(&ContextManager::sanitize_text(&inst.content)),
            ));
        }
        out.push_str("</same_member_instructions>\n");
        out
    }
}

/// Builds the prompt delivered to the Party Leader when runtime events arrive from members.
pub struct LeaderEventPromptBuilder;

impl LeaderEventPromptBuilder {
    pub fn build_leader_event_prompt(
        quest: &Quest,
        run: &QuestRun,
        events: &[LeaderEvent],
        tasks: &[QuestTaskRuntime],
        members: &[PartyMemberRuntime],
    ) -> String {
        let mut out = String::new();
        out.push_str("<same_leader_events>\n");
        out.push_str(&format!(
            "Quest: {} | Run: {} (plan v{} | status={})\n",
            escape_runtime_delimiters(&ContextManager::sanitize_text(&quest.title)),
            escape_runtime_delimiters(&run.id),
            run.plan_revision,
            run.status.as_str(),
        ));
        out.push_str("\nNew Runtime Events:\n");
        for ev in events {
            out.push_str(&format!(
                "- [{}] {}\n",
                ev.kind.as_str(),
                escape_runtime_delimiters(&ContextManager::sanitize_text(&ev.summary)),
            ));
        }

        out.push_str("\nCurrent Task Status Summary:\n");
        let member_by_id: HashMap<&str, &PartyMemberRuntime> =
            members.iter().map(|m| (m.id.as_str(), m)).collect();
        for t in tasks {
            let member = member_by_id
                .get(t.assigned_party_member_id.as_str())
                .copied();
            let assignee = member.map(|m| m.name.as_str()).unwrap_or("unknown");
            let member_loc = member
                .map(|m| {
                    let wd = m
                        .workdir_path
                        .as_deref()
                        .map(|w| format!(" | workdir={}", escape_runtime_delimiters(w)))
                        .unwrap_or_default();
                    let br = m
                        .branch_name
                        .as_deref()
                        .map(|b| format!(" | branch={}", escape_runtime_delimiters(b)))
                        .unwrap_or_default();
                    format!("{wd}{br}")
                })
                .unwrap_or_default();
            out.push_str(&format!(
                "- [{}] {} (@{}{}): status={}",
                escape_runtime_delimiters(&t.planned_task_id),
                escape_runtime_delimiters(&ContextManager::sanitize_text(&t.title)),
                escape_runtime_delimiters(assignee),
                member_loc,
                t.status.as_str(),
            ));
            if let Some(ref summary) = t.result_summary {
                out.push_str(&format!(
                    " | result={}",
                    escape_runtime_delimiters(&ContextManager::sanitize_text(summary))
                ));
            }
            if let Some(ref reason) = t.blocker_reason {
                out.push_str(&format!(
                    " | blocker={}",
                    escape_runtime_delimiters(&ContextManager::sanitize_text(reason))
                ));
            }
            if let Some(ref err) = t.error {
                out.push_str(&format!(
                    " | error={}",
                    escape_runtime_delimiters(&ContextManager::sanitize_text(err))
                ));
            }
            out.push('\n');
            for art in &t.artifacts {
                let clean = art.sanitized();
                let loc = clean
                    .workdir_path
                    .as_deref()
                    .map(|w| format!(" @ {}", escape_runtime_delimiters(w)))
                    .unwrap_or_default();
                let br = clean
                    .branch_name
                    .as_deref()
                    .map(|b| format!(" [{}]", escape_runtime_delimiters(b)))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "  * artifact [{}] {}: {}{}{}\n",
                    clean.kind.as_str(),
                    escape_runtime_delimiters(&clean.label),
                    escape_runtime_delimiters(&clean.value),
                    loc,
                    br,
                ));
            }
        }
        out.push_str("</same_leader_events>\n\n");

        let all_done = events
            .iter()
            .any(|e| e.kind == LeaderEventKind::AllTasksCompleted);
        let has_quota = events
            .iter()
            .any(|e| e.kind == LeaderEventKind::QuotaExceeded);
        let has_instruction = events
            .iter()
            .any(|e| e.kind == LeaderEventKind::AdditionalInstruction);
        if all_done {
            out.push_str(
                "[Party Leader Action Required — All Tasks Completed]\n\
                 1. Verify results and artifacts against the Quest's objective and success criteria.\n\
                 2. If follow-up fixes or verification are needed, delegate them to Party Members via `task_create` / `party_send_message` (or handle directly if needed).\n\
                 3. Call `quest_submit_evaluation` with your structured evaluation summary (`ready_for_completion: true` when criteria are met, or `false` with unresolved gaps).\n\
                 4. Do NOT claim the Quest is finally Completed — only the user confirms Quest Clear.\n",
            );
        } else if has_quota {
            out.push_str(
                "[Party Leader Action Required — Provider Quota Exceeded]\n\
                 Inspect live state (`party_get_status`) and autonomously reassign or adjust tasks among approved Party Members (`task_create`, `task_update`, `task_cancel`), or propose a new member/model change (`party_propose_member`) if needed.\n",
            );
        } else if has_instruction {
            out.push_str(
                "[Party Leader Status Update — Additional User Instruction]\n\
                 Review the instruction's impact (`party_get_status`) and coordinate task adjustments (`task_create`, `task_update`, `task_cancel`, `party_send_message`) within the approved plan. Request user approval (`quest_request_input` / `party_propose_member`) only if objectives, constraints, or party permissions must change.\n",
            );
        } else {
            out.push_str(
                "[Party Leader Status Update]\n\
                 Review the runtime events above (`party_get_status`). Autonomously manage tasks (`task_create`, `task_update`, `task_cancel`) and guide Party Members (`party_send_message`) within the approved plan, handling work directly only when needed. Reserve user prompts (`quest_request_input` / `party_propose_member`) for critical decisions, objective/constraint changes, or new member/permission proposals.\n",
            );
        }
        out
    }
}
