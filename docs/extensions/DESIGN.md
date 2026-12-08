# SAME Extension System — Phase 0 設計書

- **対象バージョン基準**: SAME `v0.17.0` (`aa79f75`)
- **ステータス**: Phase 0 設計（実装前レビュー用）
- **適用スコープ**: 本 Quest は **Phase 0（設計・PoC）+ Phase 1（最小スライス実装）** まで。Phase 2 以降は後続 Quest で段階実施する。
- **基本原則**: ローカルファースト・テレメトリなし・アカウント不要・Windows/macOS/Linux 対応・`t(lang, ja, en)` i18n・WCAG AA・**Human in Control** 厳守。

---

## 1. Kernel / Extension 責務分離（§3 / §10 / §11 の既存クレートへの適用）

SAME をマイクロカーネル型 AI ワークスペースへ段階移行するにあたり、**Kernel** は「複数 AI プロバイダを安全に統合実行する共通基盤」に徹し、特定の業務ワークフロー（Quest オーケストレーション等）やユーザー追加機能（ツール・ゲーム等）を **Extension** として位置づける。

### 1.1 分離の基本方針（§3 / §10）

- **分離順序は「拡張点が先、crate 分離は後」**。
  - Phase 1 では Quest コードを既存クレート内の現在位置に残し、**Extension Registry・有効/無効ゲート・contribution 登録口**を経由させる。
  - 利用例（Quest）のない汎用 API や過剰な抽象化は先行実装しない。
- **2 種類の Extension ランタイムモデル**:
  - **Official Native Extension**（例: `same.quest`）: 本体バイナリに静的リンクされる公式機能。Phase 1 で有効/無効切替とライフサイクル制御を導入し、Phase 2 で crate 物理分離を検討する。
  - **Sandboxed Extension**（例: 第三者ツール・ゲーム）: 本体再ビルドなしで導入可能なサンドボックス実行形式（WASM 第一候補、別途 `spikes/` で技術検証）。Phase 4 以降で本実装する。

### 1.2 Kernel 14 領域と既存 5 クレートへの責務マッピング（§3 / §11）

| 既存クレート | Kernel が保持する責務（常時有効・共通基盤） | Extension 側へ分離する責務（`same.quest` 等） |
| --- | --- | --- |
| `same-core` | Domain 基盤 (`Workspace`, `Project`, `Session`, `Message`, `ToolCallRecord`, `ProviderConfig`, `ProviderSession`, `AgentRun`, `ContextCheckpoint`, `SessionWorkdir`)、`ContextManager`、`worktree`、`scratch` 基盤、`EventBus`、Project/Global `memory` & セッション/プロジェクト `consolidation`、`skills`、`Storage`（SQLite 基盤＋マイグレーション）、`AppConfig` (TOML)、**Extension 管理基盤** (`ExtensionId`, `ExtensionRegistry`, 有効/無効設定、per-extension migration 管理) | `quest.rs`（Quest 状態遷移・Plan 検証・Inheritance）、`runtime.rs`（QuestRun/Party/Task/Attempt モデル）、`storage.rs` の Quest 9 テーブルと CRUD、`storage_runtime.rs` のランタイム永続化、`consolidation.rs` の `QuestConsolidationInput` / `build_quest_consolidation_prompt` / `apply_quest_consolidation_plan`、`SameEvent::Quest*`、Quest 固有の `retention` / `scratch` 処理 |
| `same-acp` | ACP v1 クライアント (`client.rs`, `protocol.rs`, `exec.rs`)、stdio NDJSON JSON-RPC 2.0、`ReadOnly` 権限分類（`mcp_same_*` のゲートウェイ委譲を含む） | **なし**（現行コードは Quest 非依存。単体テスト内の例示名のみ） |
| `same-mcp` | MCP Gateway サーバー (`same mcp serve --profile <id>`)、上流 stdio / Streamable HTTP ルーティング (`gateway.rs`, `router.rs`, `transport.rs`)、OS 資格情報管理 (`credentials.rs`)、ツール権限ルール (`permissions.rs`)、スコープ解決基盤 (`resolver.rs`)、Kernel Native MCP (`memory_*`) | `NativeMcpRole::PartyLeader` / `PartyMember`、`NativeMcpPolicy` の Quest/Task フィールド、`native.rs` の Quest/Party/Task 15 ツール、`McpScope::Quest` の解決分岐 |
| `same-agent` | `AgentManager`、プロバイダアダプタ (`claude.rs`, `codex.rs`, `grok.rs`, `acp_profile.rs`, `adapters.rs`)、並列実行・重複ガード・`ReadOnly` 制御・コンテキストハンドオフ、承認/質問ルーティング (`permissions.rs`)、diff・モデル探索・クオータ・トークン統計・Skills 同期・CLI 更新管理、汎用 one-shot 実行器 (`run_isolated_oneshot`)、セッション/プロジェクト Memory 統合 | `PromptMcpContext` 内の Quest/Party/Task 専用フィールド群、`consolidation.rs` の `consolidate_quest` および `triage_member_permission`（Leader 権限一次判定） |
| `same-app` | GPUI UI Shell（タイトルバー、サイドバー/アイコンレール、チャット画面 `chat_ui.rs`、設定画面、通知、アップデータ `updater.rs`、テーマ/i18n/レスポンシブ）、Global Inbox シェル（ナビゲーション専用）、Command Palette シェル（ナビゲーション専用）、MCP/Memory/Skills/Usage/Archive 設定画面、**Settings → Extensions 管理画面** | `app/quest.rs`（Chat Quest ストリップ・Leader 実行ポリシー）、`app/plan_review.rs`、`app/quest_board.rs`（Kanban/DAG/Timeline/Artifacts/Party/Clear モーダル）、`app/runtime.rs`（Quest 実行オーケストレータ・Leader/Member 配信・worktree マージ UI）、`app/global_inbox.rs` の `QuestDigest` と Quest 種別、`app/command_palette.rs` の Quest コマンド、`app/nav.rs` の `Chat \| Board` 切替と Quest リスト、`app/retention.rs` の Quest アーカイブ UI |

