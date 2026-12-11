# SAME Extension System — Phase 0 設計書

- **対象バージョン基準**: SAME `v0.17.0` (`aa79f75`)
- **ステータス**: Phase 0 設計承認済み（2026-12-08）・Phase 1 最小スライス実装完了（As-built 記録済み）
- **適用スコープ**: 本 Quest は **Phase 0（設計・PoC）+ Phase 1（最小スライス実装）** まで。Phase 2 以降は後続 Quest で段階実施する。
- **基本原則**: ローカルファースト・テレメトリなし・アカウント不要・Windows/macOS/Linux 対応・`t(lang, ja, en)` i18n・WCAG AA・**Human in Control** 厳守。

---

## ユーザーレビュー向け決定事項（Decisions for User Review — **解決済み / Resolved 2026-12-08**）

> **決定済み（2026-12-08 ユーザー承認）**: 以下の 4 項目はすべてチェックポイントにてユーザー合意・確定済みであり、Phase 1 実装（`t6`〜`t11`）へ反映されている。

1. **`same.quest` 無効化中の Quest 紐付きセッション（`sessions.quest_id IS NOT NULL`）の UX（Fail-Closed 方針下の選択） — 【決定: 案 A 採用】**
   - **前提（変更不可の安全原則）**: `same.quest` 無効化中は、Quest コンテキスト（Party Leader スキル、Quest スナップショット、`[Quest: ...]` プレフィックス、`PromptMcpContext` の Quest フィールド）を**一切注入しない**。同時に、旧 Leader / Quest 紐付きセッションが拡張無効化によって書き込み権限を獲得してしまう権限昇格を防ぐため、**Read Only 強制も解除しない（Fail-Closed）**。
   - **採用案 — 案 A（実装済み）**: **Read Only（`ApprovalMode::Plan`, `read_only = true`, `allow_quest_planning_mutations = false`）のままプロンプト送信を許可**し、チャット上部に「このセッションは無効化中の `same.quest` に紐付いているため Read Only で動作します（ファイル変更・Quest ツール無効）」の非ブロッキング通知バナーを表示する（あわせて Settings → Extensions への遷移ボタンを配置）。既存履歴の参照や読み取り専用の質問継続を妨げず、かつ安全境界を維持できる。
   - **不採用 — 案 B**: 入力コンポーザーを完全ロックする案は見送り。
2. **将来の Sandboxed Extension ランタイム選定（Phase 4 向け、`docs/extensions/poc-wasm-runtime.md` の実測結果） — 【決定: `wasmtime` trimmed + Component Model / WIT 採用】**
   - **採用方針 — `wasmtime`（trimmed features, Component Model + WIT）**: 型付き WIT 契約による多言語対応、**epoch interruption（wall-clock タイムアウト）+ fuel** の二重制御、Cranelift JIT によるゲーム等への十分な実行性能を採用。PoC 実測（`wasmtime 51.0.1`）のトレードオフである stripped バイナリ **+14.50 MiB**・クリーンリリースビルド **+134.5s** は Phase 4 で独立 crate 化してインクリメンタルビルドへの影響を隔離する。
   - **不採用（フォールバック位置づけ） — `wasmi 2.0.5`（Core WASM インタプリタ）**: 軽量（+2.31 MiB / +17.3s）だが WIT/Component Model 非対応かつ wall-clock epoch 中断なしのため第一候補から除外。
3. **将来の Sandboxed Extension UI サーフェス選定（Phase 4 向け、`docs/extensions/poc-gpui-canvas.md` の実測結果） — 【決定: 二層ネイティブ GPUI 採用、Embedded WebView 不採用】**
   - **採用方針 — 二層ネイティブ GPUI モデル**:
     - **デフォルト（標準パネル・設定・ダッシュボード・フォーム等）**: **Declarative UI Tree（`WASM → gpui-component`）**。SAME のテーマ・フォント・`t(lang, ja, en)`・WCAG AA・キーボード操作を自動継承し、イベント駆動でアイドル時 CPU `0%`。
     - **2D 描画・ゲーム・カスタム可視化向け**: **Batched GPUI `canvas` 描画コマンド**（パックドバイナリ `list<u8>`）。実測 WASM コストは `2.64 µs/frame`（headless）/ `15.8 µs/frame`（60 FPS 実機ループ、`~0.10%` CPU）で、非アクティブ 2 FPS・非表示 0 FPS（`0.00%` CPU）へ確実にスロットリング可能。
   - **不採用確定 — Embedded WebView（`wry` / WebView2 / WebKitGTK）**: 3OS 固有ランタイム依存と GPUI ウィンドウ埋め込み/z-order 問題（特に Wayland/WebKitGTK）、ブラウザエンジン起因のメモリ増・サンドボックス攻撃面拡大、テーマ・フォーカス/a11y 分断のため不採用。
4. **Phase 1 実装スコープ・永続化方針の確認 — 【決定: 承認済み】**
   - Phase 1 の最小スライス範囲（「拡張点が先、crate 分離は後」、`same.quest` コードを既存 crate に残したまま登録口と有効/無効ゲートを通す）を承認。
   - Extension 有効状態の単一の真実の源（SoT）は SQLite `extensions` テーブル（`user_version` 7→8）とし、`same mcp serve` も `list_tools()` および毎回の `quest_*`/`party_*`/`task_*` `call_native_tool()` 呼び出し時にライブ DB 状態を参照して非公開・拒否する（`config.toml` には持たない）。
   - Phase 1 の TOML マニフェストパーサーは同梱 `same.quest` 記述子用の単一・最小構造体 `ExtensionDescriptor` に限定し、Phase 4+ の `[runtime]` / `[capabilities]` 等は後続 Phase へ延期する。
   - GUI 実機確認はユーザー側で隔離した `XDG_DATA_HOME` / `XDG_CONFIG_HOME` 上にて実施する（本番 `same.db` には触れない）。

---

## 1. Kernel / Extension 責務分離（§3 / §10 / §11 の既存クレートへの適用）

SAME をマイクロカーネル型 AI ワークスペースへ段階移行するにあたり、**Kernel** は「複数 AI プロバイダを安全に統合実行する共通基盤」に徹し、特定の業務ワークフロー（Quest オーケストレーション等）やユーザー追加機能（ツール・ゲーム等）を **Extension** として位置づける。

### 1.1 分離の基本方針（§3 / §10）

- **分離順序は「拡張点が先、crate 分離は後」**。
  - Phase 1 では Quest コードを既存クレート内の現在位置に残し、**Extension Registry（SQLite 永続化）と有効/無効ゲート**を経由させる。
  - 利用例（Quest）のない汎用 API や過剰な抽象化は先行実装しない。
- **2 種類の Extension ランタイムモデル**:
  - **Official Native Extension**（例: `same.quest`）: 本体バイナリに静的リンクされる公式機能。Phase 1 で有効/無効切替とライフサイクル制御を導入し、Phase 2 で crate 物理分離を検討する。
  - **Sandboxed Extension**（例: 第三者ツール・ゲーム）: 本体再ビルドなしで導入可能なサンドボックス実行形式（WASM 第一候補、別途 `spikes/` で技術検証）。Phase 4 以降で本実装する。

### 1.2 Kernel 14 領域と既存 5 クレートへの責務マッピング（§3 / §11）

