# SAME Architecture

SAME is structured as a modular Rust workspace with strict layer separation so the UI never calls provider-specific implementations directly.

## Layers

1. **Presentation Layer (`same-app`)**
   - Native GPU-accelerated desktop GUI built with `GPUI` + `gpui-component` (bilingual Japanese/English UI).
   - Dedicated Provider Connection & Management screen (Antigravity, Claude Code, Codex, OpenCode, and Custom ACP agents).
   - Shows provider CLI installation and update status for the current execution environment, with manual checks, background notifications, update actions, and logs.
   - **Unified Chat, Navigation & Command Infrastructure (`app/chat_ui.rs`, `app/nav.rs`, `app/global_inbox.rs`, `app/command_palette.rs`, `app/responsive.rs`, `assets.rs`)**:
     - `app/chat_ui.rs`: Shared message-feed tail, permission/question card, and composer components (`ChatDensity::Full` / `Compact`, `ComposerTarget`) unifying the main chat screen and the Quest Board's Party Leader side chat, including the locked Party Leader **Read Only (Delegation Only)** composer chip.
     - `app/nav.rs`: Shared navigation chrome for the chat sidebar and Quest Board left rail—the title-bar `Chat | Board` segmented switch, status-grouped Quest rows with progress badges, automatic **56px icon rail** collapse, and the `⋯` → confirmation dialog for Quest deletion.
     - `app/global_inbox.rs`: Cross-project **Global Needs-Action Inbox** (title-bar bell + actionable count, `Cmd/Ctrl+Shift+A`, `j`/`k`/`↑`/`↓` + `Enter`) backed by a per-Quest `QuestDigest` cache refreshed alongside active Quest state; strictly navigates to existing review surfaces and never auto-approves gates.
     - `app/command_palette.rs`: Root-level `Cmd/Ctrl+K` Command Palette across Chat, Quest Board, and Settings, reusing primary-action disabled rules and navigating (never auto-approving) for plan review and Quest Clear.
     - `app/responsive.rs`: Pure viewport breakpoint helpers (**Compact** `< 960px`, **Medium** `960–1279px`, **Wide** `≥ 1280px`) controlling icon-rail collapse, docked-vs-overlay right-pane drawers, adaptive modal/master-detail widths, and toolbar `⋯` overflow splitting.
     - `assets.rs`: Custom `AppAssets` serving `gpui-kit` default icons alongside selective extra Lucide icons (`ExtraIcons`).
   - **Quest Strip, Plan Review & Quest Board (`app/quest.rs`, `app/plan_review.rs`, `app/quest_board.rs`, `app/quest_board/dag.rs`, `app/quest_board/inbox.rs`, `app/runtime.rs`)**:
     - `app/quest.rs`: Pinned **32px Chat Quest strip** with collapsible needs-action inbox, shared inline confirmation strip (`PendingQuestConfirm`), and Party Leader Read Only execution policy resolution.
     - `app/plan_review.rs`: Unified **Plan Review overlay** (opened from the Quest Board, Chat Quest strip inbox, Global Inbox, or Command Palette) showing item-level diffs against the previous revision, red permission-escalation warnings, a fixed action footer (`Reject` / `Request Revision` / `Pause & Approve` / `Approve`), and `⋯` menu + confirmation strip for draft-only All Full Access.
     - `app/quest_board.rs`, `app/quest_board/dag.rs`, `app/quest_board/inbox.rs`: Full-screen Quest Board with a prioritized needs-action strip (`inbox.rs`) and 5 operational views—**Kanban** across 6 status columns, **DAG** (`dag.rs`, stage-layered nodes with canvas-painted cubic Bézier dependency edges, arrowheads, and neighbor selection highlighting), **2-pane Timeline** (top clickable Gantt band + bottom category-filtered event list), **Artifacts**, and **Party & Quota**—plus one-click session jump, live run/task/member interventions (Start/Pause/Resume/Cancel, Retry/Quota Recover, inline model/provider override preserving approved permissions, additional instructions to Leader or Members, worktree Folder/Merge confirmation), the **Quest Clear Confirmation View** (live `ClearPrecheck` for unmerged/dirty worktrees, unmet criteria, and open questions enforcing exact-match two-step confirmation when blockers exist, editable final report, opt-in Project Memory extraction), and the **Selective Checkbox Quest Inheritance** creation modal.
   - Never blocks the GUI thread on agent I/O; communicates with the background Tokio runtime via async channels.
   - Adapts available controls based on each provider's `ProviderCapabilities`.