---

## 2. Quest 結合インベントリ（実コード `file:line` 根拠）

`v0.17.0` (`aa79f75`) 時点の全クレートを調査し、Quest が Kernel に直接結合している箇所を網羅的に記録する。

### 2.1 SQLite スキーマ・外部キー・マイグレーション (`same-core`)

1. **`sessions.quest_id` 外部キー & モデルフィールド**
   - `crates/same-core/src/storage.rs:106` — `sessions` テーブル定義に `quest_id TEXT REFERENCES quests(id) ON DELETE SET NULL` が直接記述されている。
   - `crates/same-core/src/models.rs:219` — `Session.quest_id: Option<String>`。
   - `crates/same-core/src/storage.rs:596` — 逆方向参照として `party_members.session_id TEXT REFERENCES sessions(id) ON DELETE SET NULL`。
2. **`Storage::migrate()` 内の Quest 9 テーブル（および `ALTER TABLE`）**
   - `crates/same-core/src/storage.rs:67` — `fn migrate(&self) -> Result<()>` 内に以下 9 テーブルが Kernel テーブルと同一の `PRAGMA user_version` 系列（v1〜v7）で混在している。
     1. `quests` — `crates/same-core/src/storage.rs:91-101`（初期スキーマ。v5 `:515`、v7 `:693-708`、retention `:755-756` で `ALTER TABLE quests ADD COLUMN`）
     2. `quest_plans` — `crates/same-core/src/storage.rs:520-536` (`user_version = 5`)
     3. `quest_questions` — `crates/same-core/src/storage.rs:538-551` (`user_version = 5`)
     4. `quest_runs` — `crates/same-core/src/storage.rs:565-581` (`user_version = 6`、v7 `:709-723` で `ALTER TABLE`)
     5. `party_members` — `crates/same-core/src/storage.rs:583-611` (`user_version = 6`)
     6. `quest_tasks` — `crates/same-core/src/storage.rs:613-641` (`user_version = 6`)
     7. `task_attempts` — `crates/same-core/src/storage.rs:643-666` (`user_version = 6`)
     8. `quest_leader_events` — `crates/same-core/src/storage.rs:668-681` (`user_version = 6`)
     9. `quest_member_instructions` — `crates/same-core/src/storage.rs:729-743` (`user_version = 7`)
3. **Quest 永続化・起動時リカバリメソッド群**
   - `crates/same-core/src/storage.rs:938-995` — データディレクトリ移動時の scratch パス張り替えで `sessions.quest_id` と `party_members.workdir_path` を直接参照。
   - `crates/same-core/src/storage.rs:1080-1460+` — Quest CRUD / Inheritance クエリが `Storage` に直接実装されている。
   - `crates/same-core/src/storage_runtime.rs:19-2480+` — `QuestRun` / `PartyMemberRuntime` / `QuestTaskRuntime` / `TaskAttempt` / `LeaderEvent` / `MemberInstruction` のトランザクション操作、および `recover_interrupted_runs_on_startup()` (`:2428`) / `recover_interrupted_runs_detailed()` (`:2440`)。

### 2.2 イベントバス (`same-core`)

- `crates/same-core/src/events.rs:9-210` — `pub enum SameEvent` に Quest 専用 6 バリアントがハードコードされている:
  - `QuestUpdated { quest_id, project_id }` (`:183-186`)
  - `QuestPlanProposed { quest_id, plan_id, revision }` (`:187-191`)
  - `QuestPlanApproved { quest_id, plan_id, revision }` (`:192-196`)
  - `QuestQuestionAdded { quest_id, question_id }` (`:197-200`)
  - `QuestRunUpdated { quest_id, run_id }` (`:201-204`)
  - `QuestTaskUpdated { quest_id, run_id, task_id }` (`:205-209`)

### 2.3 Native MCP ツール・ポリシー・スコープ解決 (`same-core` / `same-mcp`)

- `crates/same-core/src/mcp.rs:101,111,120` — `McpScope::Quest` バリアント。
- `crates/same-mcp/src/resolver.rs:19,33,126,146-148,225,240` — `McpResolutionContext.quest_id` / `allow_quest_planning_mutations` と `Global -> Workspace -> Project -> Quest -> Session` の解決連鎖。
- `crates/same-mcp/src/native.rs:29-34` — `NativeMcpRole` (`StandardSession`, `PartyLeader`, `PartyMember`)。
- `crates/same-mcp/src/native.rs:52-84` — `NativeMcpPolicy` に `quest_id`, `role`, `allow_quest_mutations_in_read_only`, `task_id`, `attempt_id`, `allow_task_reporting_in_read_only` が直書き。
- `crates/same-mcp/src/native.rs:116-149` — `has_quest_tools()`, `can_mutate_quest()`, `has_task_tools()`, `can_report_task()`, `has_any_tools()`。
- `crates/same-mcp/src/native.rs:152-176` — `is_native_tool_name()` の静的 `matches!` に 15 個の Quest/Party/Task ツール名が列挙。
- `crates/same-mcp/src/native.rs:350-750` — `list_native_tools()` が `has_quest_tools()` / `has_task_tools()` でツール定義を静的に追加。
- `crates/same-mcp/src/native.rs:1241-2690` — `call_native_tool()` の巨大な静的 `match`:
  - Party Leader 11 ツール: `quest_get` (`:1241`), `quest_update_objective` (`:1318`), `quest_propose_plan` (`:1460`), `quest_request_input` (`:1571`), `quest_submit_evaluation` (`:1635`), `party_get_status` (`:1704`), `task_create` (`:1927`), `task_update` (`:2059`), `task_cancel` (`:2198`), `party_send_message` (`:2267`), `party_propose_member` (`:2357`)
  - Party Member 4 ツール: `task_get` (`:2465`), `task_report_progress` (`:2538`), `task_complete` (`:2584`), `task_report_blocked` (`:2636`)