| 既存クレート | Kernel が保持する責務（常時有効・共通基盤） | Extension 側へ分離する責務（`same.quest` 等） |
| --- | --- | --- |
| `same-core` | Domain 基盤 (`Workspace`, `Project`, `Session`, `Message`, `ToolCallRecord`, `ProviderConfig`, `ProviderSession`, `AgentRun`, `ContextCheckpoint`, `SessionWorkdir`)、`ContextManager`、`worktree`、`scratch` 基盤、`EventBus`、Project/Global `memory` & セッション/プロジェクト `consolidation`、`skills`、`Storage`（SQLite 基盤＋マイグレーション）、`AppConfig` (TOML)、**Extension 管理基盤** (`QUEST_EXTENSION_ID`, `ExtensionKind`, `ExtensionRegistry`, SQLite `extensions` / `extension_migrations` テーブル、最小マニフェストパーサー) | `quest.rs`（Quest 状態遷移・Plan 検証・Inheritance）、`runtime.rs`（QuestRun/Party/Task/Attempt モデル）、`storage.rs` の Quest 9 テーブルと CRUD、`storage_runtime.rs` のランタイム永続化、`consolidation.rs` の `QuestConsolidationInput` / `build_quest_consolidation_prompt` / `apply_quest_consolidation_plan`、`SameEvent::Quest*`、Quest 固有の `retention` / `scratch` 処理 |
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
- `crates/same-mcp/src/resolver.rs:16,19,33,126,146-148,225,240` — `McpScopeContext.quest_id` / `allow_quest_planning_mutations` と `Global -> Workspace -> Project -> Quest -> Session` の解決連鎖。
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
  - `crates/same-agent/src/mcp.rs:213-225` — `prepare_mcp_delivery()` が上記フィールドを `McpScopeContext` へ転記。
  - `same-app` 側の構築箇所は 5 箇所: `crates/same-app/src/app.rs:5922`（Chat/Leader）、`crates/same-app/src/app/runtime.rs:1846,2182,3216,3446`（Member/Leader ランタイム配信）。
- **`consolidation.rs` の `consolidate_quest` & Leader Permission Triage**:
  - `crates/same-core/src/memory.rs:147,156,164` — `MemorySourceKind::QuestExtracted`。
  - `crates/same-core/src/consolidation.rs:129-137,289-535,725-738` — `QuestConsolidationInput`, `build_quest_consolidation_prompt`, `apply_quest_consolidation_plan`。
  - `crates/same-agent/src/consolidation.rs:30,307-440` — `ConsolidationOutcome.quest_id`, `consolidate_quest()`。
  - `crates/same-agent/src/consolidation.rs:779-920` — `LeaderPermissionTriageDecision`, `LeaderPermissionTriageInput`, `build_leader_permission_triage_prompt`, `parse_leader_triage_output`, `triage_member_permission()`。

### 2.5 Retention / Scratch (`same-core` / `same-app`)

- `crates/same-core/src/retention.rs:29-36` — 実行中 Run・アクティブ Attempt・worktree を持つ Quest を自動アーカイブ対象から除外する SQL ガード。
- `crates/same-core/src/retention.rs:134-235` — `Storage::apply_retention()` で完了済み Quest とその配下セッションをアーカイブ、`quest_id IS NULL` の通常セッションを別途処理。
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
   - `ToolCallUpdated` (`:4475-4493` の `live_drafts` 未存在時 early-return 分岐、および `:4498-4545` の `live_drafts` 存在時分岐) — `runtime::is_quest_live_refresh_tool` (`app/runtime.rs:32-45`) / `is_dynamic_runtime_dispatch_tool` (`app/runtime.rs:49-54`) に一致したら `on_leader_dynamic_runtime_tool_completed()` または `refresh_quest_state_for_session()` を実行。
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

### 3.1 Phase 1 スコープ境界（やること / やらないこと）と具体的実装範囲（t6–t9）

| 区分 | 内容 |
| --- | --- |
| **Phase 1 でやること（最小スライス）** | 1. `same-core` に最小の Extension Registry 基盤を追加（`QUEST_EXTENSION_ID`, `ExtensionKind::Native`, 同梱 `same.quest` 記述子兼 Settings 画面表示用の単一・最小 `ExtensionDescriptor` と最小 TOML パーサー, `ExtensionRegistry::{builtin, is_enabled, list, set_enabled}`）。<br>2. SQLite マイグレーション `user_version` 7→8 で `extensions` テーブル（有効状態の唯一の永続化先、`same.quest = enabled` を初期シード）と `extension_migrations` メタテーブルを導入（既存 Quest 9 テーブル・既存データは一切変更しない）。<br>3. Quest の全入口（UI Shell / `MainView` / `nav` / `global_inbox` / `command_palette` / `handle_same_event` / 起動時リカバリ / `send_prompt` / `PromptMcpContext` / `same-mcp` ポリシー＋ライブ DB ガード / `Storage::apply_retention`）を `is_enabled("same.quest")` ゲート経由にする。<br>4. Settings → **Extensions** セクションを追加し、`same.quest` の有効/無効切替 UI（無効化時は明示的確認ダイアログ必須、`t(lang, ja, en)`・WCAG AA 準拠）を提供。<br>5. 無効化時のアトミック一時停止（`Storage::pause_all_active_quest_runs_for_disable()`）・メンバー＋リーダーセッションキャンセル・インメモリキュー掃除・Fail-Closed 保護・データ非削除・再有効化復帰を実装し、ユニット/統合テストおよび 3OS CI で検証。 |
| **Phase 1 でやらないこと（対象外・後続 Quest）** | - Quest コードの別 crate（`same-ext-quest` 等）への物理分離。<br>- `sessions.quest_id` 外部キーの撤去や Quest 9 テーブルのデータマイグレーション/テーブル名変更。<br>- `ExtensionContribution` / `active_contributions()` の動的ディスパッチや `ExtensionMigrationRunner`、Phase 4+ のフル `extension.toml` フィールド（`[runtime]`, `[capabilities]`, `wit_world` 等）。<br>- `MainView` / `SettingsSection` / `PaletteCommand` / `InboxKind` の動的プラグイン trait 化や動的 UI レンダリングエンジン。<br>- WASM ランタイムの本実装・第三者 Extension の読み込み/実行・ゲーム実装・マーケットプレイス/配布・SDK/CLI。<br>- `EventBus` の汎用トピック/JSON 化や Event Gateway 構築。<br>- 利用例（Quest）のない汎用 Extension API の先行実装。 |

#### Phase 1 具体的実装スコープ（`t6`–`t9`）

- **`t6`（`same-core`）**:
  - `extensions.rs`: `QUEST_EXTENSION_ID`, `ExtensionKind::Native`, 単一・最小 `ExtensionDescriptor`（同梱 `same.quest` TOML パースと Settings 画面表示を兼用: `id` / `name.{ja,en}` / `description.{ja,en}` / `version` / `kind` / `official` / `default_enabled`）, `ExtensionEntry`, `ExtensionRegistry::{builtin, is_enabled, list, set_enabled}`（SQLite 経由）。
  - `Storage::migrate()` `user_version` 7→8（`TransactionBehavior::Immediate` + `current_ver < 8` 二重チェック）: `extensions` テーブル作成＋`INSERT OR IGNORE` で `same.quest` を有効シード、`extension_migrations` テーブル作成＋`INSERT OR IGNORE` で `('same.quest', 1)` をシード。
  - `Storage` API: `is_extension_enabled(&self, id: &str)`, `set_extension_enabled(&self, id: &str, enabled: bool)`, `list_extension_states(&self)`。
  - `Storage::pause_all_active_quest_runs_for_disable(&self)`（`recover_interrupted_runs_detailed()` と共通の SQL 状態遷移ヘルパーを共有し、キャンセル対象のアクティブな Party Member＋Party Leader セッション ID 一覧を返却）。
  - `Storage::apply_retention()` へ `include_quests: bool` ゲートを追加。ユニットテスト一式。