2. **SAME Core (`same-core`)**
   - Domain entities (`models.rs`): `Workspace`, `Project`, `Quest`, `Session`, `Message`, `ToolCallRecord`, `ProviderConfig`, `ProviderSession`, `AgentRun`, `ContextCheckpoint`, `SessionWorkdir`.
   - **Quest Lifecycle & Inheritance (`quest.rs`, `storage.rs`)**:
     - Enforces legal Quest status transitions (`Clarifying` → `Planning` → `AwaitingApproval` → `Approved` → `Running` → `AwaitingCompletion` → `Completed`, plus `Paused` and `Archived`).
     - Revisioned, immutable-when-approved `QuestPlan` (with `PlannedPartyMember` and acyclic `PlannedTask` DAG validation), structured `QuestQuestion` records, `PartyMemberProposalResult`, and `reject_quest_plan` (without mutating already-approved plans).
     - Strict opt-in selective Quest inheritance (`QuestInheritableSnapshot`, `QuestInheritanceSelection`, `QuestInheritanceRequest`, `QuestInheritanceField`: `background`, `context`, `constraints`, `artifacts`, `decisions`, `unresolved_items`), sanitizing copied text, recording `parent_quest_id` / `inherited_fields`, and always starting child Quests in `Clarifying` without inheriting prior plan approvals or leader authority.
   - **Dynamic Quest Runtime (`runtime.rs`, `storage_runtime.rs`)**:
     - Manages `QuestRun`, `PartyMemberRuntime`, `QuestTaskRuntime`, `TaskAttempt`, `TaskArtifact`, `LeaderEvent`, and durable `MemberInstruction` records inside SQLite `IMMEDIATE` transactions.
     - Supports dynamic task mutations within the approved plan and approved party roster (`add_runtime_task`, `update_runtime_task`, `reassign_runtime_task`, `cancel_runtime_task`, `retry_runtime_task`, `enqueue_member_instruction`) with strict acyclic DAG re-validation, stale-leader rejection, and pending-proposal guards.
     - Supports mid-run member provider/model overrides (`override_party_member_model`) strictly preserving approved `approval_mode`, `role`, `skills`, and `constraints`.
     - Provides structured completion reports (`QuestCompletionReport` with outcomes, artifacts, decisions, lessons learned, unresolved items, and verified criteria), safe startup recovery (`recover_interrupted_runs_detailed` pausing in-flight runs and marking interrupted tasks without burning retries), and quota exhaustion tracking/recovery (`TaskFailureKind::QuotaExhausted`, `record_quota_exceeded`, `recover_quota_exceeded_task`).
   - `ContextManager` (`context.rs`): Provider-agnostic structured context extraction, best-effort secret redaction, internal thinking exclusion, delta synchronization for resumed native sessions, and checkpoint compaction.
   - `worktree` (`worktree.rs`): Git worktree creation, listing, dirty-state protection, merging, and removal (graceful no-op in non-Git projects).
   - `scratch` (`scratch.rs`): Folders of the built-in "No project" project (`projects.scratch`): one per standalone session and one per Quest under the SAME-managed scratch root, plus safe removal, Quest-promotion staging copies, and path rebasing when the data directory moves.
   - `EventBus`: Broadcasts typed `SameEvent` notifications (streaming deltas, thinking chunks, tool calls, permission and user-input requests, provider session bindings, handoff fallbacks, session state changes) to UI and orchestrators.
   - `memory` & `consolidation` (`memory.rs`, `consolidation.rs`): Project and Global memory storage, SQLite FTS5 search, revision history, proposal approval, context assembly, and prompt/apply pipelines for `SessionExtracted`, `AiInferred`, and `QuestExtracted` consolidation (all persisted strictly as `Proposed` / `Pending` until explicitly approved by the user).
   - `Storage`: Local SQLite persistence (`rusqlite` with bundled SQLite, versioned schema migrations) and TOML configuration.

