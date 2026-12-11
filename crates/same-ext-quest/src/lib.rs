mod runtime_prompt;
mod scheduler;
pub mod scratch;

pub use runtime_prompt::{LeaderEventPromptBuilder, TaskContextBuilder};
pub use scheduler::select_dispatchable_tasks;

mod schema;
pub use schema::storage_extensions;
mod store;
pub use store::QuestStore;

mod consolidation;
mod models;
pub mod quest;
pub mod runtime;
mod storage_crud;
mod storage_runtime;
pub use consolidation::*;
pub use models::*;
pub use quest::{
    build_inherited_quest_fields, same_party_leader_system_skill_md, validate_quest_plan,
    validate_quest_status_transition, InheritedQuestFields, PartyMemberProposalKind,
    PartyMemberProposalResult, PlannedPartyMember, PlannedTask, QuestContextBuilder,
    QuestDefinitionUpdate, QuestInheritableSnapshot, QuestInheritanceField,
    QuestInheritanceRequest, QuestInheritanceSelection, QuestPlan, QuestPlanStatus, QuestQuestion,
    QuestQuestionStatus,
};
pub use runtime::{
    evaluate_dag_schedule, instantiate_run_entities, is_dependency_blocked,
    validate_runtime_task_dag, DagEvaluation, DisableQuestRunsReport, DynamicTaskAdd,
    DynamicTaskUpdate, InstructionSender, LeaderEvent, LeaderEventKind, MemberInstruction,
    PartyMemberModelOverride, PartyMemberRuntime, PartyMemberStatus, QuestCompletionReport,
    QuestCompletionReportInput, QuestRun, QuestRunStatus, QuestTaskRuntime, QuestTaskStatus,
    RecoveredRunSummary, StartupRecoveryReport, TaskArtifact, TaskArtifactKind, TaskAttempt,
    TaskAttemptStatus, TaskFailureKind, TurnFinishOutcome,
};
pub use storage_crud::QuestCrud;
pub use storage_runtime::QuestRuntimeStore;

pub mod agent;
mod manifest;
pub mod mcp;
pub use manifest::{extension_registry, QUEST_EXTENSION_ID};
#[cfg(test)]
mod retention_tests;