- **`t7`（`same-mcp` + `same-agent`）**:
  - `quest_extension_enabled: bool`（`#[serde(default = "default_true")]`）を `PromptMcpContext`, `McpScopeContext`, `NativeMcpPolicy` に追加（自動的に `ResolvedMcpPolicy::fingerprint()` へ組み込まれる）。
  - `McpScope::Quest` を `quest_extension_enabled == false` 時にスキップ。
  - `same-mcp`: `has_quest_tools()` / `has_task_tools()` でのリスト非公開、トップレベル `is_quest_native_tool_name(name)` ガードによる `call_native_tool()` での即時拒否、さらに **`same mcp serve` が `list_tools()` および毎回の `quest_*` / `party_*` / `task_*` `call_native_tool()` 呼び出し時に SQLite `extensions` テーブルのライブ状態を確認して無効なら非公開・拒否**（古い `mcp_profiles` スナップショット残留ギャップを完全に閉じる）。
  - ユニットテスト（リスト非公開・ポリシー拒否・ライブ DB 拒否・`memory_*` 非影響）。
- **`t8`（`same-app`）**:
  - Settings → Extensions セクション（`SettingsGroup::Connections`、`t(lang, ja, en)`、WCAG AA 準拠）および Human-in-Control 無効化確認ダイアログ。
  - アトミック無効化シーケンス（`pause_all_active_quest_runs_for_disable()` → メンバー＋リーダーセッションを `cancel_sessions_with_retry()` でキャンセル → インメモリ Quest キュー掃除 → SQLite `extensions` の `enabled = false` 永続化 → UI フォールバック `QuestBoard -> Chat`・モーダル閉鎖・フィルタ解除）。
  - 全 Quest 入口のゲート（`nav`, `quest` ストリップ, `global_inbox`, `command_palette`, `handle_same_event`, `send_prompt` の Fail-Closed Read Only 維持＋Quest プロンプト非注入＋`PromptMcpContext` クリア, `apply_retention` / Archive UI, 無効時の無音 startup recovery）。
  - 再有効化シーケンス（SQLite 更新 → UI/フック復帰 → ダイジェスト再取得 → 一時停止中 Run の情報通知のみ・自動再開禁止）。
- **`t9`（検証）**:
  - 無効化/再有効化ライフサイクル、ストラディング（`Pausing` 残留）ゼロ、データ/worktree 非削除、無音 startup recovery、Quest 紐付きセッションの Fail-Closed Read Only 維持＋Quest コンテキスト非注入、MCP ライブ DB＋ポリシー多重ゲート、既存 Quest テスト群の回帰テスト。
  - 3OS CI（Linux / macOS / Windows）グリーン確認、およびユーザー向け隔離 XDG 手動 GUI チェックリストの整備。

### 3.2 Phase 1 最小拡張点設計（`same-core` / `same-mcp` / `same-app`）

#### (a) 最小 Extension Registry・最小マニフェストパーサー・SQLite 永続化 (`same-core::extensions`)

Phase 1 では Quest 以外の利用例がないため、API を Settings 画面表示と有効/無効ゲートに必要な最小構成に絞る。

```rust
pub const QUEST_EXTENSION_ID: &str = "same.quest";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionKind {
    /// 本体バイナリに組み込まれた公式 Native Extension
    Native,
    // Phase 4+: SandboxedWasm
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalizedText {
    pub ja: String,
    pub en: String,
}

/// 同梱 `same.quest` 記述子の TOML パースと Settings -> Extensions 一覧描画を兼ねる
/// 単一・最小構造体（Phase 1 では重複する別 Manifest 構造体を作らない）。
/// Phase 4+ の [compatibility], [runtime], [capabilities], [contributions] 等は後続 Phase へ延期。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionDescriptor {
    pub id: String,                 // 例: "same.quest"
    pub name: LocalizedText,        // { ja: String, en: String }
    pub description: LocalizedText, // { ja: String, en: String }
    pub version: String,            // SAME 本体バージョンと同期
    pub kind: ExtensionKind,        // "native"
    pub official: bool,             // true
    pub default_enabled: bool,      // true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionEntry {
    pub descriptor: ExtensionDescriptor,
    pub enabled: bool,
}
```

- **最小 TOML マニフェストパーサー**:
  - Phase 1 では重複構造体（別個の `ExtensionManifest` 等）を置かず、同梱する `same.quest` 記述子 TOML を直接 `ExtensionDescriptor` へパースする最小パーサー（`ExtensionDescriptor::from_toml_str(&str) -> Result<Self>`）のみを提供する。Phase 4+ 向けの `[compatibility]` / `[runtime]` / `[capabilities]` / `[contributions]` フィールドは Phase 1 ではパース対象外（後続 Phase へ延期）。
- **有効/無効の永続化（SQLite `extensions` テーブル、`AppConfig` は使わない）**:
  - 成功基準に従い、Extension レジストリの有効状態は `config.toml`（`AppConfig`）ではなく **SQLite `extensions` テーブル**に永続化する。これにより、GUI プロセス（`same-app`）と子プロセス（`same mcp serve`）が同一の SQLite DB を単一の真実の源（SoT）としてリアルタイムに共有できる。
- **Phase 1 最小 Registry API**:
  - `ExtensionRegistry::builtin() -> Self`（同梱 `same.quest` マニフェストをパースして登録）
  - `ExtensionRegistry::is_enabled(&self, storage: &Storage, id: &str) -> Result<bool>`（DB 行未存在時は `descriptor.default_enabled` にフォールバック）
  - `ExtensionRegistry::list(&self, storage: &Storage) -> Result<Vec<ExtensionEntry>>`
  - `ExtensionRegistry::set_enabled(&self, storage: &Storage, id: &str, enabled: bool) -> Result<()>`
- **Phase 2+ / 4+ へ延期する抽象化（Phase 1 では実装しない）**:
  - `ExtensionContribution` enum および `ExtensionRegistry::active_contributions()` による動的ディスパッチ（Phase 1 の全ゲートは `is_enabled(QUEST_EXTENSION_ID)` を直接参照する）。
  - `ExtensionMigrationRunner`（Phase 1 では `same.quest` の v2 マイグレーション利用者が存在しない）。

#### (b) SQLite `extensions` / `extension_migrations` テーブルとマイグレーション v7→v8 (`same-core::storage`)