3. **Agent Runtime (`same-agent` & `same-acp`)**
   - `same-acp`: Spec-compliant ACP v1 client over stdio (NDJSON JSON-RPC 2.0). Supports `initialize`, `session/new`, `session/load`, `session/prompt`, `session/cancel`, model selection (`session/set_model`, or `session/set_config_option` when the agent exposes the model as a config option), `session/update` notifications, `session/request_permission`, `fs/read_text_file`, `fs/write_text_file`, `terminal/*`, `spawn_read_only` (allowing read-only inspection and SAME Native MCP gateway tools), and `spawn_no_tools_with_timeout` for isolated consolidation.
   - `same-agent`: `AgentManager` and the provider adapters, enforcing per-session duplicate-run guards, optional global concurrency limits, Read Only restrictions, and automatic context-handoff fallback when native session resume fails. ACP agents go through `same-acp`. Claude Code (`claude.rs`) runs `claude -p` with `stream-json` on stdin and stdout and `--permission-prompt-tool stdio`; permission prompts, AskUserQuestion and ExitPlanMode arrive as `can_use_tool` control requests, and `set_permission_mode` / `interrupt` control requests switch the mode and stop a turn. Codex (`codex.rs`) drives `codex app-server` (`thread/start` / `thread/resume`, `turn/start` with the turn's approval policy, sandbox and collaboration mode, `turn/interrupt`) and answers command and file-change approvals and `request_user_input`. Both CLI and ACP pools release processes after 10 idle minutes; the next turn resumes the conversation.
   - `consolidation.rs`: Isolated, tool-free, read-only one-shot runner supporting `consolidate_session`, `consolidate_project_memories`, and `consolidate_quest` across Claude Code, Codex, and ACP providers.
   - `permissions.rs`, `diff.rs`, `discovery.rs`, `quota.rs`, `stats.rs`, `skills/`, and `provider_updates/`: Route approvals/questions, build edit diffs, discover models, inspect provider quotas without spending tokens, aggregate local CLI token stats, synchronize project/global skills, and coordinate CLI version checks and updates.

4. **MCP Gateway (`same-mcp`)**
   - Centralized MCP management and stdio gateway (`same mcp serve --profile <id>`) built with `rmcp`, supporting both stdio and Streamable HTTP upstream servers.
   - Stores authentication tokens and multi-secret header/env bundles in the OS credential store (with split-entry manifests and a persistent SQLite cleanup outbox), keeping secrets out of plaintext config and exports.
   - **SAME Native MCP Tools (`native.rs`)**: Enforces immutable server-side `NativeMcpPolicy` bindings (`project_id`, `quest_id`, `session_id`, `role`, `task_id`, `attempt_id`, `read_only`) persisted in SQLite so AI callers can never cross project boundaries, impersonate another session/attempt, or bypass approvals:
     - **Memory tools**: `memory_list`, `memory_search`, `memory_get`, `memory_propose`, `memory_update_propose`.
     - **Party Leader tools** (`NativeMcpRole::PartyLeader`, bound to `quest.leader_session_id`): `quest_get`, `quest_update_objective`, `quest_propose_plan`, `quest_request_input`, `quest_submit_evaluation`, `party_get_status`, `task_create`, `task_update`, `task_cancel`, `party_send_message`, `party_propose_member`.
     - **Party Member tools** (`NativeMcpRole::PartyMember`, bound to active `task_id` + `attempt_id`): `task_get`, `task_report_progress`, `task_complete`, `task_report_blocked`.
   - Resolves Global and Project server overrides, namespaces tools across upstreams, enforces per-tool permission rules, and locks down unapproved servers/tools in Read Only sessions.

## Autonomy & Human in Control Boundaries

| Action | Executor | Enforcement |
| --- | --- | --- |
| Dynamic task create / update / reassign / retry / cancel within approved roster & acyclic DAG | Party Leader (autonomous) or User | `same-mcp` + `same-core` (`verify_run_mutable_tx`, `resolve_approved_member_tx`, `validate_runtime_task_dag`) |
| Queue additional instructions to approved Party Members | Party Leader (autonomous) or User | `same-mcp` (`party_send_message`) + `same-core` (`enqueue_member_instruction`) |
| Party Leader execution scope (delegation-only) | Party Leader (Read Only locked) | `same-app` (`resolve_chat_session_execution_policy`, `leader_runtime_execution_policy`) + `same-mcp` lock Leader sessions to `ApprovalMode::Plan` / `read_only = true` (shown as a locked **Read Only (Delegation Only)** composer chip) so file edits and shell mutations are delegated to approved Party Members |
| Change Quest objective / success criteria / constraints while Running or AwaitingCompletion | **User approval required** | `same-mcp` (`quest_update_objective`) records an open approval question instead of mutating; outside running, invalidates prior plan approval |
| Approve execution plan / add new party member / change member permissions, role, skills, constraints | **User approval required** | `party_propose_member` & `quest_propose_plan` only create `Proposed` revisions; `approve_quest_plan` is reachable only from explicit footer buttons in `app/plan_review.rs` (with revision diffs & red permission-escalation warnings; bulk All Full Access requires `⋯` + inline confirmation strip and edits draft members only); Global/Board/Chat inboxes & Command Palette strictly navigate and never auto-approve |
| Mark Quest Completed (Quest Clear) | **User approval required** | `quest_submit_evaluation` only moves to `AwaitingCompletion`; only explicit confirmation (`complete_quest_run_with_report`) marks `Completed`, gated in the UI by live `ClearPrecheck` (unmerged/dirty worktrees, unmet criteria, open questions) enforcing exact-match two-step acknowledgement when blockers exist |
| Activate Project Memory (`Proposed` → `Active`) | **User approval required** | All AI / session / Quest consolidation outputs are persisted strictly as `Proposed` / `Pending` until approved in Settings → Memory |
| Merge isolated Git worktree, resume interrupted runs, or run destructive Quest actions (Cancel Run / Delete Quest) | **User approval required** | Explicit merge confirmation with dirty-state checks; startup recovery pauses runs without auto-restarting; Cancel Run requires inline confirmation strip (`PendingQuestConfirm`) and Quest deletion requires `⋯` → confirmation dialog |

## Local Data Locations

- Config: `$XDG_CONFIG_HOME/same/config.toml` (or OS equivalent)
- Database: `$XDG_DATA_HOME/same/same.db` (or OS equivalent)
