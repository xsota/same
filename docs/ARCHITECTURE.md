# SAME Architecture

SAME is structured as a modular Rust workspace with strict layer separation so the UI never calls provider-specific implementations directly.

## Layers

1. **Presentation Layer (`same-app`)**
   - Native GPU-accelerated desktop GUI built with `GPUI` + `gpui-component` (bilingual Japanese/English UI).
   - Dedicated Provider Connection & Management screen (Antigravity, Claude Code, Codex, OpenCode, and Custom ACP agents).
   - Shows provider CLI installation and update status for the current execution environment, with manual checks, background notifications, update actions, and logs.
   - **Unified Chat, Navigation & Command Infrastructure (`app/chat_ui.rs`, `app/nav.rs`, `app/global_inbox.rs`, `app/command_palette.rs`, `app/responsive.rs`, `assets.rs`)**:
     - `app/chat_ui.rs`: Shared message-feed tail, permission/question card, and composer components (`ChatDensity::Full` / `Compact`, `ComposerTarget`) unifying the main chat screen and the Quest Board's Party Leader side chat, including the Party Leader approval-mode control.
     - `app/nav.rs`: Shared navigation chrome for the chat sidebar and Quest Board left rail—the title-bar `Chat | Board` segmented switch, status-grouped Quest rows with progress badges, automatic **56px icon rail** collapse, and the `⋯` → confirmation dialog for Quest deletion.
     - `app/global_inbox.rs`: Cross-project **Global Needs-Action Inbox** (title-bar bell + actionable count, `Cmd/Ctrl+Shift+A`, `j`/`k`/`↑`/`↓` + `Enter`) backed by a per-Quest `QuestDigest` cache refreshed alongside active Quest state; strictly navigates to existing review surfaces and never auto-approves gates.
     - `app/command_palette.rs`: Root-level `Cmd/Ctrl+K` Command Palette across Chat, Quest Board, and Settings, reusing primary-action disabled rules and navigating (never auto-approving) for plan review and Quest Clear.
     - `app/responsive.rs`: Pure viewport breakpoint helpers (**Compact** `< 960px`, **Medium** `960–1279px`, **Wide** `≥ 1280px`) controlling icon-rail collapse, docked-vs-overlay right-pane drawers, adaptive modal/master-detail widths, and toolbar `⋯` overflow splitting.
     - `assets.rs`: Custom `AppAssets` serving `gpui-kit` default icons alongside selective extra Lucide icons (`ExtraIcons`).
   - **Quest Strip, Plan Review & Quest Board (`app/ext/quest/chat_strip.rs`, `app/ext/quest/plan_review.rs`, `app/ext/quest/board.rs`, `app/ext/quest/board/dag.rs`, `app/ext/quest/board/inbox.rs`, `app/ext/quest/runtime.rs`)**:
     - `app/ext/quest/chat_strip.rs`: Pinned **32px Chat Quest strip** with collapsible needs-action inbox, shared inline confirmation strip (`PendingQuestConfirm`), and Party Leader approval-mode controls.
     - `app/ext/quest/plan_review.rs`: Unified **Plan Review overlay** (opened from the Quest Board, Chat Quest strip inbox, Global Inbox, or Command Palette) showing item-level diffs against the previous revision, red permission-escalation warnings, a fixed action footer (`Reject` / `Request Revision` / `Pause & Approve` / `Approve`), and `⋯` menu + confirmation strip for draft-only All Full Access.
     - `app/ext/quest/board.rs`, `app/ext/quest/board/dag.rs`, `app/ext/quest/board/inbox.rs`: Full-screen Quest Board with a prioritized needs-action strip (`inbox.rs`) and 5 operational views—**Kanban** across 6 status columns, **DAG** (`dag.rs`, stage-layered nodes with canvas-painted cubic Bézier dependency edges, arrowheads, and neighbor selection highlighting), **2-pane Timeline** (top clickable Gantt band + bottom category-filtered event list), **Artifacts**, and **Party & Quota**—plus one-click session jump, live run/task/member interventions (Start/Pause/Resume/Cancel, Retry/Quota Recover, inline model/provider override preserving approved permissions, additional instructions to Leader or Members, worktree Folder/Merge confirmation), the **Quest Clear Confirmation View** (live `ClearPrecheck` for unmerged/dirty worktrees, unmet criteria, and open questions enforcing exact-match two-step confirmation when blockers exist, editable final report, opt-in Project Memory extraction), and the **Selective Checkbox Quest Inheritance** creation modal.
   - Never blocks the GUI thread on agent I/O; communicates with the background Tokio runtime via async channels.
   - Adapts available controls based on each provider's `ProviderCapabilities`.