- 既存の `Storage::migrate()` では、`user_version < 7` ブロック（`crates/same-core/src/storage.rs:689-750`）の後に `pragma_table_info` によるべき等な retention 用 `ALTER TABLE`（`:751-768`）が `user_version` 外で実行されている。
- **`user_version < 8` マイグレーション**は既存の `user_version < 7` と同一の **`TransactionBehavior::Immediate` トランザクション＋トランザクション内 `current_ver < 8` 二重チェック**パターンで実装し、既存 v7 DB・新規 DB の双方で安全にべき等アップグレードできるようにする（`same.quest` 無効化後の再起動時も含む）:
  ```sql
  CREATE TABLE IF NOT EXISTS extensions (
      id TEXT PRIMARY KEY,
      enabled INTEGER NOT NULL DEFAULT 1,
      updated_at TEXT NOT NULL
  );

  INSERT OR IGNORE INTO extensions (id, enabled, updated_at)
  VALUES ('same.quest', 1, ?1);

  CREATE TABLE IF NOT EXISTS extension_migrations (
      extension_id TEXT NOT NULL,
      version INTEGER NOT NULL,
      applied_at TEXT NOT NULL,
      PRIMARY KEY (extension_id, version)
  );

  INSERT OR IGNORE INTO extension_migrations (extension_id, version, applied_at)
  VALUES ('same.quest', 1, ?1);

  PRAGMA user_version = 8;
  ```
- **Phase 1 での運用ルール**:
  - 既存の Quest 9 テーブル（`quests` 〜 `quest_member_instructions`）はすでに全既存 DB に存在し、`sessions.quest_id` FK が張られているため、**Phase 1 ではテーブル作成・削除・データ変更を行わない**。
  - `INSERT OR IGNORE` により、既存 DB は `same.quest = enabled (1)` のまま無停止で移行され、既存 Quest データは一切変化しない。
  - 将来 `same.quest` がスキーマ追加を行う際は `PRAGMA user_version` を増やさず `extension_migrations` 側でバージョンを進める（`ExtensionMigrationRunner` の実装は v2 マイグレーションが必要になる Phase 2+ へ延期）。
  - **重要**: `same.quest` を無効化しても `DROP TABLE` や行削除は**絶対に実行しない**。

#### (c) MCP Gateway 側の多重防御とライブ DB 検証 (`same-agent` / `same-mcp`)

`same mcp serve --profile <id>`（`crates/same-mcp/src/gateway.rs:532-562`）は SQLite `mcp_profiles` に保存された不変の `ResolvedMcpPolicy` JSON スナップショットを読み込んで起動する。そのため、スナップショット側のフラグだけでは「無効化前に作成された古い `mcp_profiles` 行」や「すでに起動済みの長寿命 `same mcp serve` プロセス」を完全に遮断できない。Phase 1 では以下の **4 層防御**で古いプロファイル残留ギャップを完全に閉じる:

1. **呼び出し元（`same-app` → `same-agent` → `same-mcp` Resolver）**:
   - `PromptMcpContext`（`crates/same-agent/src/mcp.rs:24-46`）および `McpScopeContext`（`crates/same-mcp/src/resolver.rs:16`）に `quest_extension_enabled: bool` を追加する。
   - `!self.is_quest_enabled()` の場合、`same-app` は `quest_extension_enabled: false`, `quest_id: None`, `native_role: NativeMcpRole::StandardSession`, `allow_quest_planning_mutations: false`, `task_id: None`, `attempt_id: None`, `allow_task_reporting_in_read_only: false` を強制する。
   - Resolver は `!ctx.quest_extension_enabled` 時に `McpScope::Quest` の解決分岐をスキップする。
2. **ポリシーモデルとフィンガープリント（`NativeMcpPolicy`）**:
   - `NativeMcpPolicy` に `#[serde(default = "default_true")] pub quest_extension_enabled: bool` を追加する（既存 JSON スナップショットとのデシリアライズ後方互換を維持しつつ、自動的に `ResolvedMcpPolicy::fingerprint()` へ組み込まれ、有効/無効切替時にプロファイルが再生成される）。
   - `has_quest_tools()` / `has_task_tools()` で `self.quest_extension_enabled` を必須条件とし、`tools/list` から Quest/Party/Task 15 ツールを完全に隠す（`memory_*` は影響を受けない）。
3. **トップレベルツール名ガード（`call_native_tool`）**:
   - `crates/same-mcp/src/native.rs` に `is_quest_native_tool_name(name: &str) -> bool`（`quest_*` / `party_*` / `task_*` の 15 ツール）を定義し、`call_native_tool()` の冒頭（個別 `match` アームの前）で `!policy.quest_extension_enabled` なら即座にエラー返却する。個別アームでのチェック漏れを構造的に防ぐ。
4. **`same mcp serve` でのライブ SQLite DB 検証（決定的なサーバー側境界）**:
   - `McpGatewayServer` は既に `Option<Arc<Storage>>` を保持し `call_native_tool()` へ渡している（`crates/same-mcp/src/gateway.rs:380-387,560`）。
   - `call_native_tool()` は `is_quest_native_tool_name(name)` に一致する**毎回の呼び出し時**に、SQLite `extensions` テーブルから `storage.is_extension_enabled(QUEST_EXTENSION_ID)` をライブ照会し、無効（または DB 照会失敗時は Fail-Closed）であれば即座に拒否する。
   - さらに `McpGatewayServer::list_tools()` でも `storage` が `Some` の場合は同様に `storage.is_extension_enabled(QUEST_EXTENSION_ID)` をライブ照会し（DB 照会失敗時は Fail-Closed）、無効時は `tools/list` 応答から `quest_*`/`party_*`/`task_*` 15 ツールを即座に除外する。
   - これにより、万一古い `mcp_profiles` スナップショット（`quest_extension_enabled` 未記載で `true` にデシリアライズされる行）や無効化前に起動した長寿命 `same mcp serve` プロセスが残存していても、ツール一覧・実行の双方でサーバー側境界は破られない。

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

`request_pause_quest_run_with_active_sessions()` のような非同期 `Pausing -> Paused` 遷移を無効化時に使うと、無効化ゲートが `SessionCancelled` → `on_quest_runtime_session_finished()` を遮断してしまい、Run が `Pausing` のまま残留（stranding）する競合が発生する。これを構造的に防ぐため、無効化時は以下の厳密な順序で**DB 状態を先にアトミック確定**させてから `enabled` フラグを落とす:

1. **実行中 Run のアトミック一時停止（全プロジェクト横断）**:
   - 新設する `Storage::pause_all_active_quest_runs_for_disable(&self)` を単一の `TransactionBehavior::Immediate` トランザクションで実行する。
   - `recover_interrupted_runs_detailed()`（`crates/same-core/src/storage_runtime.rs:2440`）と**単一の共通 SQL 状態遷移ヘルパーを共有**して状態・attempt 遷移の意味論の乖離を構造的に防ぎ、以下を一括確定する（**`Pausing` に残留する Run を一切作らない**）:
     - `quest_runs`: `status IN ('running', 'pausing')` → `paused`
     - `quests`: `status = 'running'` → `paused`
     - `quest_tasks`: `status IN ('running', 'completion_reported') OR active_attempt_id IS NOT NULL` → `interrupted`、`active_attempt_id = NULL`、`attempt_count = MAX(attempt_count - 1, 0)`（retry 回数を消費しない）
     - `task_attempts`: `status IN ('running', 'completion_reported') OR finished_at IS NULL` → `interrupted`、`finished_at = COALESCE(finished_at, now)`
     - `party_members`: `status IN ('working', 'waiting_approval') OR current_attempt_id IS NOT NULL` → `paused`、`current_task_id = NULL`、`current_attempt_id = NULL`
   - 返り値として、中断対象となった**全アクティブな Party Member セッション ID および対応 Quest の Party Leader セッション ID** の一覧を返す。
   - 返却された全セッション ID（Member + Leader）に対して `cancel_sessions_with_retry()` を実行し、稼働中ターンを停止する。
   - `worktree` や `scratch/quests/<quest_id>` は**削除しない**。