- なお `crates/same-acp/src/client.rs:855-910` (`classify_read_only_permission`) は `mcp_same_*` / `mcp__same__*` / `same__*` のプレフィックスのみを見て `same mcp serve` に認可を委譲しており、Quest ツール名への実行時依存はない。

### 2.4 Agent Runtime・Prompt コンテキスト・Memory 統合・Leader Triage (`same-agent` / `same-core`)

- **`PromptMcpContext`**:
  - `crates/same-agent/src/mcp.rs:24-46` — `quest_id`, `native_role`, `allow_quest_planning_mutations`, `task_id`, `attempt_id`, `allow_task_reporting_in_read_only` を保持。
  - `crates/same-agent/src/mcp.rs:213-225` — `prepare_mcp_delivery()` が上記フィールドを `McpResolutionContext` へ転記。
  - `same-app` 側の構築箇所は 5 箇所: `crates/same-app/src/app.rs:5922`（Chat/Leader）、`crates/same-app/src/app/runtime.rs:1846,2182,3216,3446`（Member/Leader ランタイム配信）。
- **`consolidation.rs` の `consolidate_quest` & Leader Permission Triage**:
  - `crates/same-core/src/memory.rs:147,156,164` — `MemorySourceKind::QuestExtracted`。
  - `crates/same-core/src/consolidation.rs:129-137,289-535,725-738` — `QuestConsolidationInput`, `build_quest_consolidation_prompt`, `apply_quest_consolidation_plan`。
  - `crates/same-agent/src/consolidation.rs:30,307-440` — `ConsolidationOutcome.quest_id`, `consolidate_quest()`。
  - `crates/same-agent/src/consolidation.rs:779-920` — `LeaderPermissionTriageDecision`, `LeaderPermissionTriageInput`, `build_leader_permission_triage_prompt`, `parse_leader_triage_output`, `triage_member_permission()`。

### 2.5 Retention / Scratch (`same-core` / `same-app`)

- `crates/same-core/src/retention.rs:29-36` — 実行中 Run・アクティブ Attempt・worktree を持つ Quest を自動アーカイブ対象から除外する SQL ガード。
- `crates/same-core/src/retention.rs:120-235` — `sweep_retention()` で完了済み Quest とその配下セッションをアーカイブ、`quest_id IS NULL` の通常セッションを別途処理。
- `crates/same-core/src/retention.rs:275-432` — `restore_quest()`, `delete_archived_quest()`, `set_quest_pinned()`, `quest_session_ids()`、および単体セッション復元時に親 Quest も復元する処理 (`:359-375`)。
- `crates/same-core/src/scratch.rs:22-48` — `scratch_quest_dir(root, quest_id)` (`<root>/quests/<quest_id>`) と `scratch_workdir(root, session_id, quest_id)`。
- `crates/same-app/src/app/retention.rs:139-254,447-552,684-850` — アーカイブ UI (`ArchivedKind::Quest`)、復元、削除時の scratch フォルダ掃除、通知文言。

### 2.6 `same-app` の閉じた Enum・`handle_same_event` フック・起動時リカバリ

1. **閉じた Enum 群**:
   - `MainView` — `crates/same-app/src/app.rs:590-594` (`Chat`, `QuestBoard`, `Settings`)。描画ディスパッチは `app.rs:13321`。
   - `SettingsSection` — `crates/same-app/src/app.rs:598-608` (`General`, `Appearance`, `Providers`, `Memory`, `Mcp`, `Skills`, `Usage`, `Archive`, `About`)。`SettingsGroup::Connections` (`:627`) に `Extensions` を追加する余地がある。
   - `PaletteCommand` — `crates/same-app/src/app/command_palette.rs:13-24` (`OpenBoard`, `BackToChat`, `BoardTab(QuestBoardTab)`, `QuestPrimary(QuestPrimaryAction)`, `ReviewPlan` が Quest 固有。`PaletteContext` `:36-43` も Quest 状態フィールドを直持ち)。
   - `InboxKind` — `crates/same-app/src/app/global_inbox.rs:171-182` (`Worktree`, `Quota`, `PlanApproval`, `Completion`, `Question`, `Recovery`, `Triage` が Quest 由来。`QuestDigest` `:25-44` と `app.rs:718` のキャッシュに依存)。