2. **SAME Core (`same-core`)**
   - Domain entities (`models.rs`): `Workspace`, `Project`, `Session`, `Message`, `ToolCallRecord`, `ProviderConfig`, `ProviderSession`, `AgentRun`, `ContextCheckpoint`, `SessionWorkdir`.
   - `ContextManager` (`context.rs`): Provider-agnostic structured context extraction, best-effort secret redaction, internal thinking exclusion, delta synchronization for resumed native sessions, and checkpoint compaction.
   - `worktree` (`worktree.rs`): Git worktree creation, listing, dirty-state protection, merging, and removal (graceful no-op in non-Git projects).
   - `scratch` (`scratch.rs`): Folders of the built-in "No project" project (`projects.scratch`): one per standalone session and one per Quest under the SAME-managed scratch root, plus safe removal, staging copies, and path rebasing when the data directory moves.
   - `EventBus`: Broadcasts typed `SameEvent` notifications (streaming deltas, thinking chunks, tool calls, permission and user-input requests, provider session bindings, handoff fallbacks, session state changes) to UI and orchestrators.
   - `memory` & `consolidation` (`memory.rs`, `consolidation.rs`): Project and Global memory storage, SQLite FTS5 search, revision history, proposal approval, context assembly, and prompt/apply pipelines for session and project consolidation, with a shared apply path for extension proposals (all persisted strictly as `Proposed` / `Pending` until explicitly approved by the user).
   - `Storage`: Local SQLite persistence (`rusqlite` with bundled SQLite, versioned schema migrations) and TOML configuration.