2. **インメモリ Quest キューのクリア（`enabled = false` 永続化より前）**:
   - `enabled` フラグを落とす**前**に、以下のインメモリ Quest 実行状態をすべてクリアする:
     - `self.quest_ui.triaging_permissions`（未応答の権限要求は**絶対に自動承認せず**、既存のキャンセル/安全側処理に委ねる）
     - `deferred_dispatch_runs`
     - `in_flight_leader_events`
     - `in_flight_member_instructions`
3. **有効状態の SQLite 永続化**:
   - `ExtensionRegistry::set_enabled(&self.storage, QUEST_EXTENSION_ID, false)` により SQLite `extensions` テーブルへ `enabled = 0` をアトミック保存する（この瞬間から `same mcp serve` のライブ DB チェックも即時拒否に切り替わる）。
4. **UI Shell の安全フォールバックと Quest 紐付きセッションの Fail-Closed 制御**:
   - `self.active_view == MainView::QuestBoard` の場合は即座に `MainView::Chat` へ遷移し、Plan Review / Quest Clear 等の Quest 系モーダル・オーバーレイを閉じる。
   - `selected_quest_filter` を `None` にリセットする。
   - タイトルバーの `Chat | Board` スイッチ、サイドバーの Quest グループ、Chat 画面の 32px Quest ストリップ、Global Inbox の Quest 由来エントリ、Command Palette の Quest コマンドを非表示にする。
   - **Quest 紐付き既存セッション（`sessions.quest_id IS NOT NULL`）の Fail-Closed 方針**:
     - 既存セッションは一覧表示・履歴閲覧を維持し、データを一切失わない。
     - `same.quest` 無効化中の `send_prompt`（`crates/same-app/src/app.rs:5351-5375,5558-5567,5616-5645`）では、**Quest コンテキストを一切注入しない**:
       - `same_party_leader_system_skill_md()` および `QuestContextBuilder::build_leader_context(...)` を注入しない。
       - `[Quest: ...]` プレフィックスを付与しない。
       - `PromptMcpContext` の Quest 関連フィールドをすべてクリアし、`quest_extension_enabled: false`, `native_role: NativeMcpRole::StandardSession` を強制する。
     - 同時に、**Read Only 強制も解除しない（Fail-Closed）**: `session.quest_id.is_some()` かつ `!self.is_quest_enabled()` の場合、旧 Party Leader や Quest 紐付きセッションが拡張無効化によって書き込み権限を獲得してしまう権限昇格（Party Leader 権限制限の後退）を防ぐため、`exec_policy` は強制的に `SessionExecutionPolicy { mode: ApprovalMode::Plan, read_only: true, allow_quest_planning_mutations: false }` とする。
     - **UX 選択（推奨案 A、冒頭「Decisions for User Review」にて最終確認）**: Read Only（`ApprovalMode::Plan`）のままプロンプト送信を許可しつつ、チャット画面に「このセッションは無効化中の `same.quest` に紐付いているため Read Only で動作します（ファイル変更・Quest ツール無効）」の通知バナーを表示する。これにより履歴確認や読み取り専用の相談継続を損なわず、安全境界（Fail-Closed）を厳守できる。
5. **バックグラウンド処理のゲート停止**:
   - `handle_same_event` の全 Quest フック（`ToolCallUpdated` の Quest リフレッシュ/動的ディスパッチ、`ApprovalRequested` の `try_handle_quest_member_permission`、`SessionCompleted/Cancelled/Failed` の `on_quest_runtime_session_finished`、`SameEvent::Quest*`）をゲートでスキップする。
   - `dispatch_ready_quest_tasks`、`deliver_pending_leader_events`、`deliver_pending_member_instructions`、`refresh_quest_digests` は `same.quest` 無効時に no-op とする。
   - **Retention の扱い**: `same.quest` 無効中は `Storage::apply_retention()` へ `include_quests: false` を渡し、Quest の新規自動アーカイブを行わない（誤ってユーザーの知らない間に Quest が隠れるのを防ぐ）。Archive 設定画面の既存アーカイブ済み Quest も無効化中は非表示とし、再有効化時に復元可能とする。

#### (3) 起動時リカバリ方針（Startup Recovery Policy）

`crates/same-app/src/app.rs:984` の `storage.recover_interrupted_runs_detailed()` について、起動時の `same.quest` 有効状態に応じて以下のように厳格に振る舞いを分ける:

| 起動時の `same.quest` 状態 | DB リカバリ (`recover_interrupted_runs_detailed`) | UI 通知・バナー・自動再開 |
| --- | --- | --- |
| **有効 (`true`)** | 従来通り実行（`Running` / `Pausing` を `Paused` へ遷移し、中断タスクの retry 回数を消費せずに復元） | 従来通り `apply_startup_recovery_report()` で通知・バナーを表示。**自動再開はしない**（ユーザー明示操作のみ）。 |
| **無効 (`false`)** | **無音で実行する（DB 整合性保護）**。プロセス強制終了等で `running` のまま残留した Run/Attempt を DB 上で `paused` / `interrupted` へ正規化し、データ破損や幽霊実行状態を防ぐ。 | `apply_startup_recovery_report()` のトースト・バナー・Global Inbox 通知は**出さない**（ログのみ記録）。自動再開もしない。 |

#### (4) 再有効化シーケンス

1. Settings → Extensions で `same.quest` を有効化し、SQLite `extensions` テーブルへ `enabled = 1` を保存する。
2. UI Shell（`Chat | Board`、サイドバー Quest、Chat Quest ストリップ、Global Inbox、Command Palette）とイベントフックを即座に復帰させ、`refresh_quest_digests()` と `refresh_active_quest_state()` を実行する。
3. 保存されていた Quest・Plan・Task・`sessions.quest_id` 関連性・Git worktree はそのまま復元される。
4. `Paused` 状態の Run が存在する場合、「一時停止中の Quest Run が N 件あります」と情報通知のみ表示し、**決して自動再開しない**（Human in Control）。

---

## 4. セキュリティ / Capability モデル案（§15）

第三者 Sandboxed Extension（Phase 4+）を見据えつつ、Phase 1 の Native Extension にも一貫適用できるセキュリティ境界を定義する。

### 4.1 Capability 権限テーブル（§15）

| Capability ID | 対象操作 | リスク | デフォルト | Native (`same.*`) | Sandboxed (WASM) | ユーザー承認要件 |
| --- | --- | --- | --- | --- | --- | --- |
| `ui.view` | メインビュー / パネル描画の登録 | Low | 拒否 | 許可（Manifest 宣言） | 二層ネイティブ GPUI のみ（デフォルト: 宣言的 UI `WASM → gpui-component`、2D/ゲーム向け: `ContentMask` 制約付き Batched GPUI `canvas`）。WebView は不採用 | インストール時に提示 |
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