2. **`handle_same_event` フック群** (`crates/same-app/src/app.rs:4297`):
   - `ToolCallStarted` (`:4475-4493`) / `ToolCallUpdated` (`:4498-4545`) — `runtime::is_quest_live_refresh_tool` (`app/runtime.rs:32-45`) / `is_dynamic_runtime_dispatch_tool` (`app/runtime.rs:49-54`) に一致したら `on_leader_dynamic_runtime_tool_completed()` または `refresh_quest_state_for_session()` を実行。
   - `ApprovalRequested` (`:4563`) — `try_handle_quest_member_permission(&request, cx)` が Party Member の権限要求をインターセプトし Leader triage へ回す。
   - `ApprovalWithdrawn` (`:4628`) — `self.quest_ui.triaging_permissions.remove(&request_id)`。
   - `SessionCompleted` (`:4710-4717`), `SessionCancelled` (`:4721-4728`), `SessionFailed` (`:4753-4763`) — `on_quest_runtime_session_finished()` と `refresh_quest_state_for_quest()`。
   - `SameEvent::QuestUpdated | QuestPlanProposed | QuestPlanApproved | QuestQuestionAdded | QuestRunUpdated | QuestTaskUpdated` (`:4822-4829`) — `refresh_quest_state_for_quest(&quest_id)`。
3. **起動時リカバリ & UI 実行ポリシー**:
   - `crates/same-app/src/app.rs:984` — アプリ起動時に `storage.recover_interrupted_runs_detailed()` を無条件呼び出し、`apply_startup_recovery_report()` (`app/runtime.rs:152-186`) で通知とバナーを表示。
   - `crates/same-app/src/app/quest.rs:194,245,407` — `resolve_chat_session_execution_policy()`（Party Leader の Read Only 固定）、`leader_runtime_execution_policy()`、`PendingQuestConfirm`。
   - `crates/same-app/src/app/nav.rs:108-140` — タイトルバーの `Chat | Board` スイッチおよびサイドバーの Quest グループ描画。

---

## 3. Phase 1 最小拡張点設計と無効化・再有効化ライフサイクル

### 3.1 Phase 1 スコープ境界（やること / やらないこと）

| 区分 | 内容 |
| --- | --- |
| **Phase 1 でやること（最小スライス）** | 1. `same-core` に最小の Extension Registry 基盤を追加（`ExtensionId`, `ExtensionKind::Native`, `ExtensionDescriptor`, `ExtensionContribution` 宣言、`ExtensionState`, `AppConfig.extensions` による有効/無効永続化）。<br>2. 公式 Native Extension として `same.quest` をレジストリへ登録（デフォルト有効）。<br>3. `extension_migrations` メタテーブルを導入し、per-extension migration の枠組みを用意（既存 Quest 9 テーブルは初期記録のみ行い、既存 DB スキーマ・データは変更しない）。<br>4. Quest の全入口（UI Shell / `MainView` / `nav` / `global_inbox` / `command_palette` / `handle_same_event` / 起動時リカバリ / `PromptMcpContext` / `same-mcp` サーバー側ゲート / `retention`）を `is_extension_enabled("same.quest")` ゲート経由にする。<br>5. Settings → **Extensions** セクションを追加し、`same.quest` の有効/無効切替 UI（無効化時は明示的確認ダイアログ必須、`t(lang, ja, en)`・WCAG AA 準拠）を提供。<br>6. 無効化時の実行中 Run 安全一時停止・バックグラウンド処理停止・データ非削除・再有効化時の復帰を実装し、ユニット/統合テストで検証。 |
| **Phase 1 でやらないこと（対象外・後続 Quest）** | - Quest コードの別 crate（`same-ext-quest` 等）への物理分離。<br>- `sessions.quest_id` 外部キーの撤去や Quest 9 テーブルのデータマイグレーション/テーブル名変更。<br>- `MainView` / `SettingsSection` / `PaletteCommand` / `InboxKind` の動的プラグイン trait 化や動的 UI レンダリングエンジン。<br>- WASM ランタイムの本実装・第三者 Extension の読み込み/実行・ゲーム実装・マーケットプレイス/配布・SDK/CLI。<br>- `EventBus` の汎用トピック/JSON 化や Event Gateway 構築。<br>- 利用例（Quest）のない汎用 Extension API の先行実装。 |

### 3.2 Phase 1 最小拡張点設計（`same-core` / `same-mcp` / `same-app`）

#### (a) Extension 識別子・レジストリ・設定永続化 (`same-core::extensions`)

```rust
pub const QUEST_EXTENSION_ID: &str = "same.quest";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionKind {
    /// 本体バイナリに組み込まれた公式 Native Extension
    Native,
    // Phase 4+: SandboxedWasm
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionDescriptor {
    pub id: String,              // 例: "same.quest"
    pub name_ja: String,
    pub name_en: String,
    pub description_ja: String,
    pub description_en: String,
    pub version: String,         // SAME 本体バージョンと同期
    pub kind: ExtensionKind,
    pub default_enabled: bool,
    pub contributions: Vec<ExtensionContribution>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ExtensionContribution {
    MainView { id: String },           // 例: "quest_board"
    ChatStrip { id: String },          // 例: "quest_strip"
    GlobalInboxSource { id: String },  // 例: "quest_digest"（ナビゲーション専用）
    CommandPaletteGroup { id: String },// 例: "quest_commands"（ナビゲーション専用）
    NativeMcpToolGroup { id: String }, // 例: "quest_party_tools"
    EventHooks { id: String },         // 例: "quest_runtime_hooks"
    StorageMigrations { id: String },  // 例: "quest_schema"
}
```