3. **Agent Runtime (`same-agent` & `same-acp`)**
   - `same-acp`: Spec-compliant ACP v1 client over stdio (NDJSON JSON-RPC 2.0). Supports `initialize`, `session/new`, `session/load`, `session/prompt`, `session/cancel`, model selection (`session/set_model`, or `session/set_config_option` when the agent exposes the model as a config option), `session/update` notifications, `session/request_permission`, `fs/read_text_file`, `fs/write_text_file`, `terminal/*`, `spawn_read_only` (allowing read-only inspection and SAME Native MCP gateway tools), and `spawn_no_tools_with_timeout` for isolated consolidation.
   - `same-agent`: `AgentManager` and the provider adapters, enforcing per-session duplicate-run guards, optional global concurrency limits, approval-mode restrictions, and automatic context-handoff fallback when native session resume fails. ACP agents go through `same-acp`. Claude Code (`claude.rs`) runs `claude -p` with `stream-json` on stdin and stdout and `--permission-prompt-tool stdio`; permission prompts, AskUserQuestion and ExitPlanMode arrive as `can_use_tool` control requests, and `set_permission_mode` / `interrupt` control requests switch the mode and stop a turn. Codex (`codex.rs`) drives `codex app-server` (`thread/start` / `thread/resume`, `turn/start` with the turn's approval policy, sandbox and collaboration mode, `turn/interrupt`) and answers command and file-change approvals and `request_user_input`. Both CLI and ACP pools release processes after 10 idle minutes; the next turn resumes the conversation.
   - `consolidation.rs`: Isolated, tool-free, read-only one-shot runner supporting `consolidate_session` and `consolidate_project_memories` across Claude Code, Codex, and ACP providers.
   - `permissions.rs`, `diff.rs`, `discovery.rs`, `quota.rs`, `stats.rs`, `skills/`, and `provider_updates/`: Route approvals/questions, build edit diffs, discover models, inspect provider quotas without spending tokens, aggregate local CLI token stats, synchronize project/global skills, and coordinate CLI version checks and updates.

4. **MCP Gateway (`same-mcp`)**
   - Centralized MCP management and stdio gateway (`same mcp serve --profile <id>`) built with `rmcp`, supporting both stdio and Streamable HTTP upstream servers.
   - Stores authentication tokens and multi-secret header/env bundles in the OS credential store (with split-entry manifests and a persistent SQLite cleanup outbox), keeping secrets out of plaintext config and exports.
   - **Native tools (`native.rs`)**: The Kernel provides `memory_list`, `memory_search`, `memory_get`, `memory_propose`, and `memory_update_propose`. `NativeToolRegistry` routes owned names to registered `NativeToolProvider` implementations. The gateway checks the saved server policy and live extension state for tool listing and execution.
   - Resolves Global and Project server overrides, namespaces tools across upstreams, enforces per-tool permission rules, and locks down unapproved servers/tools in restricted sessions.

5. **Official Quest Native Extension (`same-ext-quest`)**

   - **Quest Lifecycle & Inheritance (`quest.rs`, `storage_crud.rs`)**:
     - Enforces legal Quest status transitions (`Clarifying` → `Planning` → `AwaitingApproval` → `Approved` → `Running` → `AwaitingCompletion` → `Completed`, plus `Paused` and `Archived`).
     - Revisioned, immutable-when-approved `QuestPlan` (with `PlannedPartyMember` and acyclic `PlannedTask` DAG validation), structured `QuestQuestion` records, `PartyMemberProposalResult`, and `reject_quest_plan` (without mutating already-approved plans).
     - Strict opt-in selective Quest inheritance (`QuestInheritableSnapshot`, `QuestInheritanceSelection`, `QuestInheritanceRequest`, `QuestInheritanceField`: `background`, `context`, `constraints`, `artifacts`, `decisions`, `unresolved_items`), sanitizing copied text, recording `parent_quest_id` / `inherited_fields`, and always starting child Quests in `Clarifying` without inheriting prior plan approvals or leader authority.
   - **Dynamic Quest Runtime (`runtime.rs`, `storage_runtime.rs`)**:
     - Manages `QuestRun`, `PartyMemberRuntime`, `QuestTaskRuntime`, `TaskAttempt`, `TaskArtifact`, `LeaderEvent`, and durable `MemberInstruction` records inside SQLite `IMMEDIATE` transactions.
     - Supports dynamic task mutations within the approved plan and approved party roster (`add_runtime_task`, `update_runtime_task`, `reassign_runtime_task`, `cancel_runtime_task`, `retry_runtime_task`, `enqueue_member_instruction`) with strict acyclic DAG re-validation, stale-leader rejection, and pending-proposal guards.
     - Supports mid-run member provider/model overrides (`override_party_member_model`) strictly preserving approved `approval_mode`, `role`, `skills`, and `constraints`.
     - Provides structured completion reports (`QuestCompletionReport` with outcomes, artifacts, decisions, lessons learned, unresolved items, and verified criteria), safe startup recovery (`recover_interrupted_runs_detailed` pausing in-flight runs and marking interrupted tasks without burning retries), and quota exhaustion tracking/recovery (`TaskFailureKind::QuotaExhausted`, `record_quota_exceeded`, `recover_quota_exceeded_task`).
   - `mcp.rs`: `QuestToolProvider` owns the 15 `quest_*`, `party_*`, and `task_*` tools. Quest policy binds Leader tools to the Quest's leader session and Member tools to the active task and attempt. Existing tool names, the `quest` scope, and the serialized `party_leader` and `party_member` roles are preserved.
   - `agent.rs` and `consolidation.rs`: Quest-specific context, isolated permission triage and Quest memory extraction. Extracted proposals continue to use the `quest_extracted` source kind and explicit user approval.

## Extension System (Phase 2–5)

- **Common API (`same-ext-api`) & WIT (`wit/same-extension.wit`)**. Defines `ExtensionId`, `ExtensionDescriptor`, full `extension.toml` v1 `ExtensionManifest`, `CapabilityRequest`/`CapabilityGrant`, sanitized `PublicExtensionEvent`/`EventTopic`, and `DeclarativeUiTree`/`UiNode` schemas shared across Kernel, WASM runtime, and Guest SDK.
- **Event Gateway & Namespaced Storage (`same-core::event_gateway`, `same-core::extension_storage`)**. Schema v11 adds `installed_extensions`, `extension_capabilities`, `extension_kv`, `extension_settings`, and `extension_logs` alongside `extensions` and `extension_migrations`. Third-party extensions interact only through quota-enforced `ExtensionStorageHandle` namespaces and sanitized, topic/capability-filtered `EventGateway` streams (stripping message deltas and raw tool inputs/outputs).
- **WASM Sandbox Runtime & Package Manager (`same-ext-wasm`)**. Executes `kind = "wasm"` extensions via Wasmtime Component Model (`same:extension@1.0.0`, zero WASI imports) on per-extension background worker threads with fuel metering, a pausable `EpochTicker`, linear memory `StoreLimits`, payload caps, and per-extension `Faulted` isolation + manual restart. `ExtensionPackageManager` handles local dir, `.tar.gz`/`.zip`, and HTTPS/`github:` installs, `same.*` namespace protection, forbidden capability rejection, atomic updates with KV-snapshot rollback, and keep-or-delete-data uninstall. `WasmMcpBridge` registers dynamic extension MCP tools into `same-mcp::NativeToolRegistry` across both the GUI and `same mcp serve`.
- **Developer SDK & CLI (`same-ext-sdk`, `same-ext-cli`, `examples/`)**. Third-party extensions compile to `wasm32-unknown-unknown` without forking SAME, wrapped into zero-WASI Component Model `.wasm` packages via `same-ext` (`init`, `validate`, `build`, `pack`, `install`).
- **Composition & UI Shell (`same-app`)**. GUI startup and `same mcp serve` register `same-ext-quest` and `WasmMcpBridge`. `same-app` renders Native UI extensions (`app/ext/mod.rs`) and declarative GPUI trees from WASM extensions (`app/ext/wasm_ui.rs`) across Main Views, Left Sidebar, Right Panel tabs, Command Palette, Global Inbox, and **Settings → Extensions** (with explicit permission review and uninstall data dialogs).
- **Fail-Closed & Standalone Kernel Guarantee**. Disabling all extensions (including `same.quest` and all WASM extensions) keeps the Kernel, AI chat, MCP gateway, skills, memory, and workspace tools fully functional.

See [the extension design record](extensions/DESIGN.md#10-phase-35-実装結果--as-built), [Developer Guide](extensions/DEVELOPER_GUIDE.md), and [API Reference](extensions/API_REFERENCE.md).

## Autonomy & Human in Control Boundaries

| Action | Executor | Enforcement |
| --- | --- | --- |
| Dynamic task create / update / reassign / retry / cancel within approved roster & acyclic DAG | Party Leader (autonomous) or User | `same-ext-quest` (`verify_run_mutable_tx`, `resolve_approved_member_tx`, `validate_runtime_task_dag`) |
| Queue additional instructions to approved Party Members | Party Leader (autonomous) or User | `same-ext-quest` (`party_send_message`, `enqueue_member_instruction`) |
| Party Leader execution scope | Party Leader (user-configured approval mode) | `same-app` respects the session's configured approval mode and working directory across all enabled providers, while concise system prompts guide the Leader to delegate implementation/investigation/testing/review to Party Members and act directly only when needed. Former Leader sessions after handover and Quest-linked sessions while `same.quest` is disabled have Quest tools and Quest context stripped while continuing as normal chats. |
| Change Quest objective / success criteria / constraints while Running or AwaitingCompletion | **User approval required** | `same-ext-quest` (`quest_update_objective`) records an open approval question instead of mutating; outside running, invalidates prior plan approval |
| Approve execution plan / add new party member / change member permissions, role, skills, constraints | **User approval required** | `party_propose_member` & `quest_propose_plan` only create `Proposed` revisions; `approve_quest_plan` is reachable only from explicit footer buttons in `app/ext/quest/plan_review.rs` (with revision diffs & red permission-escalation warnings; bulk All Full Access requires `⋯` + inline confirmation strip and edits draft members only); Global/Board/Chat inboxes and the Command Palette open Plan Review for user approval |
| Mark Quest Completed (Quest Clear) | **User approval required** | `quest_submit_evaluation` only moves to `AwaitingCompletion`; only explicit confirmation (`complete_quest_run_with_report`) marks `Completed`, gated in the UI by live `ClearPrecheck` (unmerged/dirty worktrees, unmet criteria, open questions) enforcing exact-match two-step acknowledgement when blockers exist |
| Activate Project Memory (`Proposed` → `Active`) | **User approval required** | All AI / session / Quest consolidation outputs are persisted strictly as `Proposed` / `Pending` until approved in Settings → Memory |
| Merge isolated Git worktree, resume interrupted runs, or run destructive Quest actions (Cancel Run / Delete Quest) | **User approval required** | Explicit merge confirmation with dirty-state checks; startup recovery pauses runs without auto-restarting; Cancel Run requires inline confirmation strip (`PendingQuestConfirm`) and Quest deletion requires `⋯` → confirmation dialog |
| Disable / re-enable `same.quest` Native Extension | **User approval required** | `Settings → Extensions` (`app/extensions.rs`) requires an explicit confirmation dialog (displaying all-workspace active run/task counts) before atomically pausing runs, cancelling active sessions, and persisting `enabled = 0`; data and worktrees are never deleted, and re-enabling never auto-resumes paused runs |

## Local Data Locations

- Config: `$XDG_CONFIG_HOME/same/config.toml` (or OS equivalent)
- Database: `$XDG_DATA_HOME/same/same.db` (or OS equivalent)

## Chat Inline Extensions

The chat feed routes fenced blocks by language through registered inline
contributions. The built-in `same.generative-ui` extension handles `same-ui`
and is enabled by default. Disabling it in Settings restores ordinary fenced
code rendering for new and existing messages. The router is independent of the
provider that produced the message.

The host supplies the matching fence body, language, theme, streaming flag and
block-local state. It scopes stored state by session, message and block. Native
blocks create GPUI declarative trees on demand. The feed bounds the caches for
trees, view state and markdown, releases native render data off screen and clears
inline caches during session and extension changes. Incomplete streaming blocks
can display a partial tree with controls disabled. A rejected block can show a
local fallback while its neighbors remain usable.

The host validates action responses. A draft populates the composer and a submit
proposal requires confirmation in host UI. The generated tree cannot invoke tool
approval. Expressions and sanitized SVG run locally. The chart renderer uses
GPUI canvas for native plots, including bar and line series on a shared Y
axis. When the extension is disabled, the native MCP tool list and call
gate exclude `generative_ui_spec` even while memory tools are enabled.