**UI サーフェス選定と描画境界（`t3` `poc-gpui-canvas.md` 結論の反映）**:
- Phase 4 以降の Sandboxed Extension の UI サーフェスは**二層ネイティブ GPUI モデル**を採用する:
  1. **デフォルト（標準ツール・パネル・ダッシュボード・フォーム）**: **Declarative UI Tree（`WASM → gpui-component`）**。ホストが全ノード/プロパティを検証して描画し、SAME のテーマ・`t(lang, ja, en)`・WCAG AA・フォーカス管理を自動継承する（イベント駆動でアイドル時 CPU `0%`）。
  2. **2D 描画・ゲーム向け**: **Batched GPUI `canvas` 描画コマンド**（パックドバイナリ `list<u8>`）。宣言的 capability を持つ Extension に限定し、§4.3 の `ContentMask` クリッピングおよびバッファ/コマンド上限を強制する。
- **Embedded WebView（`wry` / WebView2 / WebKitGTK）は不採用**: 3OS 固有依存・ウィンドウ埋め込み摩擦・ブラウザ攻撃面拡大・テーマ/a11y 分断のため採用しない。

### 4.2 ID なりすまし（ID Spoofing）対策

1. **予約名前空間の強制**: `same.*` プレフィックスは本体バイナリに組み込まれた公式 Native Extension にのみ許可する。外部ディレクトリ（`$XDG_DATA_HOME/same/extensions/`）から読み込んだ Manifest が `same.*` を名乗った場合、ローダーが即座に拒否する。
2. **呼び出し元 ID の Kernel 注入**: Extension がストレージアクセス・イベント発行・MCP ツール登録・Inbox 項目生成を行う際、Extension 自身の申告値ではなく **Kernel がロード時に割り当てた不変の `ExtensionId` ハンドル**を強制付与する（現行 `same-mcp/src/native.rs` の `NativeMcpPolicy` が `project_id`/`quest_id`/`session_id` をサーバー側バインドしている設計を踏襲）。
3. **ツール名・イベント名の強制名前空間化**:
   - 公式 Native (`same.quest`): 既存の 15 ツール名は後方互換のため維持。
   - 第三者 Extension: MCP ツールは `ext__<sanitized_ext_id>__<tool_name>`、イベントは `ext.<ext_id>.<event_name>` に Kernel が強制プレフィックスし、Kernel 組み込み名（`memory_*`, `quest_*`, `task_*`, `party_*`）との衝突・乗っ取りを不可能にする。
4. **改ざん検知（Phase 4+）**: インストール時に `extension.toml` とバイナリ（`.wasm`）の SHA-256 をローカル DB に記録し、起動時に検証する。

### 4.3 リソース制限・描画隔離・フレームスロットリング（Sandboxed Extension 向け基準）

ローカルワークスペースの応答性（GPUI のフレームレート）と安定性を守るため、WASM 等の Sandboxed Extension には以下の上限と隔離を Kernel で強制する（数値基準は完了した Phase 0 PoC — `t2`: `poc-wasm-runtime.md`、`t3`: `poc-gpui-canvas.md` — の実測結果に基づく）:

- **UI スレッド非ブロック（専用バックグラウンドワーカー + ダブルバッファリング）**:
  - すべての Extension 実行は専用バックグラウンドワーカー/Tokio プールで行い、**GPUI メインスレッドを絶対にブロックしない**。
  - Phase 4 本実装の Canvas Extension では、WASM の `tick()` / `on_input()` を専用バックグラウンドワーカー上で実行し、検証済みの `Vec<DrawCmd>` スナップショットを**ダブルバッファリング**で GPUI `canvas` ペインタへ公開する。なお、`t3` PoC（`spikes/gpui-canvas`）の `Render` スレッド同期 `tick()` 実行は検証用プロトタイプ上の簡略化であり、**Phase 4 の本番モデルではない**。
- **フレームスロットリングとライフサイクル制御（`t3` 実測に基づく 3 段階制御）**:
  - GPUI の 3 シグナル（`window_visible`, `window_active`, `!panel_hidden`）を合成し、以下の 3 モードで描画頻度と共有 `EpochTicker` を制御する:
    1. **Active（表示中・フォーカスあり）**: vsync（~60 FPS）で更新。
    2. **Unfocused / Throttled（非フォーカス）**: **2 FPS** へスロットリングし、`on_mouse_move` イベントの転送・再描画トリガーをゲート遮断する（非フォーカス時のホバーによる高頻度再描画を防止）。
    3. **Hidden（`!window_visible || panel_hidden`）**: **0 FPS** に完全停止し、共有 `EpochTicker` スレッドを `Condvar` でパークしてアイドル時 CPU を完全にゼロ化する。
  - `t3` PoC（10 秒定常計測、WSLg `llvmpipe` 環境）の実測では、**Active `110.80%`（60.5 FPS; うち WASM 実行自体は `15.8 µs/frame`・`0.10%` CPU、残余 >99% はソフトウェアラスタライザ）→ Unfocused/Throttled `5.20%`（2.0 FPS、`-95.3%`）→ Hidden `0.00%`（0.0 FPS、`-100.0%`、`EpochTicker` パーク済み）** を確認済み。
- **Canvas セキュリティ不変条件（UI Redressing / 描画 DoS 防止）**:
  - **必須 `ContentMask` クリッピング**: すべての Canvas 描画は Extension に割り当てられたキャンバス領域（`bounds`）に対する GPUI `ContentMask` クリッピング内で実行することをホスト側で強制し、SAME 本体クロームや承認ダイアログ上への描画はみ出し・なりすまし（UI Redressing）を構造的に不可能にする。
  - **描画バッファ・コマンド上限**: ホスト側デコーダで描画コマンドバッファのバイト長上限（例: **256 KiB**）、最大コマンド数（**`4096`**）、有限浮動小数点（`is_finite()`）検証、および `font_size` / `stroke_width` の安全な範囲へのクランプを強制する。
- **CPU / 実行時間**: Wasmtime の **fuel（命令数上限）** + **epoch interruption（wall-clock タイムアウト: 1 ハンドラ呼び出し最大 5 秒、Canvas フレーム更新は 8 ms 以内 — `t3` で無限ループ `stall-frame` を `8.49 ms` で `Trap::Interrupt` 中断確認）**。
- **メモリ上限と WIT ホストペイロード上限**:
  - WASM インスタンスあたりリニアメモリ最大 **64 MiB**（ゲーム等の描画系でも明示オプトイン上限 128 MiB、`StoreLimits` で静的・動的双方を強制）。
  - `StoreLimits` はゲスト側リニアメモリのみを制限するため、Canonical ABI 経由でホストヒープへコピーされる WIT `string` / `list<u8>` による DoS を防ぐべく、Phase 4 の全 WIT ホスト関数・デコーダは**呼び出し単位のペイロードバイト数上限**（例: 描画バッファ最大 **256 KiB**、`host.log` / KV キー・値の最大バイト長）および**有界なホスト側リングバッファ**を強制する。
- **ストレージクォータ**: Extension 専用 KV/DB 上限 **32 MiB**。
- **イベント / 通知レート制限**: 1 秒あたりイベント発行最大 60 件、Inbox/OS 通知はバースト抑制（例: 10 秒あたり最大 3 件）。
- **同時実行・クラッシュ隔離と `Faulted` 遷移**:
  - Extension がパニック・トラップ・タイムアウトを起こしても Kernel および他 Extension を落とさない。
  - トラップ / タイムアウト回数が所定の閾値を超えた場合は当該 Extension を **`Faulted` 状態へ遷移させ、ユーザーへ通知して実行を停止する**（`t3` PoC のような単発デモ復帰と異なり、本番ホストでは**暗黙の再インスタンス化ループを絶対に行わない**）。