- **有効/無効の永続化（`config.toml`）**:
  - `AppConfig` (`crates/same-core/src/config.rs:122`) に `#[serde(default)] pub extensions: BTreeMap<String, ExtensionUserConfig>` を追加する。
  - `ExtensionUserConfig { pub enabled: bool }`。キー未存在時は `descriptor.default_enabled`（`same.quest` は `true`）を採用するため、既存ユーザーの `config.toml` との後方互換性を 100% 維持する。
- **有効判定 API**:
  - `ExtensionRegistry::is_enabled(&self, id: &str, config: &AppConfig) -> bool`
  - `ExtensionRegistry::list(&self, config: &AppConfig) -> Vec<ExtensionView>`（Settings → Extensions 一覧描画および contribution 列挙に使用）。
  - `ExtensionRegistry::active_contributions(&self, config: &AppConfig) -> Vec<(&str, &ExtensionContribution)>`（UI Shell や MCP Resolver が「現在有効な contribution」を列挙する単一の真実の源）。

#### (b) Per-Extension Migration の枠組み（`same-core::storage`）

- Kernel の `Storage::migrate()` に軽量なメタテーブルを追加する（既存 `PRAGMA user_version` は 7 → 8 へ単調増加）:
  ```sql
  CREATE TABLE IF NOT EXISTS extension_migrations (
      extension_id TEXT NOT NULL,
      version INTEGER NOT NULL,
      applied_at TEXT NOT NULL,
      PRIMARY KEY (extension_id, version)
  );
  ```
- **Phase 1 での運用ルール**:
  - 既存の Quest 9 テーブル（`quests` 〜 `quest_member_instructions`）はすでに全既存 DB に存在し、`sessions.quest_id` FK が張られているため、**Phase 1 ではテーブル作成・削除を行わない**。
  - 初回起動時に `same.quest` が既存テーブル群を所有していることを `extension_migrations (extension_id='same.quest', version=1)` として記録する。
  - 将来 `same.quest` がスキーマ追加を行う際は `PRAGMA user_version` を増やさず、`ExtensionMigrationRunner` 経由で `extension_migrations` を進める。
  - **重要**: `same.quest` を無効化しても `DROP TABLE` や行削除は**絶対に実行しない**。

#### (c) MCP Gateway 側の二重防御（`same-agent` / `same-mcp`）

- UI 側（`same-app`）が `PromptMcpContext` を組み立てる際、`!self.is_quest_enabled()` ならば `quest_id: None`, `native_role: NativeMcpRole::StandardSession`, `allow_quest_planning_mutations: false`, `task_id: None`, `attempt_id: None`, `allow_task_reporting_in_read_only: false` を強制する。
- さらにサーバー側防御として、`same-mcp` の `NativeMcpPolicy`（SQLite `mcp_profiles` に保存されるスナップショット）に `quest_extension_enabled: bool`（デフォルト `true` で後方互換）または `disabled_extensions: Vec<String>` を持たせ、`has_quest_tools()` / `has_task_tools()` / `call_native_tool()` の冒頭で `same.quest` 無効時は即座にツール非公開・呼び出し拒否する。これにより、仮に古いプロファイルが残っていてもサーバー側境界が破られない。

---

### 3.3 `same.quest` 無効化・再有効化ライフサイクル（データ保護・リカバリ方針）

#### (1) 無効化時の Human in Control 確認ゲート

Quest の無効化は実行中オーケストレーションの停止を伴うため、**Cancel Run / Quest 削除と同等の明示的確認ダイアログ（または確認ストリップ）を必須**とする。

- 確認ダイアログに表示する情報（日英 `t(lang, ja, en)`）:
  1. 実行中の Quest Run 件数および稼働中の Party Member タスク数（0 件でない場合は警告色で明示）。
  2. 実行中の Run は**安全に一時停止（Paused）**され、稼働中セッションにキャンセル信号が送られること。
  3. **既存の Quest データ・履歴・セッション・Git worktree は一切削除されない**こと。
  4. いつでも Settings → Extensions から再有効化でき、一時停止された Run を手動で再開できること。
- 確認ボタンが明示的に押されるまで状態を変更しない。

#### (2) 無効化シーケンス（停止の厳密な順序）

1. **実行中 Run の安全一時停止（全プロジェクト横断）**:
   - DB から `status IN ('running', 'pausing')` の全 `quest_runs` を取得する。
   - 各 Run に対して既存の `request_pause_quest_run_with_active_sessions()` と `cancel_sessions_async()` を呼び出し、稼働中の Party Member / Leader ターンを停止し、Run を `Paused`（またはキャンセル完了待ちの `Pausing` → `Paused`）へ安全に遷移させる。
   - 進行中の Leader permission triage (`self.quest_ui.triaging_permissions`) をクリアし、未応答の権限要求がある場合は自動承認せず既存のキャンセル/安全側処理に委ねる（**絶対に自動承認しない**）。
   - `worktree` や `scratch/quests/<quest_id>` は**削除しない**。
2. **設定永続化**:
   - `config.extensions["same.quest"].enabled = false` を `config.toml` へアトミック保存する。
3. **UI Shell の安全フォールバック**:
   - `self.active_view == MainView::QuestBoard` の場合は即座に `MainView::Chat` へ遷移し、Plan Review / Quest Clear 等の Quest 系モーダル・オーバーレイを閉じる。
   - `selected_quest_filter` を `None` にリセットする。
   - タイトルバーの `Chat | Board` スイッチ、サイドバーの Quest グループ、Chat 画面の 32px Quest ストリップ、Global Inbox の Quest 由来エントリ、Command Palette の Quest コマンドを非表示にする。
   - **既存セッションの保護**: `sessions.quest_id` が設定されていた既存セッションも、通常 Chat セッションとして一覧表示・閲覧・会話継続が可能とする。ただし無効化中は `is_party_leader = false`（`StandardSession`）として扱い、Quest MCP ツールは公開しない。
