use crate::{QuestRun, QuestRunStatus, QuestTaskRuntime, QuestTaskStatus};
use std::collections::HashSet;

/// Selects the next batch of tasks eligible for dispatch under concurrency,
/// `can_run_parallel`, per-member exclusivity, and retry limits.
pub fn select_dispatchable_tasks(run: &QuestRun, tasks: &[QuestTaskRuntime]) -> Vec<String> {
    if run.status != QuestRunStatus::Running {
        return Vec::new();
    }

    let in_flight: Vec<&QuestTaskRuntime> = tasks
        .iter()
        .filter(|t| t.active_attempt_id.is_some() || t.status.is_in_flight())
        .collect();

    // If any currently running task is non-parallel, no additional tasks may start.
    if in_flight.iter().any(|t| !t.can_run_parallel) {
        return Vec::new();
    }

    let max_conc = run.max_concurrency.max(1);
    if in_flight.len() >= max_conc {
        return Vec::new();
    }

    let mut busy_members: HashSet<&str> = in_flight
        .iter()
        .map(|t| t.assigned_party_member_id.as_str())
        .collect();
    let mut selected = Vec::new();
    let mut running_count = in_flight.len();

    // Only `Ready` tasks are auto-dispatched. `Interrupted` tasks require an explicit
    // `resume_quest_run` (or user retry) to move back to `Ready`, preventing user-stopped
    // member turns from automatically relaunching.
    for task in tasks {
        if task.status != QuestTaskStatus::Ready {
            continue;
        }
        if task.attempt_count > task.max_retries {
            continue;
        }
        if busy_members.contains(task.assigned_party_member_id.as_str()) {
            continue;
        }

        if !task.can_run_parallel {
            // Non-parallel task can only start if nothing else is running or already selected.
            if running_count == 0 && selected.is_empty() {
                selected.push(task.id.clone());
                break;
            }
            continue;
        }

        if running_count >= max_conc {
            break;
        }
        busy_members.insert(task.assigned_party_member_id.as_str());
        selected.push(task.id.clone());
        running_count += 1;
    }

    selected
}