### 4.4 Inbox / Approval 非委譲と Human in Control 整合性

SAME の最重要不変原則である **Human in Control** との完全な整合性を保つため、以下をアーキテクチャ上の不変制約とする:

1. **承認権限の完全非委譲（Extension API 契約）と Phase 1 `same.quest` 既存挙動の区別**:
   - **Extension API 契約（Phase 2+ / 4+ 不変制約）**: ツール実行承認 (`ApprovalRequested`)、プラン承認 (`approve_quest_plan`)、メンバー追加・権限拡大 (`All Full Access`)、Quest Clear (`complete_quest_run_with_report`)、Project Memory の Active 化、Git worktree マージの承認判定は **Kernel（およびユーザーの明示操作）のみ**が実行できる。Extension に対して「承認を確定する API」は一切公開しない。
   - **Phase 1 における `same.quest` 既存ビルトイン挙動の維持**: `v0.17.0` (`aa79f75`) 時点で既に組み込まれている `try_handle_quest_member_permission`（`crates/same-app/src/app/runtime.rs:2534`、Party Leader による一次トリアージ。ただし `!request.requires_user_confirmation` の安全境界内に厳格限定され、ユーザー確認必須の権限要求は常に人間へエスカレーションされる）は、Phase 1 では既存公式機能として維持し、`same.quest` 無効化時は `handle_same_event` ゲートで完全に停止する。この仕組みを汎用 Extension API として外部公開することはない。
2. **Inbox / Command Palette のナビゲーション専用原則と Phase 1 `same.quest` 既存挙動の区別**:
   - **Extension API 契約（Phase 2+ / 4+ 不変制約）**: Extension が Global Inbox や Command Palette に登録できるアクションは**「特定の画面・タブ・セッションへ移動する（Navigate）」のみ**。ワンクリック承認や暗黙の破壊的操作を登録・実行することは型レベルおよびランタイムレベルで禁止する。
   - **Phase 1 における `same.quest` 既存ビルトイン挙動の維持**: 既存の `PaletteCommand::QuestPrimary(Start|Pause|Resume)`（`crates/same-app/src/app/command_palette.rs:18,83-99`）はビルトイン Quest 操作として Phase 1 では維持し、`same.quest` 無効化時は Command Palette から完全に非表示・実行不可とする。将来の Extension 登録 API に実行系アクション（Start/Pause/Approve 等）は公開しない。
3. **破壊的操作・無効化の明示確認**: Extension の無効化（特に `same.quest`）・アンインストール・権限昇格（Manifest 更新で新規 Capability が増えた場合）は、すべて明示的な確認ダイアログを必須とする。
4. **既存 Quest 安全境界の維持**: Phase 1 導入後も、`same.quest` 無効化時の Quest ツール/コンテキスト完全遮断、`NativeMcpPolicy` のプロジェクト/セッション/タスク境界、startup recovery の非自動再開は維持する（なお SAME 独自の Read Only モードは廃止され、既存セッションは通常チャットとしてユーザー設定の承認モードで継続可能）。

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

- **Phase 1 の実装範囲**: §3.2(a) で定義した同梱 `same.quest` 記述子向けの**単一・最小構造体 `ExtensionDescriptor`**（`id`, `name.{ja,en}`, `description.{ja,en}`, `version`, `kind`, `official`, `default_enabled` のみ）のみを実装・パースする。
- **Phase 4+ の完全仕様（以下ドラフト）**: 第三者 Sandboxed Extension 導入時に `[compatibility]`, `[runtime]`, `[capabilities]`, `[contributions]` を段階的に追加する。Phase 1 では以下の完全構造体は実装しない。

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
| **Phase 0（本 Quest 前半）** | 設計と技術検証 | 本設計書 (`docs/extensions/DESIGN.md`)、WASM ランタイム PoC (`docs/extensions/poc-wasm-runtime.md`)、GPUI Canvas / UI サーフェス PoC (`docs/extensions/poc-gpui-canvas.md`)、`spikes/` 検証コード（ワークスペース外）、3OS CI 整備。 | 設計合意・PoC 評価結果の文書化・3OS CI 稼働。 |
| **Phase 1（本 Quest 後半）** | 最小拡張点と `same.quest` 有効/無効化 | `same-core::extensions` 最小レジストリ＋最小 TOML パーサー、SQLite `extensions` / `extension_migrations`（v7→v8）、全 Quest 入口＋`same mcp serve` ライブ DB ゲート、Settings → Extensions UI、アトミック一時停止/Fail-Closed/データ保護/無音起動時リカバリ。 | `same.quest` の ON/OFF 切替が安全に動作し、既存 Quest 統合テスト全通過・データ非破壊・3OS CI グリーン。 |
| **Phase 2** | Quest の crate 物理分離とデータ境界整理 | `crates/same-ext-quest`（および UI 側分離）を切り出し。`same-core` / `same-mcp` / `same-agent` から Quest 固有型・ツール・プロンプトを移動。`sessions.quest_id` の扱い整理（疎結合リンクまたは拡張リンクテーブルへの無停止マイグレーション検証）。UI 登録口（`MainView` / `SettingsSection` / `PaletteCommand` / `InboxKind`）を enum 直書きから登録テーブルへ段階移行。 | `same-core` / `same-mcp` / `same-agent` に Quest 固有シンボルが残らない。既存 DB の無停止移行テスト通過。 |
| **Phase 3** | Event Gateway & Storage Namespace | `SameEvent` のうち外部公開可能なイベントをサニタイズ・トピック化し、購読フィルタ・レート制限を備えた Event Gateway を導入。Extension 単位の隔離ストレージ（専用 SQLite ファイルまたはプレフィックス付き KV）を実装。 | Native Extension が Kernel 内部構造体へ直接アクセスせず、Event Gateway と Storage API のみで動作。 |
| **Phase 4** | Sandboxed Extension Runtime (WASM) | Phase 0 PoC（`t2`/`t3`）の結論を踏まえ、Wasmtime Component Model + WIT ベースのホストランタイム（独立 crate）および**二層ネイティブ GPUI UI サーフェス**（Declarative UI `WASM → gpui-component` + `ContentMask` 制約付き Batched GPUI `canvas`、WebView 不採用）を実装。専用バックグラウンドワーカー＋ダブルバッファリング、3 段階フレームスロットリング、Manifest ローダー、Capability 承認 UI、fuel/epoch/メモリ/WIT ペイロード上限、`Faulted` 隔離を導入。 | 本体再ビルドなしでローカル `.wasm` Extension をロード・有効化・無効化・アンインストール可能。 |
| **Phase 5** | 第三者事例（ゲーム等）・SDK/CLI・ローカル配布 | サンプル Sandboxed Extension（例: 休憩用ローカルミニゲーム、カスタムワークスペースパネル）の実装で API の実用性を検証。Extension 作成用テンプレート/CLI と、ローカルファイル/Git リリースからの手動導入フロー（テレメトリなし・アカウント不要）を整備。 | コミュニティ開発者がドキュメントとテンプレートのみで新規 Extension を作成・導入可能。 |