4. **バックグラウンド処理のゲート停止**:
   - `handle_same_event` の全 Quest フック（`ToolCallStarted/Updated` の Quest リフレッシュ/動的ディスパッチ、`ApprovalRequested` の `try_handle_quest_member_permission`、`SessionCompleted/Cancelled/Failed` の `on_quest_runtime_session_finished`、`SameEvent::Quest*`）をゲートでスキップする。
   - `dispatch_ready_quest_tasks`、`deliver_pending_leader_events`、`deliver_pending_member_instructions`、`refresh_quest_digests` は `same.quest` 無効時に no-op とする。
   - **Retention の扱い**: `same.quest` 無効中は `sweep_retention()` で Quest の新規自動アーカイブを行わない（誤ってユーザーの知らない間に Quest が隠れるのを防ぐ）。Archive 設定画面の既存アーカイブ済み Quest も無効化中は非表示とし、再有効化時に復元可能とする。

#### (3) 起動時リカバリ方針（Startup Recovery Policy）

`crates/same-app/src/app.rs:984` の `storage.recover_interrupted_runs_detailed()` について、起動時の `same.quest` 有効状態に応じて以下のように厳格に振る舞いを分ける:

| 起動時の `same.quest` 状態 | DB リカバリ (`recover_interrupted_runs_detailed`) | UI 通知・バナー・自動再開 |
| --- | --- | --- |
| **有効 (`true`)** | 従来通り実行（`Running` / `Pausing` を `Paused` へ遷移し、中断タスクの retry 回数を消費せずに復元） | 従来通り `apply_startup_recovery_report()` で通知・バナーを表示。**自動再開はしない**（ユーザー明示操作のみ）。 |
| **無効 (`false`)** | **無音で実行する（DB 整合性保護）**。プロセス強制終了等で `running` のまま残留した Run/Attempt を DB 上で `paused` / `interrupted` へ正規化し、データ破損や幽霊実行状態を防ぐ。 | `apply_startup_recovery_report()` のトースト・バナー・Global Inbox 通知は**出さない**（ログのみ記録）。自動再開もしない。 |

#### (4) 再有効化シーケンス

1. Settings → Extensions で `same.quest` を有効化し、`config.toml` へ保存する。
2. UI Shell（`Chat | Board`、サイドバー Quest、Chat Quest ストリップ、Global Inbox、Command Palette）とイベントフックを即座に復帰させ、`refresh_quest_digests()` と `refresh_active_quest_state()` を実行する。
3. 保存されていた Quest・Plan・Task・`sessions.quest_id` 関連性・Git worktree はそのまま復元される。
4. `Paused` 状態の Run が存在する場合、「一時停止中の Quest Run が N 件あります」と情報通知のみ表示し、**決して自動再開しない**（Human in Control）。

---

## 4. セキュリティ / Capability モデル案（§15）

第三者 Sandboxed Extension（Phase 4+）を見据えつつ、Phase 1 の Native Extension にも一貫適用できるセキュリティ境界を定義する。

### 4.1 Capability 権限テーブル（§15）

| Capability ID | 対象操作 | リスク | デフォルト | Native (`same.*`) | Sandboxed (WASM) | ユーザー承認要件 |
| --- | --- | --- | --- | --- | --- | --- |
| `ui.view` | メインビュー / パネル描画の登録 | Low | 拒否 | 許可（Manifest 宣言） | 宣言的 UI / 制限 Canvas のみ | インストール時に提示 |
| `ui.navigation` | Command Palette / Global Inbox への**ナビゲーション専用**エントリ登録 | Low | 拒否 | 許可 | 許可（Kernel がナビゲーションのみ実行） | インストール時に提示 |
| `storage.extension_kv` | 自 Extension 専用名前空間の KV / SQLite 読み書き | Low | 拒否 | 許可 | 許可（クォータ制限付き） | インストール時に提示 |
| `events.subscribe` | 許可された Kernel イベント（サニタイズ済み）の購読 | Medium | 拒否 | 許可 | ホワイトリスト指定のみ | インストール時に明示同意 |
| `mcp.tools.provide` | 自 Extension 名前空間の MCP ツール提供 | Medium | 拒否 | 許可 | 許可（`ext__<id>__*` 強制） | インストール時に明示同意 |
| `sessions.read_metadata` | セッション一覧・タイトル等のメタデータ参照（本文除く） | Medium | 拒否 | 許可 | プロジェクトスコープ限定で審査 | インストール時に明示同意 |
| `sessions.prompt` | Agent Runtime 経由でのプロンプト実行要求 | High | 拒否 | 許可（承認ポリシー強制） | 原則禁止（将来は都度ユーザー確認） | 明示許可＋実行時ゲート |
| `fs.workspace_read` | アクティブプロジェクト配下の読み取り | High | 拒否 | 許可（既存承認/ReadOnly 準拠） | 明示スコープ・読み取り専用のみ | 明示同意必須 |
| `fs.workspace_write` | プロジェクトファイル変更 / worktree 操作 | Critical | 拒否 | 承認済みメンバー経由のみ | **禁止**（Agent 承認フロー経由のみ） | Human in Control ゲート必須 |
| `process.exec` | 任意プロセス・シェル起動 | Critical | 拒否 | **禁止**（Agent Runtime 経由のみ） | **完全禁止** | — |
| `network.egress` | 外部ネットワーク通信 | Critical | 拒否 | **禁止**（ローカルファースト原則） | **デフォルト完全禁止**（明示オプトイン＋ドメイン許可リスト） | インストール時・変更時に明示確認 |
| `secrets.read` | OS 資格情報ストア（MCP トークン等）の読み取り | Critical | 拒否 | **禁止**（`same-mcp` 専管） | **完全禁止** | — |

### 4.2 ID なりすまし（ID Spoofing）対策

1. **予約名前空間の強制**: `same.*` プレフィックスは本体バイナリに組み込まれた公式 Native Extension にのみ許可する。外部ディレクトリ（`$XDG_DATA_HOME/same/extensions/`）から読み込んだ Manifest が `same.*` を名乗った場合、ローダーが即座に拒否する。
2. **呼び出し元 ID の Kernel 注入**: Extension がストレージアクセス・イベント発行・MCP ツール登録・Inbox 項目生成を行う際、Extension 自身の申告値ではなく **Kernel がロード時に割り当てた不変の `ExtensionId` ハンドル**を強制付与する（現行 `same-mcp/src/native.rs` の `NativeMcpPolicy` が `project_id`/`quest_id`/`session_id` をサーバー側バインドしている設計を踏襲）。
3. **ツール名・イベント名の強制名前空間化**:
   - 公式 Native (`same.quest`): 既存の 15 ツール名は後方互換のため維持。
   - 第三者 Extension: MCP ツールは `ext__<sanitized_ext_id>__<tool_name>`、イベントは `ext.<ext_id>.<event_name>` に Kernel が強制プレフィックスし、Kernel 組み込み名（`memory_*`, `quest_*`, `task_*`, `party_*`）との衝突・乗っ取りを不可能にする。
4. **改ざん検知（Phase 4+）**: インストール時に `extension.toml` とバイナリ（`.wasm`）の SHA-256 をローカル DB に記録し、起動時に検証する。

### 4.3 リソース制限（Sandboxed Extension 向け基準）

ローカルワークスペースの応答性（GPUI のフレームレート）と安定性を守るため、WASM 等の Sandboxed Extension には以下の上限を Kernel で強制する（値は Phase 4 PoC 結果に基づき最終調整）:

- **UI スレッド非ブロック**: すべての Extension 実行は専用バックグラウンドスレッド/Tokio プールで行い、GPUI メインスレッドを絶対にブロックしない。
- **CPU / 実行時間**: Wasmtime の **fuel（命令数上限）** + **epoch interruption（wall-clock タイムアウト: 1 ハンドラ呼び出し最大 5 秒、UI フレーム更新は 8ms 以内）**。
- **メモリ上限**: インスタンスあたりリニアメモリ最大 **64 MiB**（ゲーム等の描画系でも明示オプトイン上限 128 MiB）。
- **ストレージクォータ**: Extension 専用 KV/DB 上限 **32 MiB**。
- **イベント / 通知レート制限**: 1 秒あたりイベント発行最大 60 件、Inbox/OS 通知はバースト抑制（例: 10 秒あたり最大 3 件）。
- **同時実行・クラッシュ隔離**: Extension がパニック/トラップしても Kernel および他 Extension を落とさず、当該 Extension のみを `Faulted` 状態へ遷移させユーザーに通知する。

### 4.4 Inbox / Approval 非委譲と Human in Control 整合性

SAME の最重要不変原則である **Human in Control** との完全な整合性を保つため、以下をアーキテクチャ上の不変制約とする:

1. **承認権限の完全非委譲**: ツール実行承認 (`ApprovalRequested`)、プラン承認 (`approve_quest_plan`)、メンバー追加・権限拡大 (`All Full Access`)、Quest Clear (`complete_quest_run_with_report`)、Project Memory の Active 化、Git worktree マージの承認判定は **Kernel（およびユーザーの明示操作）のみ**が実行できる。Extension に対して「承認を確定する API」は一切公開しない。
2. **Inbox / Command Palette はナビゲーション専用**: Extension が Global Inbox や Command Palette に登録できるアクションは**「特定の画面・タブ・セッションへ移動する（Navigate）」のみ**。ワンクリック承認や暗黙の破壊的操作を登録・実行することは型レベルおよびランタイムレベルで禁止する。
3. **破壊的操作・無効化の明示確認**: Extension の無効化（特に `same.quest`）・アンインストール・権限昇格（Manifest 更新で新規 Capability が増えた場合）は、すべて明示的な確認ダイアログを必須とする。
4. **既存 Quest 安全境界の完全維持**: Phase 1 導入後も Party Leader の Read Only（委譲専任）固定、`NativeMcpPolicy` のプロジェクト/セッション/タスク境界、startup recovery の非自動再開は一切緩和しない。

---

## 5. Manifest (`extension.toml`) 仕様案と Extension ID 名前空間ルール

### 5.1 Extension ID 名前空間ルール