---

## 7. Phase 1 実装結果 / As-built

2026-12-08 のユーザー承認に基づき、Phase 1 最小スライスをブランチ `quest/ext-t9-integ` に統合・実装した。

### 7.1 実装コミット一覧

| タスク | コミット | 主な実装内容 |
| --- | --- | --- |
| `t6` | `e642f1f` | `same-core::extensions`（`ExtensionId`、`ExtensionDescriptor`/TOML パーサー、`ExtensionRegistry`）、SQLite `user_version` v7→v8（`extensions` / `extension_migrations`）、`SameEvent::ExtensionStateChanged`、`Storage::pause_all_active_quest_runs_for_disable()`（`DisableQuestRunsReport`）、`Storage::apply_retention(..., include_quests)` ゲート、統合テスト追加 |
| `t7` | `ee07bf0` | `PromptMcpContext` / `McpScopeContext` / `NativeMcpPolicy` への `quest_extension_enabled` 追加、`McpScope::Quest` スキップ、`is_quest_native_tool_name()` トップレベルガード、`call_native_tool()` および `McpGatewayServer::list_tools()` のライブ SQLite `extensions` 検証（Fail-Closed）、E2E テスト追加 |
| `t8` | `f3b93da` | `Settings → Extensions` 画面（`app/extensions.rs`）、Human-in-Control 無効化確認ダイアログ、アトミック無効化/再有効化ライフサイクル、`nav` / `quest` ストリップ / `quest_board` / `global_inbox` / `command_palette` / `handle_same_event` / `send_prompt`（Fail-Closed Read Only + 通知バナー）/ `retention` / 無音 startup recovery の各ゲート実装 |
| `t9` | `09c6590` | `same-app` のプロンプト/ランタイム配信 5 箇所へ Fail-Closed のライブ SQLite チェック（`quest_extension_enabled_from_storage()`）を配線し、無効化/再有効化・ストラディングゼロ・データ非削除・MCP ライブ DB 遮断の統合テストを拡充 |
| `t11` | `6c6f218` | ブランチ統合（`quest/ext-t1-design` → `195eb2c`、`quest/ext-t3-gpui-canvas` → `653cbdc`、`ci/3os-workflow` → `b50b2bd`）および `t10` レビュー指摘 3 点の修正: (1) Windows MCP テストの `temp_dir` 化 (`same-agent/src/mcp.rs`)、(2) バックグラウンド retention の Fail-Closed 化（`.unwrap_or(false)` in `app/retention.rs`）、(3) 全ワークスペース横断の稼働中 Quest/Task カウント `Storage::count_active_quest_runs_and_tasks()` とマルチワークスペーステスト追加 |

### 7.2 ユーザー決定事項の記録（2026-12-08）

冒頭「ユーザーレビュー向け決定事項」の 4 項目は 2026-12-08 に以下の通り確定した:

1. **決定 1 = 案 A**: `same.quest` 無効化中の Quest 紐付きセッションは Fail-Closed Read Only（`ApprovalMode::Plan`, `read_only = true`, `allow_quest_planning_mutations = false`）のまま送信を許可し、非ブロッキング通知バナーを表示する（Quest コンテキスト/ツールは一切注入しない）。
2. **決定 2 = `wasmtime`（trimmed features）+ Component Model / WIT**: Phase 4 以降の Sandboxed Extension ランタイムとして選定。
3. **決定 3 = 二層ネイティブ GPUI（WebView 不採用）**: Phase 4 以降の Sandboxed Extension UI サーフェスとして Declarative UI（`WASM → gpui-component`）+ `ContentMask` 制約付き Batched GPUI `canvas` を採用し、Embedded WebView は不採用。
4. **決定 4 = Phase 1 スコープおよび SQLite SoT 承認**: 「拡張点が先、crate 分離は後」の Phase 1 最小スライス、および SQLite `extensions` テーブル（`user_version` v8）を単一の真実の源（SoT）とする方針を承認。

### 7.3 Phase 0 設計からの差分・補足（Deviations & Refinements）

Phase 1 実装では基本設計をすべて満たしつつ、安全性・一貫性向上のため以下の細部を拡充・調整した:

1. **`ExtensionId` バリデーション済み newtype の導入（§3.2(a) からの強化）**:
   - 設計案では `ExtensionDescriptor.id: String` としていたが、実装（`crates/same-core/src/extensions.rs`）では §5.1 の構文・長さ・予約名前空間ルールをデシリアライズ時から強制する `ExtensionId(String)` を導入し、`ExtensionDescriptor::validate()` で `official` フラグと `same.*` 名前空間の整合性も検証している。
2. **`SameEvent::ExtensionStateChanged` と `set_enabled` シグネチャ（§3.2(a) からの拡張）**:
   - `ExtensionRegistry::set_enabled(&self, storage: &Storage, events: Option<&EventBus>, id: &str, enabled: bool)` は任意の `EventBus` を受け取り、`SameEvent::ExtensionStateChanged { extension_id, enabled }` を発行して UI キャッシュ（`refresh_extensions_state()`）と同期する。
3. **Storage ヘルパーの追加（`get_extension_enabled` / `count_active_quest_runs_and_tasks` / `DisableQuestRunsReport`）**:
   - `Storage::is_extension_enabled()` は行未存在時に Fail-Closed（`false`）を返し、レジストリ側フォールバック用に `Storage::get_extension_enabled() -> Result<Option<bool>>` を分離した。
   - `Storage::count_active_quest_runs_and_tasks()`（`t11` で追加）により、無効化確認ダイアログが `pause_all_active_quest_runs_for_disable()` と完全一致する全ワークスペース横断の稼働中 Run/Task 件数を表示する。
   - `pause_all_active_quest_runs_for_disable()` は `recover_interrupted_runs_detailed()` と共通の `pause_active_quest_runs_tx()` ヘルパーを共有し、一時停止した各 Run へ `LeaderEventKind::RunInterrupted` 監査イベントを記録したうえで `DisableQuestRunsReport` を返す。
4. **プロンプト・ランタイム配信および Retention における Fail-Closed SQLite 直接参照（`t9` / `t11` 強化）**:
   - `same-app` の UI 描画は高速キャッシュ `is_quest_enabled()` を用いる一方、セキュリティ境界となる `send_prompt`・ランタイム配信 4 箇所（`quest_extension_enabled_from_storage()`）およびバックグラウンド retention（`app/retention.rs`）は SQLite `extensions` を直接参照し、DB 読取エラー時は Fail-Closed（`false`）とする。
5. **非同期 Leader Triage 完了の安全処理と UI 細部**:
   - `same.quest` 無効化後に遅延到着した `UiAsyncMsg::LeaderPermissionTriaged` は `on_leader_permission_triaged` を呼ばず `respond_permission(&request_id, None)` で安全に拒否/キャンセルする。
   - 無効化確認ダイアログの確定ボタン文言は稼働中 Run 有無で動的切替（「一時停止して無効化」/「無効化する」）、無効化中の Quest 紐付きセッションバナーには `Settings → Extensions` への直接遷移ボタンを添えた。
   - 同梱マニフェスト `BUNDLED_QUEST_MANIFEST_TOML` の `version` は `env!("CARGO_PKG_VERSION")` で本体バージョンと自動同期する。