- **構文規則**: `^[a-z][a-z0-9-]{1,31}(\.[a-z][a-z0-9-]{1,31}){1,3}$`
  - 小文字 ASCII 英数字・ハイフン `-`・ドット `.` のみ許可（大文字・空白・パス区切り `/` `\`・`..` を禁止）。
  - 全長 5〜64 文字、最低 2 セグメント（`<namespace>.<name>`）。
- **名前空間の予約**:
  - `same.*` — SAME 公式ビルトイン / Native Extension 専用（例: `same.quest`）。第三者ローダーでは拒否。
  - `local.*` — ユーザーがローカル開発・テスト用に配置する未公開 Extension 用（例: `local.my-game`）。
  - `<publisher>.<name>` / reverse-DNS（例: `alice.pomodoro`, `dev.example.tetris`）— コミュニティ/第三者 Extension 用。
- **一意性**: 同一 `id` の重複ロードは禁止（公式 `same.*` > ローカル配置の優先順位ではなく、衝突時はエラーとしてロード拒否しユーザーへ通知）。

### 5.2 Manifest (`extension.toml`) ドラフト仕様

Phase 1 の公式 Native Extension はコード内静的定義から同じ構造体を生成し、Phase 4 以降の第三者 Extension はパッケージ直下の `extension.toml` から読み込む。

```toml
schema_version = 1

[extension]
id = "same.quest"                  # 必須: 名前空間ルール準拠
version = "0.17.0"                 # 必須: SemVer
kind = "native"                    # "native" | "wasm" (Phase 4+)
license = "MIT OR Apache-2.0"      # 任意
authors = ["SAME Contributors"]    # 任意

[extension.name]
ja = "クエスト"
en = "Quest"

[extension.description]
ja = "Party Leader と Party Member による自律タスク実行・計画承認・ワークツリー管理"
en = "Autonomous multi-agent task orchestration with plan approval and worktree management"

[compatibility]
same_min = "0.18.0"                # 必須: 対応する最小 SAME Kernel バージョン
same_max = "1.0.0"                 # 任意: 上限（破壊的 API 変更時の安全停止用）

[runtime]
# kind = "wasm" の場合のみ使用 (Phase 4+)
# entrypoint = "extension.wasm"
# wit_world = "same:extension/workspace-ext@0.1.0"
# memory_limit_mb = 64
# timeout_ms = 5000

[capabilities]
# 要求する権限を明示宣言（未宣言の Capability は Kernel が拒否）
required = [
    "ui.view",
    "ui.navigation",
    "storage.extension_kv",
    "events.subscribe",
    "mcp.tools.provide",
]
optional = []

[contributions]
# 静的に宣言される拡張ポイント（未ロード時でも Settings で一覧・検証可能）
main_views = ["quest_board"]
chat_strips = ["quest_strip"]
inbox_sources = ["quest_digest"]          # ナビゲーション専用
command_groups = ["quest_commands"]       # ナビゲーション専用
mcp_tool_groups = ["quest_party_tools"]
event_hooks = ["quest_runtime_hooks"]
```

---

## 6. Phase 2 以降の段階的ロードマップ

各 Phase は独立した Quest として計画・ユーザー承認を経て進める。各段階で 3OS CI ビルド/テスト通過と既存データ互換性を維持する。

| Phase | 目標 | 主な内容・技術課題 | 完了条件（出口基準） |
| --- | --- | --- | --- |
| **Phase 0（本 Quest 前半）** | 設計と技術検証 | 本設計書 (`docs/extensions/DESIGN.md`)、WASM ランタイム PoC (`spikes/`、ワークスペース外)、3OS CI 整備。 | 設計合意・PoC 評価結果の文書化・3OS CI 稼働。 |
| **Phase 1（本 Quest 後半）** | 最小拡張点と `same.quest` 有効/無効化 | `same-core::extensions` レジストリ、`extension_migrations`、全 Quest 入口への有効ゲート、Settings → Extensions UI、無効化時の安全一時停止/データ保護/起動時リカバリ。 | `same.quest` の ON/OFF 切替が安全に動作し、既存 Quest 統合テスト全通過・データ非破壊。 |
| **Phase 2** | Quest の crate 物理分離とデータ境界整理 | `crates/same-ext-quest`（および UI 側分離）を切り出し。`same-core` / `same-mcp` / `same-agent` から Quest 固有型・ツール・プロンプトを移動。`sessions.quest_id` の扱い整理（疎結合リンクまたは拡張リンクテーブルへの無停止マイグレーション検証）。UI 登録口（`MainView` / `SettingsSection` / `PaletteCommand` / `InboxKind`）を enum 直書きから登録テーブルへ段階移行。 | `same-core` / `same-mcp` / `same-agent` に Quest 固有シンボルが残らない。既存 DB の無停止移行テスト通過。 |
| **Phase 3** | Event Gateway & Storage Namespace | `SameEvent` のうち外部公開可能なイベントをサニタイズ・トピック化し、購読フィルタ・レート制限を備えた Event Gateway を導入。Extension 単位の隔離ストレージ（専用 SQLite ファイルまたはプレフィックス付き KV）を実装。 | Native Extension が Kernel 内部構造体へ直接アクセスせず、Event Gateway と Storage API のみで動作。 |
| **Phase 4** | Sandboxed Extension Runtime (WASM) | Phase 0 PoC の結果を踏まえ、Wasmtime Component Model + WIT ベースのホストランタイムを実装。Manifest ローダー、Capability 承認 UI、fuel/epoch/メモリ制限、クラッシュ隔離を導入。 | 本体再ビルドなしでローカル `.wasm` Extension をロード・有効化・無効化・アンインストール可能。 |
| **Phase 5** | 第三者事例（ゲーム等）・SDK/CLI・ローカル配布 | サンプル Sandboxed Extension（例: 休憩用ローカルミニゲーム、カスタムワークスペースパネル）の実装で API の実用性を検証。Extension 作成用テンプレート/CLI と、ローカルファイル/Git リリースからの手動導入フロー（テレメトリなし・アカウント不要）を整備。 | コミュニティ開発者がドキュメントとテンプレートのみで新規 Extension を作成・導入可能。 |
