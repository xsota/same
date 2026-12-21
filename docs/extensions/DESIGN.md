# SAME Extension System — 設計書（Phase 0〜2）

- **対象バージョン基準**: SAME `v0.17.0` (`aa79f75`)
- **ステータス**: Phase 0 設計承認済み（2026-12-08）・Phase 1 最小スライス実装完了（As-built 記録済み）・**Phase 2 実装結果（§8–9、2026-12-11、`sessions.quest_id` は案 A）**
- **§2 インベントリの基準**: HEAD `v0.19.0` 以降（`20dd9bd`）。シンボル名で参照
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

## 2. Quest 結合インベントリ（HEAD `v0.19.0` 以降 `20dd9bd` 時点・シンボル名で参照）

> Phase 2 `t1` で再調査した（2026-12-11）。Phase 0 版の `file:line` 参照は行番号がずれるので、シンボル名に置き換えた。`(?<![Rr]e)[Qq]uest` のような部分一致では `request` / `UserQuestion` / `firstParty` まで拾ってしまうので、ここでは単語単位で目視確認した結果を載せる。
> **v0.17.0 からの主な変化**: `7998c76` で SAME の ReadOnly モードが廃止された（`prepare_mcp_delivery` は `McpScopeContext.read_only = false` 固定。Leader は `ApprovalMode::Plan` が既定）。`user_version` は **9** になった（v9: 旧 `WorkdirMode::ReadOnly` を `sessions` と `party_members` で `approval_mode = 'plan'` に移行）。`SettingsSection::Extensions` と `app/extensions.rs` は Phase 1 で追加済み。

### 2.1 SQLite スキーマ・外部キー・マイグレーション (`same-core::storage`)

1. **`sessions.quest_id` と、Kernel から Quest への FK**
   - `Storage::migrate` のベース DDL では `sessions.quest_id TEXT REFERENCES quests(id) ON DELETE SET NULL`。モデル側は `Session.quest_id: Option<String>`、API 側は `Storage::create_session(project_id, quest_id, ..)`。
   - **実測で分かったこと（Phase 2 の前提条件）**: `PRAGMA foreign_keys = ON` の下で `quests` テーブルが存在しないと、`sessions` への INSERT / DELETE は **値が NULL でも** `no such table: main.quests` で失敗する（SQLite 3.45 で確認）。つまり Quest テーブルを Kernel が作らなくなった時点で、Kernel 単体（`Storage::open_in_memory` を使う same-core テスト）はセッションを作れなくなる。**この FK は Phase 2 で必ず外す必要がある**（§8.3 を参照）。
   - 逆方向（Extension → Kernel）の FK: `quests.leader_session_id → sessions(id) ON DELETE SET NULL`、`party_members.session_id → sessions(id) ON DELETE SET NULL`、`quests.project_id → projects(id) ON DELETE CASCADE`。依存の向きとして正しいので Phase 2 でもそのまま残す。
2. **`Storage::migrate` の中にある Quest 9 テーブル**（Kernel と同じ `PRAGMA user_version` 系列）
   - ベース DDL: `quests`
   - v5: `quests` への ALTER 群、`quest_plans`、`quest_questions`
   - v6: `quest_runs`、`party_members`、`quest_tasks`、`task_attempts`、`quest_leader_events`
   - v7: `quests.parent_quest_id` などの ALTER、`quest_runs` への ALTER、`quest_member_instructions`
   - v8: `extensions` / `extension_migrations` を作成し、`('same.quest', enabled=1)` と `('same.quest', version=1)` を**シード**する
   - v9: `UPDATE party_members SET approval_mode='plan'`。`session_workdirs.mode='read_only'` を `shared` に書き換える**前に**実行する必要がある
   - バージョンなしの ALTER（ラダーの後で毎回チェック）: `quests.archived` / `quests.archived_at`（`sessions.archived_at` / `projects.scratch` と同じループ）
3. **Quest の永続化メソッド（すべて `impl Storage`。`Storage.conn` は `pub(crate)`）**
   - `storage.rs`: `create_quest`, `create_quest_clarifying`, `list_quests`, `list_child_quests`, `extract_quest_inheritable_snapshot`, `create_inherited_quest`, `load_quest_consolidation_input`, `get_quest`, `get_quest_scoped`, `set_quest_leader_session`（`quests` と `sessions.quest_id` を 1 つのトランザクションで更新）, `update_quest_definition`, `transition_quest_status`, `propose_quest_plan`, `propose_party_member_change`, `list_quest_plans`, `get_latest_quest_plan`, `approve_quest_plan`, `reject_quest_plan`, `update_quest_plan_summary`, `add_quest_question`, `answer_quest_question`, `dismiss_quest_question`, `list_quest_questions`, `delete_quest`
   - `Storage::rebase_scratch_workdirs`（`ensure_scratch_project` のトランザクション内で呼ばれる）が `sessions.quest_id` と `party_members.workdir_path` / `quests` を直接参照している。
   - `storage_runtime.rs`（モジュールは `mod storage_runtime;` で非公開、`impl Storage` の pub メソッドが 47 個）: `start_quest_run` から `record_leader_completion_report` まで。起動時リカバリの `recover_interrupted_runs_on_startup` / `recover_interrupted_runs_detailed`、Phase 1 の `pause_all_active_quest_runs_for_disable` / `count_active_quest_runs_and_tasks` もここにある。

### 2.2 イベントバス (`same-core::events`)

- `SameEvent` には Quest 専用の 6 バリアント（`QuestUpdated`, `QuestPlanProposed`, `QuestPlanApproved`, `QuestQuestionAdded`, `QuestRunUpdated`, `QuestTaskUpdated`）がある。
- **再調査で分かったこと**: この 6 バリアントは**どこからも発行されていない**（全クレートを検索してもヒットするのは `SameAppView::handle_same_event` の match アームだけ）。Quest 画面の更新は実際には `ToolCallUpdated` を見て行っている（`runtime::is_quest_live_refresh_tool` / `is_dynamic_runtime_dispatch_tool`）か、UI 操作の後に `refresh_quest_state_for_quest()` を直接呼んでいる。`same mcp serve` は別プロセスなので、Native MCP の Quest 書き込みは EventBus に乗らない。
- Kernel 汎用のバリアントとして `ExtensionStateChanged { extension_id, enabled }`（Phase 1）がある。

### 2.3 Native MCP ツール・ポリシー・スコープ解決 (`same-core::mcp` / `same-mcp`)

- `McpScope::Quest`（`as_str` = `"quest"`。`mcp_servers.scope` と `mcp_server_assignments.scope` に永続化されている）
- `same_mcp::resolver`
  - `McpScopeContext` の `quest_id`, `native_role`, `allow_quest_planning_mutations`, `task_id`, `attempt_id`, `allow_task_reporting_in_read_only`, `quest_extension_enabled`
  - `resolve_from_parts` の `scope_chain`（Global → Workspace → Project → **Quest** → Session）と `in_scope` の `McpScope::Quest` 分岐
  - `NativeMcpPolicy` を組み立てる部分の Quest 分岐（`allow_memory_propose` が `native_role != PartyMember` を条件に含む点も Quest 固有）
- `ResolvedMcpPolicy` は `McpProfile.policy_json`（`mcp_profiles` テーブル）に JSON として永続化され、`fingerprint()` は `serde_json::to_vec(&self.native)` のバイト列をハッシュしている。
- `same_mcp::native`
  - `NativeMcpRole { StandardSession, PartyLeader, PartyMember }`（serde は snake_case: `"standard_session" | "party_leader" | "party_member"`）
  - `NativeMcpPolicy` の Quest フィールド: `quest_id`, `role`, `allow_quest_mutations_in_read_only`, `task_id`, `attempt_id`, `allow_task_reporting_in_read_only`, `quest_extension_enabled`（`default_true`）
  - ポリシー判定: `has_quest_tools`, `can_mutate_quest`, `has_task_tools`, `can_report_task`, `has_any_tools`（Quest/Task ツールの有無を OR している）
  - `is_quest_native_tool_name`（15 ツール名）、`is_native_tool_name`
  - `list_native_tools`（Quest ツールのスキーマも静的に持つ）
  - `call_native_tool`（スナップショットによるゲート）と `execute_native_tool_blocking`（ライブ DB による Fail-Closed ゲート + 15 ツールの巨大な `match`）
  - 補助関数: `classify_leader_error`, `verify_active_leader_quest`, `resolve_task_in_run`, `parse_artifacts_arg`
- `same_mcp::gateway`
  - `GatewayInner.native`
  - `McpGatewayServer::rebuild_exposed_tools`（`list_native_tools` を呼ぶ）
  - `McpGatewayServer::is_quest_extension_live_enabled`
  - `ServerHandler::list_tools`（Quest ツールを除外）と `call_tool`（`is_native_tool_name` で分岐）
  - `serve_profile_stdio(profile_id, db_path)`（中で `Storage::open` を呼ぶので **`same mcp serve` プロセスでもマイグレーションが走る**）
- `same-acp`: `classify_read_only_permission` はプレフィックス（`mcp_same_*` など）しか見ていない。Quest ツール名が出てくるのは `#[cfg(test)]` の中だけ。

### 2.4 Agent Runtime・Prompt コンテキスト・Memory 統合・Leader Triage

- **`same_agent::PromptMcpContext`**
  - Quest 関連フィールド: `quest_id`, `native_role`, `task_id`, `attempt_id`, `quest_extension_enabled`
  - `prepare_mcp_delivery` が `McpScopeContext` にこれらを詰め替える。
  - 構築箇所は same-app に 5 つ: `SameAppView::send_prompt`（Chat / Leader）と `app/runtime.rs` の Member / Leader への配信 4 箇所。どこも `quest_extension_enabled_from_storage()`（ライブ DB、読み取りエラー時は `false`）を使っている。
- **Memory 統合**
  - `MemorySourceKind::QuestExtracted`（`memories.source_kind = 'quest_extracted'`）
  - `same_core::consolidation` の `QuestConsolidationInput`, `build_quest_consolidation_prompt`, `apply_quest_consolidation_plan`（`source_ref` の接頭辞は `"quest:<id>"`）
  - Kernel 側の汎用実装は非公開の `apply_consolidation_plan_with_source`
  - `same_agent::consolidation` の `consolidate_quest`, `apply_and_record_quest`（`memory_consolidation_runs.summary = "quest:<id>"`）、`ConsolidationOutcome.quest_id`
  - one-shot 実行器 `run_isolated_oneshot` は**非公開**
- **Leader Triage**: `same_agent::consolidation` の `LeaderPermissionTriageDecision`, `LeaderPermissionTriageInput`, `LeaderPermissionTriageResult`, `triage_member_permission`
- **呼び出し元**: `consolidate_quest` / `triage_member_permission` / `recover_interrupted_runs_detailed` を呼んでいるのは **same-app だけ**（`app/runtime.rs` と `SameAppView::new`）。Kernel の中からは呼ばれていないので、フックを作らずに移動できる。
- **Quest ドメイン（same-core）**
  - `models.rs`: `Quest`, `QuestStatus`
  - `quest.rs`: `QuestContextBuilder`, `validate_quest_plan`, `build_inherited_quest_fields`, `same_party_leader_system_skill_md` など
  - `runtime.rs`: `QuestRun`, `PartyMemberRuntime`, `QuestTaskRuntime`, `TaskAttempt`, `LeaderEvent*`, `MemberInstruction`, `TaskContextBuilder`, `StartupRecoveryReport`, `DisableQuestRunsReport` など
  - これらはすべて `same_core::lib` から再エクスポートされている。

### 2.5 Retention / Scratch (`same-core` / `same-app`)

- **`same_core::retention`**
  - 定数: `QUEST_EXECUTING`, `QUEST_HAS_WORKTREE`, `FINISHED_QUEST_STATES`
  - `Storage::apply_retention(.., include_quests)`: Quest のアーカイブと「`quest_id IS NULL` の単独セッション」のアーカイブを 1 つのトランザクションで行う
  - `list_archived`（`ArchivedKind::Quest` との UNION）
  - Quest 用: `restore_quest`, `delete_archived_quest`, `set_quest_pinned`, `quest_session_ids`
  - `delete_quests`（そのセッションも削除）
  - `set_session_pinned`: ピン留めしたセッションの親 Quest と兄弟セッションを、同じトランザクションでアーカイブ解除する
  - `retention.rs` の中で `sessions.quest_id` を参照している SQL は 12 箇所（テストを含む）
- **`same_core::scratch`**
  - `SCRATCH_QUESTS_DIR = "quests"`（ディスク上のレイアウト `<root>/quests/<quest_id>` は `session_workdirs.path` と `party_members.workdir_path` に永続化されている）
  - 関数: `scratch_quest_dir`, `scratch_workdir(root, session_id, quest_id)`, `scratch_session_base`
- **same-app**
  - `app/retention.rs`: `ArchivedKind::Quest` の UI、Fail-Closed な `include_quests` 判定
  - `remove_scratch_quest_dir_if_unused`（`app/parallel.rs`）

### 2.6 `same-app` の閉じた Enum・`handle_same_event` フック・起動時リカバリ

1. **閉じた Enum**
   - `MainView { Chat, QuestBoard, Settings }`
   - `SettingsSection`（`Extensions` は Phase 1 で追加。Quest 専用のセクションはない）
   - `PaletteCommand`: Quest 固有は `OpenBoard`, `BackToChat`, `BoardTab(QuestBoardTab)`, `QuestPrimary(QuestPrimaryAction)`, `ReviewPlan`。`PaletteContext` も Quest の状態を直接持っている
   - `InboxKind`: Kernel 由来は `Permission`, `UserInput`, `Alert`。Quest 由来は `Worktree`, `Quota`, `PlanApproval`, `Completion`, `Question`, `Recovery`, `Triage`。`QuestDigest` キャッシュに依存している
2. **`SameAppView::handle_same_event` のフック**（いずれも `is_quest_enabled()` でゲート済み）
   - `ToolCallUpdated` → `is_quest_live_refresh_tool` / `is_dynamic_runtime_dispatch_tool` → `on_leader_dynamic_runtime_tool_completed` / `refresh_quest_state_for_session`
   - `ApprovalRequested` → `try_handle_quest_member_permission`
   - `ApprovalWithdrawn` → `quest_ui.triaging_permissions` を掃除
   - `SessionCompleted` / `SessionCancelled` / `SessionFailed` → `on_quest_runtime_session_finished`
   - 一度も発行されない `SameEvent::Quest*` の match アーム
3. **起動・実行ポリシー**
   - `SameAppView::new` は `recover_interrupted_runs_detailed()` を無条件に呼び、`apply_startup_recovery_report` が無効化中は通知を出さない。
   - `send_prompt` は `quest_extension_enabled_from_storage()` が `false` のとき、Quest コンテキスト / Leader スキル / Quest MCP を注入しない（`native_role = StandardSession`）。この場合は `render_disabled_quest_session_banner` を表示する。
   - ReadOnly 廃止後、無効化中の Quest 紐付きセッションの安全境界は「保存済みの `approval_mode`（Leader は既定で Plan。v9 で旧 ReadOnly は Plan へ移行済み）＋ Quest ツール非公開」になっている。Phase 2 ではこの HEAD の挙動をそのまま保つ（意味は変えない）。
   - `app/quest.rs`: `PendingQuestConfirm`, `QuestPrimaryAction`, `promote_current_session_to_quest`, `handover_quest_leader`
   - `app/nav.rs`: `Chat | Board` の切替、Quest グループ
   - `app/quest_board.rs` + `quest_board/{dag,inbox}.rs`、`app/plan_review.rs`、`app/runtime.rs`（オーケストレーター）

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
| **Phase 2**（設計: §8、実装結果: §9） | Quest の crate 物理分離とデータ境界整理 | `crates/same-ext-quest` を切り出し、UI は `same-app/src/app/ext/quest/` に集約。`same-core` / `same-mcp` / `same-agent` から Quest 固有型・ツール・プロンプトを移動。`sessions.quest_id` の扱い整理（疎結合リンクまたは拡張リンクテーブルへの無停止マイグレーション検証）。UI 登録口（`MainView` / `SettingsSection` / `PaletteCommand` / `InboxKind`）を enum 直書きから登録テーブルへ段階移行。 | `same-core` / `same-mcp` / `same-agent` に Quest 固有シンボルが残らない。既存 DB の無停止移行テスト通過。 |
| **Phase 3** | Event Gateway & Storage Namespace | `SameEvent` のうち外部公開可能なイベントをサニタイズ・トピック化し、購読フィルタ・レート制限を備えた Event Gateway を導入。`ExtensionEvent` はここで扱う（2026-12-11 ユーザー決定、§8.2-D）。Extension 単位の隔離ストレージ（専用 SQLite ファイルまたはプレフィックス付き KV）を実装。 | Native Extension が Kernel 内部構造体へ直接アクセスせず、Event Gateway と Storage API のみで動作。 |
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

---

## 8. Phase 2 設計（案）— `same.quest` の crate 物理分離（Phase 2 `t1` 成果物 / 2026-12-11）

> **ステータス: 案（Leader レビュー前）。§8.3 の `sessions.quest_id` 方針はユーザー決定により案 A を採用。**
> 前提として §2 の HEAD インベントリを使う。互換性制約（Quest 目標の Constraints）で変えないものは次のとおり。
> - MCP ツール名 `quest_*` / `party_*` / `task_*`
> - `McpScope` の `"quest"`
> - 永続化済みの `NativeMcpRole` の値
> - `memories.source_kind = 'quest_extracted'`
> - Quest 9 テーブルの名前とデータ
> - v8（と HEAD の v9）DB からの無停止アップグレード
> - Phase 1 の無効化・再有効化と Fail-Closed の挙動
>
> 新しく入れる拡張点は、same.quest が実際に使うものに限る。

### 8.0 設計原則（Phase 2 版）

1. **フックは「Kernel のコードが呼び出し元になっている箇所」にだけ入れる。** same-app だけが呼んでいる処理（`consolidate_quest`、`triage_member_permission`、起動時リカバリ、Quest retention）は、フックを作らずに `same-ext-quest` へ移し、same-app の `app/ext/quest/` から直接呼ぶ。
2. **組み立て場所（Composition Root）は same-app の 2 箇所**とする。GUI の `SameAppView::new` と、CLI の `run_mcp_serve_cli` → `serve_profile_stdio` の 2 つで、どちらも同じ `same_ext_quest::register(..)` を通す。`same mcp serve` も `Storage::open` でマイグレーションを実行するので、マイグレーション・ツールプロバイダ・ストレージフックの登録は**両方の経路で同じ内容**にしなければならない。
3. **Fail-Closed は Kernel 側に残す。** Kernel のディスパッチャは、プロバイダの `extension_id` をキーにライブの `extensions` テーブルを確認する。拡張の実装に任せない。
4. **登録済みかどうかと、有効かどうかは別物として扱う。** `same.quest` は常に静的リンクされて登録される。無効化中でもマイグレーションは走るが（データ保護）、ツール公開・プロンプト注入・UI・retention は止める（Phase 1 と同じ）。

### 8.1 (a) `same-ext-quest` の設計時の crate 構成と依存方向

```text
same-core ◄── same-acp ◄── same-mcp ◄── same-agent
    ▲            ▲            ▲             ▲
    └────────────┴────────────┴─────────────┤
                                    same-ext-quest   (新規: crates/same-ext-quest)
                                            ▲
                                        same-app     (Composition Root。app/ext/quest/ に UI とオーケストレーター)
```

- **禁止する依存**: `same-core` / `same-acp` / `same-mcp` / `same-agent` から `same-ext-quest` への依存（Cargo の依存グラフと §8.4 の検査で保証する）。
- **`same-ext-quest` が依存するもの**: `same-core`, `same-mcp`（`NativeToolProvider`, `rmcp::model::Tool`）, `same-agent`（`run_isolated_oneshot`、`PromptMcpContext` の拡張コンテキスト型）, `rusqlite`, `serde`, `serde_json`, `chrono`, `uuid`, `anyhow`, `tracing`。GPUI には依存しない（UI の crate 分離は次の Phase）。
- **モジュール構成（案）**:

| モジュール | 移動元（HEAD） | 内容 |
| --- | --- | --- |
| `lib.rs` | — | `EXTENSION_ID = "same.quest"`、同梱マニフェスト `MANIFEST_TOML`（`same_core::extensions::BUNDLED_QUEST_MANIFEST_TOML` から移動）、`register()` が返す `QuestExtension`（マイグレーション、ツールプロバイダ、ストレージフックをまとめたもの） |
| `model.rs` | `same_core::models::{Quest, QuestStatus}`、`same_core::quest`、`same_core::runtime` | ドメイン型、Plan の検証、継承、DAG、各種 Prompt ビルダー、`same_party_leader_system_skill_md` |
| `schema.rs` | `Storage::migrate` の v5–v7 と、Quest 列のバージョンなし ALTER | `MIGRATIONS: &[ExtensionMigration]`（§8.2-B） |
| `store/mod.rs`, `store/quest.rs`, `store/runtime.rs`, `store/retention.rs` | `storage.rs` の Quest メソッド群、`storage_runtime.rs`、`retention.rs` の Quest 部分 | 拡張トレイト `QuestStore`（`impl QuestStore for Storage`）。呼び出し側は `use same_ext_quest::QuestStore;` を足すだけで `storage.get_quest(..)` のまま使える |
| `mcp.rs` | `same_mcp::native` の Quest 部分 | `QuestToolProvider: NativeToolProvider`（15 ツール）、`QuestPolicyFields`（§8.2-C） |
| `agent.rs` | `same_agent::consolidation` の Quest 部分、`same_core::consolidation` の Quest 部分 | `consolidate_quest`、`triage_member_permission` とその型、`QuestConsolidationInput`、`build_quest_consolidation_prompt` |
| `scratch.rs` | `same_core::scratch::scratch_quest_dir` と `rebase_scratch_workdirs` の `party_members` 部分 | `scratch_quest_dir`、`QuestStorageHooks: SessionGroupHooks` |

- **same-app 側**（GPUI に依存するため same-app に残し、`app/ext/quest/` にまとめる）:
  - `app/ext/mod.rs`: 登録テーブル（§8.2-G）
  - `app/ext/quest/` 配下: `mod.rs`（登録）、`chat_strip.rs`（← `app/quest.rs`）、`board/`（← `app/quest_board.rs` と `quest_board/`）、`plan_review.rs`、`runtime.rs`（← `app/runtime.rs`）、`inbox.rs`（← `global_inbox.rs` の `QuestDigest` 部分）、`palette.rs`、`nav.rs`、`retention.rs`
  - `app/extensions.rs`（Settings → Extensions、汎用）は Kernel 側の UI として残す。

### 8.2 (b) Kernel 拡張点の最小設計

実装時の登録口と設計からの変更は §9.1–9.2 を参照。

#### A. Storage アクセス API（same-core）

`impl Storage` は別 crate から inherent メソッドを追加できない。また `Storage.conn` は `pub(crate)`。そこで、Official Native Extension 用の**最小限の公開アクセサ**を足す（Phase 3 で名前空間付きの Storage API に置き換える予定。それまでの暫定 API であることを doc に書く）。

```rust
impl Storage {
    /// Official Native Extension 用。クロージャの中で別の `Storage` メソッドを呼ぶとデッドロックする
    /// （Mutex は再入不可）。トランザクションの中では `*_tx` 系の自由関数だけを使う。
    pub fn with_conn<R>(&self, f: impl FnOnce(&rusqlite::Connection) -> anyhow::Result<R>) -> anyhow::Result<R>;
    pub fn with_tx<R>(&self, behavior: rusqlite::TransactionBehavior,
                      f: impl FnOnce(&rusqlite::Transaction<'_>) -> anyhow::Result<R>) -> anyhow::Result<R>;
}
// Kernel テーブルをまたぐ操作を拡張の単一トランザクションに含めるための、Kernel 公開ヘルパー（自由関数）
pub fn set_session_group_tx(tx: &Transaction, session_id: &str, group_id: Option<&str>) -> Result<()>;
pub fn delete_sessions_tx(tx: &Transaction, ids: &[String]) -> Result<()>; // retention.rs の delete_sessions を昇格
```

- `set_quest_leader_session` は `quests` と `sessions.quest_id` を、`delete_quests` は `sessions` と `mcp_*` と `quests` を同じトランザクションで更新している。移動後も `with_tx(Immediate, |tx| ..)` の中で、ext の SQL と上の Kernel ヘルパーを組み合わせて**単一トランザクションを保つ**。

#### B. Extension 単位マイグレーション（Quest 9 テーブルの所有を移す）

```rust
pub struct ExtensionMigration {
    pub version: i64,                         // extension_migrations.version
    pub description: &'static str,
    pub apply: fn(&rusqlite::Transaction<'_>) -> anyhow::Result<()>,
}
pub struct ExtensionSchema { pub extension_id: &'static str, pub migrations: &'static [ExtensionMigration] }

pub struct StorageExtensions<'a> {
    pub schemas: &'a [ExtensionSchema],
    pub group_hooks: Vec<Arc<dyn SessionGroupHooks>>,   // §8.2-F
}
impl Storage {
    pub fn open(path) -> Result<Self>;                         // Kernel のみ（same-core のテスト用）
    pub fn open_with(path, ext: StorageExtensions) -> Result<Self>; // same-app の 2 つの Composition Root はこちら
}
```

- **実行順序**:
  1. Kernel のラダー（v1–v9、新設の v10）
  2. バージョンなしの Kernel ALTER
  3. 登録済みスキーマの `migrations` をバージョン昇順に、それぞれ `BEGIN IMMEDIATE` → `extension_migrations` に記録があるか再確認 → `apply` → `INSERT INTO extension_migrations` → `COMMIT`
  - 有効か無効かに関係なく実行する。`same mcp serve` と GUI が同時に起動しても、二重チェックがあるので 1 回しか適用されない（既存の v5 以降と同じパターン）。
- **`same.quest` マイグレーション v1 の定義（ベースライン）**: 「Kernel ラダー v1–v7 とバージョンなし ALTER（`quests.archived` / `archived_at`）を通った後の Quest スキーマ」と定義する。中身は**冪等**にする: 9 テーブルを `CREATE TABLE IF NOT EXISTS`（最終形）で作成し、`quests` / `quest_runs` に足りない列を `pragma_table_info` で調べて ALTER し、インデックスを `CREATE INDEX IF NOT EXISTS` で作る。
- **v8 シードの扱い（重要）**:
  - HEAD の v8 ステップは `('same.quest', 1)` をシードしている。このため、v8 以降で作られた**既存 DB** には v1 の適用記録がすでにあり、再実行されない（9 テーブルはすでに存在するので正しい）。
  - Phase 2 では v8 ステップから **`same.quest` のシード 2 行を削除する**。そうしないと、新規 DB でも v1 の記録だけが先に入り、テーブルが一度も作られなくなる。
  - **代わりのシード処理は `Storage::open_with` に置く**。`ExtensionSchema` に `default_enabled: bool` を追加し、`open_with` が手順 3 の直前に `INSERT OR IGNORE INTO extensions(id, enabled, updated_at) VALUES (schema.extension_id, schema.default_enabled, now)` を実行する。GUI と `same mcp serve` はどちらも `open_with` を通るので、両方の経路で同じシードになる。既存 DB の有効/無効状態は `OR IGNORE` なので変わらない。
  - この処理がないと、`Storage::is_extension_enabled` は行がないとき `false` を返す（Fail-Closed）ため、**新規 DB では Quest が黙って無効になってしまう**。
  - **シードの削除・Kernel からの Quest DDL 削除・v1 ベースラインは同じタスク（t3）でまとめて入れる**。どれか 1 つだけ先に入ると、途中のコミットで Quest テストが無効状態やテーブル欠如で失敗する。

**移行元バージョンごとの挙動**:

| 移行元 | Kernel ラダー | `same.quest` v1 | 結果 |
| --- | --- | --- | --- |
| 新規 DB | v1–v10（Quest DDL なし、`sessions` に Quest への FK なし） | 未記録なので実行 → 9 テーブル作成 | ○ |
| v8 / v9（Phase 1 以降の実ユーザー） | v9（v8 の場合）→ v10 | 記録済みなのでスキップ | ○（データ不変） |
| v5–v7（Phase 1 より前） | v8（シードなし）→ v9 → v10 | 未記録なので実行 → 足りない表と列を補完 | ○ |
| v1–v4 | 同上 | 同上（`quest_plans` などを新規作成） | ○ |

- **v9 の `party_members` UPDATE は凍結した Legacy として Kernel に残す。**
  - 同じトランザクションで `session_workdirs.mode = 'read_only'` を消す前に実行しないと、Member の書き込み権限が昇格してしまう。Extension マイグレーション（Kernel の後に実行される）へ移すと、v8 から上がる DB でこの順序が崩れる。
  - そこで v9 ステップでは `party_members` の UPDATE を `EXISTS (SELECT 1 FROM sqlite_schema WHERE type='table' AND name='party_members')` で囲む。新規 DB と v6 より前の DB では何もしない。
  - これを許可リスト（§8.4）の L-1 とする。

#### C. Native MCP ツールプロバイダ登録と `NativeMcpPolicy` の拡張コンテキスト化（same-mcp）

```rust
pub trait NativeToolProvider: Send + Sync + 'static {
    fn extension_id(&self) -> &'static str;                 // "same.quest"
    fn owns_tool(&self, name: &str) -> bool;                // 15 ツール名（ext 側の静的リスト）
    fn has_tools(&self, policy: &NativeMcpPolicy) -> bool;  // has_quest_tools || has_task_tools 相当
    fn list_tools(&self, policy: &NativeMcpPolicy, read_only: bool) -> Vec<Tool>;
    fn call_tool_blocking(&self, name: &str, args: &Map<String, Value>, policy: &NativeMcpPolicy,
                          read_only: bool, storage: &Storage) -> NativeToolOutcome; // (CallToolResult, status, err)
}
#[derive(Clone, Default)]
pub struct NativeToolRegistry(Vec<Arc<dyn NativeToolProvider>>);
```

- **登録**: `McpGatewayServer::new(.., tools: NativeToolRegistry)`、`serve_profile_stdio(profile_id, db_path, ext: &StorageExtensions, tools: NativeToolRegistry)`。
- **Kernel ディスパッチ（Fail-Closed は Kernel 側）**:
  - `call_tool` では `registry.owner_of(name)` を引く。見つかったら、`policy.enabled` → `provider.has_tools(policy)`（**スナップショット上の拡張状態はプロバイダ側が判定する**。キーは不透明なマップの中にあり、Kernel は読めないため。same.quest の場合は `quest_extension_enabled` と role/ID の束縛）→ `storage.is_extension_enabled(provider.extension_id())`（ライブ。エラー時は拒否）の順に確認してから `spawn_blocking(call_tool_blocking)` を呼ぶ。ライブ DB による拒否メッセージは HEAD と同じ文言。
  - `list_tools` では、ライブ DB で無効になっているプロバイダのツールを除外する（`is_quest_extension_live_enabled` を `is_extension_live_enabled(id)` に一般化）。
  - `has_any_tools(&self, read_only, tools: &NativeToolRegistry)` は「Memory の条件」または `tools.any(|p| p.has_tools(self))`。
- **same-agent にもレジストリを渡す（必須）**: `prepare_mcp_delivery` は、外部サーバーが 0 件でかつ `policy.native.has_any_tools(false)` が偽のとき、Gateway を一切起動しない。レジストリを知らないままだと、Project Memory がオフの Party Member には Gateway も `task_*` ツールも渡らなくなる。対策として次の 2 つを行う。
  - `AgentManager` が `NativeToolRegistry` を保持する（same-app の `SameAppView::new` で注入）。
  - `prepare_mcp_delivery(ctx, provider, session_id, cwd, target, tools: &NativeToolRegistry)` が `has_any_tools(false, tools)` で判定する。
  - 回帰テスト: 「Memory オフの Party Member に Gateway が配信される」ケースを t4/t5 で追加する。
  - ツール名の衝突（Kernel の `memory_*` 同士、またはプロバイダ同士）は登録時に `panic` させる（静的リンクなので起動テストで検出できる）。
- **`NativeMcpPolicy` の JSON 互換**（`mcp_profiles.policy_json` と `fingerprint()`）:

```rust
#[derive(Serialize, Deserialize)]
pub struct NativeMcpPolicy {
    pub enabled: bool,
    pub project_id: Option<String>,
    pub session_id: Option<String>,
    #[serde(default)] pub role: NativeMcpRole,   // 不透明な文字列 newtype（#[serde(transparent)]）。Kernel が知る定数は STANDARD_SESSION だけ
    #[serde(default = "default_true")] pub allow_project_memory: bool,
    #[serde(default)] pub allow_personal_read: bool,
    #[serde(default)] pub allow_memory_read: bool,
    #[serde(default)] pub allow_memory_propose: bool,
    /// 拡張が所有するトップレベルのキー（same.quest の場合: quest_id, task_id, attempt_id,
    /// allow_quest_mutations_in_read_only, allow_task_reporting_in_read_only, quest_extension_enabled）
    #[serde(flatten)] pub extension: BTreeMap<String, serde_json::Value>,
}
```

- **互換性の根拠**:
  - 旧 JSON（`{"enabled":true,"project_id":"p","quest_id":"q","session_id":"s","role":"party_leader",…,"quest_extension_enabled":true}`）は、Kernel が知っているキーは型付きフィールドに、それ以外は `extension` マップに入る。ext 側の `QuestPolicyFields`（`#[derive(Deserialize)]`、`quest_extension_enabled` は `default_true`）が `serde_json::from_value(Value::Object(map))` で読み戻すので、**認可の判定は変わらない**。
  - `role` の値 `"standard_session" | "party_leader" | "party_member"` もバイト単位で同じ。
- **フィンガープリント**: フィールド順は「構造体の宣言順 → `BTreeMap` のキー順」になり決定的だが、**HEAD とはバイト列が変わる**。アップグレード後の最初のターンで、プール済みのエージェントプロセスが 1 回だけ再起動される（機能上の影響はない）。golden テストで「旧 JSON → 新しい構造体 → ext のフィールド」が同値になることを固定する。
- **リゾルバ（`McpScopeContext`）**: Quest フィールドを次の汎用コンテキストに置き換える。

```rust
pub struct ExtensionMcpContext {
    pub extension_id: String,              // "same.quest"
    pub role: NativeMcpRole,               // "party_leader" など
    pub scope_tier: Option<(McpScope, String)>, // same.quest の場合は (McpScope::Quest, quest_id)
    pub allow_memory_propose: bool,        // PartyMember は false（HEAD の `native_role != PartyMember` と同じ判定）
    pub policy_fields: BTreeMap<String, Value>, // NativeMcpPolicy.extension にそのまま入れる
}
// McpScopeContext.extension: Option<ExtensionMcpContext>
```

  - `resolve_from_parts` は純粋関数のままにする（`Storage` を受け取らない）。ライブ DB の確認は、`Storage` を持っている **`resolve_mcp_policy`** が行う。`ctx.extension` が `Some` でも `storage.is_extension_enabled(extension_id)` が偽またはエラーなら、`extension = None` にした `McpScopeContext` を `resolve_from_parts` に渡す。
  - `resolve_from_parts` は、`extension` が `Some` のときだけ `scope_tier` を `scope_chain` に挿入し、`policy_fields` と `role` をポリシーへ反映する。`None` のときは `role = STANDARD_SESSION`。
  - これは HEAD の `quest_extension_enabled == false` 時の挙動と同じで、Fail-Closed 側に倒れる。呼び出し側（`prompt_context`）でもライブ判定するので、HEAD と同様に二重のゲートになる。
  - `McpScope::Quest` のバリアントと `"quest"` という値は互換のため Kernel に残す（許可リスト C-1）。`in_scope` は `ctx.extension.scope_tier == Some((server.scope, server.scope_id))` で汎用的に判定する。
- **`PromptMcpContext`**（same-agent）: `quest_id` / `native_role` / `task_id` / `attempt_id` / `quest_extension_enabled` を削除し、`extension: Option<ExtensionMcpContext>` に置き換える。same-app の 5 つの構築箇所は `same_ext_quest::mcp::prompt_context(..)` を呼ぶ形にする。この関数は Fail-Closed のライブ判定 `quest_extension_enabled_from_storage()` が `false` なら `None` を返す。

#### D. ExtensionEvent の Phase 3 への延期（2026-12-11 ユーザー決定）

`ExtensionEvent` を Phase 2 の成功基準から外し、Phase 3 の Event Gateway で扱う。基準の HEAD（`20dd9bd`）では `SameEvent::Quest*` に送り手も受け手もなく、「利用例のない汎用 API は作らない」という制約に従い、未使用の 6 バリアントを削除した。t8 で追加された型、`quest.updated` の発行と購読も撤去した。UI 操作後は既存の同期リフレッシュを使い、MCP ツール完了時は `ToolCallUpdated` 経由で同期リフレッシュする。`ExtensionStateChanged` は Phase 1 の有効化・無効化通知に引き続き使う。

#### E. retention / scratch / consolidation / startup recovery の扱い（項目ごとの判断）

| 項目 | Kernel から呼ばれるか | Phase 2 の扱い |
| --- | --- | --- |
| **自動アーカイブ** (`apply_retention`) | same-app だけが呼ぶ | Kernel の `apply_retention(now, days, protected)` は単独セッション（`group_id IS NULL`）だけを扱う（引数 `include_quests` は削除）。Quest のアーカイブは `QuestStore::apply_quest_retention(..)` に移し、`app/ext/quest/retention.rs` が**有効なときだけ**呼ぶ（Phase 1 の `include_quests` によるゲートと同じ）。2 つの対象は互いに素なので、トランザクションを分けても結果は変わらない。 |
| **アーカイブ一覧・復元・削除** (`list_archived` / `restore_quest` / `delete_archived_quest` / `set_quest_pinned` / `quest_session_ids` / `delete_quests`) | same-app | ext に移動。Kernel の `ArchivedKind` から `Quest` を削除する。Archive 画面では、same-app の `ArchiveSource` 登録テーブル（§8.2-G）を使って Kernel のセッション一覧と ext の Quest 一覧を合成する。 |
| **`set_session_pinned` の親 Quest 復元** | **Kernel の中**（同じトランザクション） | フック `SessionGroupHooks::on_group_sessions_unarchived(tx, group_id)`（§8.2-F）。Kernel はグループの兄弟セッションをアーカイブ解除し、ext は `quests.archived = 0` にする。 |
| **scratch のパス張り替え** (`rebase_scratch_workdirs`) | **Kernel の中**（`ensure_scratch_project` のトランザクション） | フック `SessionGroupHooks::rebase_scratch_paths(tx, project_id, old_root, new_root)` で `party_members.workdir_path` を ext 側に移す。セッション側は Kernel の `scratch_group_dir(root, group_id)` を使い、`<root>/quests/<id>` のレイアウトは変えない（許可リスト C-4）。 |
| **Memory 統合** | same-app | `consolidate_quest` と、`QuestConsolidationInput` / `build_quest_consolidation_prompt` / `apply_quest_consolidation_plan` を ext に移す。Kernel 側は `apply_consolidation_plan_with_source` を `pub fn apply_consolidation_plan_as(storage, project_id, source_kind, origin_prefix, plan)` として公開し、`same_agent::run_isolated_oneshot` を `pub` にする（拡張点）。`ConsolidationOutcome.quest_id` は削除し、ext 独自の `QuestConsolidationOutcome` を使う。 |
| **Leader Triage** | same-app | 型と関数をすべて ext の `agent.rs` に移す（`run_isolated_oneshot` を使う）。Human in Control（Triage の結果が要確認なら必ずユーザーに上げる。`requires_user_confirmation` は迂回しない）の振る舞いは一切変えない。 |
| **起動時リカバリ** | same-app（`SameAppView::new`） | `QuestStore::recover_interrupted_runs_detailed` を ext に移し、`app/ext/quest::on_startup` から呼ぶ。HEAD と同じく**無効化中でも呼び出しは行い、通知だけ出さない**（`apply_startup_recovery_report` のゲートを維持）。 |
| **無効化時の一時停止** (`pause_all_active_quest_runs_for_disable` / `count_active_quest_runs_and_tasks`) | same-app | ext に移動。`app/extensions.rs` の無効化シーケンスは、登録テーブルの `on_disable` から呼ぶ。 |

#### F. `SessionGroupHooks`（same-core。Kernel が呼び出し元になる 2 箇所だけ）

```rust
pub trait SessionGroupHooks: Send + Sync {
    fn rebase_scratch_paths(&self, tx: &Transaction, project_id: &str, old_root: &str, new_root: &str) -> Result<()>;
    fn on_group_sessions_unarchived(&self, tx: &Transaction, group_id: &str) -> Result<()>;
}
```

- 登録は `Storage::open_with(.., StorageExtensions{ group_hooks })` で行い、Storage がフィールドとして保持する。これにより既存メソッドのシグネチャは変わらない。
- 拡張が有効か無効かに関係なく呼ぶ。データの整合性を保つための処理で、UI には出ないため。

#### G. same-app の登録テーブル（`app/ext/mod.rs`）

- `MainView { Chat, Settings, Extension(ExtViewId) }`
- `PaletteCommand { .., Extension(ExtCommandId) }`
- `InboxKind { Permission, UserInput, Worktree, Alert, Extension(ExtInboxKind) }`
- 描画、ナビゲーション、Palette、Inbox、ライフサイクルの呼び出しを `NativeUiExtension` にまとめ、`QuestUi` を静的な `NATIVE_UI_EXTENSIONS` に登録する。`SettingsSection` は既存の汎用 `Extensions` を使う。
- イベントでは `on_tool_call_completed`、`on_approval_requested`、`on_session_finished` を有効な拡張に配信する。承認取り下げと非同期結果は無効化後も所有者に届け、状態の破棄や権限要求の拒否を行う。
- **Human in Control**: Inbox と Palette からは Plan Review、完了確認、質問への回答画面を開く。Palette の Start/Pause/Resume は維持し、承認操作は各レビュー画面でユーザーが行う。

### 8.3 (c) `sessions.quest_id` の 2 案比較（**ユーザー決定事項**）

**前提（どちらの案でも必要）**: §2.1 の実測のとおり、FK `sessions.quest_id → quests(id)` が残っていると、Kernel は `quests` テーブルなしでは `sessions` を操作できない。**どちらの案でも `sessions` テーブルの再構築（SQLite 公式の 12 ステップ手順）による FK の除去が必要**になる（SQLite の `ALTER TABLE` では FK を外せない。`DROP COLUMN` も FK のある列には使えない）。

**検証済みの再構築手順**（実 v8 DB と v9 相当 DB で確認済み。`/tmp` 上の使い捨て DB で検証）:

```sql
-- 必ずトランザクションの「外」で実行する。トランザクション内の PRAGMA foreign_keys は無視される
PRAGMA foreign_keys = OFF;
BEGIN IMMEDIATE;
-- PRAGMA user_version を再確認（< 10 のときだけ以下を実行）
-- 案 A/B 共通: pragma_table_info(sessions) と目標列の共通部分だけをコピーする
-- （archived_at のようにバージョンなしで足される列があってもなくても動く）
CREATE TABLE sessions_new (
  id TEXT PRIMARY KEY,
  project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  quest_id TEXT,                       -- 案 A: FK なしで残す ／ 案 B: この行を削除
  title TEXT NOT NULL, provider_id TEXT NOT NULL, model TEXT, external_session_id TEXT,
  status TEXT NOT NULL DEFAULT 'idle', pinned INTEGER NOT NULL DEFAULT 0,
  archived INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  effort TEXT, approval_mode TEXT, handoff_mode TEXT, handoff_cutoff_message_id TEXT, archived_at TEXT);
INSERT INTO sessions_new (<共通列>) SELECT <共通列> FROM sessions;
DROP TABLE sessions;
ALTER TABLE sessions_new RENAME TO sessions;
CREATE INDEX IF NOT EXISTS idx_sessions_project ON sessions(project_id);
CREATE INDEX IF NOT EXISTS idx_sessions_active ON sessions(archived, status, updated_at);
CREATE INDEX IF NOT EXISTS idx_sessions_project_list ON sessions(project_id, archived, pinned DESC, updated_at DESC);
PRAGMA foreign_key_check;   -- 1 行でも返ったら ROLLBACK（旧スキーマのまま起動を続ける）
PRAGMA user_version = 10;
COMMIT;
PRAGMA foreign_keys = ON;   -- エラー時も必ず戻す（rusqlite ではスコープガードで復元する）
```

- 再構築が必要かどうかは汎用の条件で判定する: `pragma_foreign_key_list('sessions')` に `projects` 以外の親テーブルがあれば再構築する。新規 DB では最初から FK のない DDL で作るので、v10 はバージョン番号を上げるだけになる。Kernel のコードに `quests` という文字列は出てこない。
- v10 は、バージョンなしの `sessions` ALTER（`archived_at`）より**後**に実行するように並べ替える（あるいは列の共通部分だけコピーする方式で吸収する。両方実施する）。
- **実験結果**（seed: Quest 1 件、Leader と Member を含むセッション 3 件と、`messages` / `session_workdirs` / `provider_sessions` / `agent_runs` / `context_checkpoints` / `memory_consolidation_runs` の全子テーブル、`party_members.session_id`、`quests.leader_session_id`）:

| ケース | 子テーブルの件数 | `party_members.session_id` / `quests.leader_session_id` | `foreign_key_check` | インデックス 3 本 |
| --- | --- | --- | --- | --- |
| 案 A（v8 / v9 の両方） | 全件維持 | 維持 | 違反 0 | 維持 |
| 案 B（v8 / v9 の両方） | 全件維持 | 維持 | 違反 0 | 維持 |
| **誤り**: トランザクション内で `PRAGMA foreign_keys=OFF` | `messages` / `session_workdirs` / `provider_sessions` / `agent_runs` / `context_checkpoints` が **0 件** | **NULL 化** | 違反 0（検出できない） | 維持 |

  → `DROP TABLE` は暗黙の DELETE として CASCADE / SET NULL を発火させる。**`foreign_key_check` ではこのデータ消失を検出できない**ので、マイグレーションのテストでは子テーブルの件数を直接比較しなければならない（t8 の必須テスト）。

**比較表**

| 観点 | **案 A: FK を外した疎結合列（列名 `quest_id` は維持）** | **案 B: `extension_session_links` への無停止移行** |
| --- | --- | --- |
| 概要 | 列はそのままで FK だけを外す。Kernel では「拡張が所有するグループ ID（不透明な値）」として扱う（Rust 側は `Session.group_id`、`#[serde(rename = "quest_id")]`。SQL の列名は `quest_id` のまま） | 新しいテーブル `extension_session_links(session_id PK → sessions ON DELETE CASCADE, extension_id, owner_kind, owner_id, created_at)` を作って既存値を移し、`sessions.quest_id` は削除する |
| 移行 SQL | 上記の再構築（`quest_id TEXT` を残す）のみ | 再構築に加えて `CREATE TABLE extension_session_links …`、`CREATE INDEX (extension_id, owner_kind, owner_id)`、`INSERT … SELECT id,'same.quest','quest',quest_id,updated_at FROM sessions WHERE quest_id IS NOT NULL` を同じトランザクションで実行（検証済み） |
| **t2 フィクスチャ実測** | **成功**。v8 から **29.3 ms**、v9 から **18.0 ms**。既存の 2 件の関連付けと単独セッションの NULL を維持。旧形式の SELECT / INSERT を実行できた | **成功**。v8 から **26.7 ms**、v9 から **11.3 ms**。2 件を links に移し、NULL のセッションには links を作成しない。旧形式の SELECT / INSERT は列がなくなったため失敗 |
| **ロールバック（Phase 2 より前のバイナリへの戻し）** | **可能な見込み**。実測の範囲: (1) `user_version` 8 を作る手元のビルド（`target/debug/same`。v0.19 そのものではない）で v10 DB を開くと、マイグレーションをすべてスキップして正常に起動した。(2) 旧コードと同じ形の `SELECT … quest_id …` と `INSERT INTO sessions (…, quest_id, …)` を Python から実行して成功した。v0.19.0 正式ビルドでの GUI 確認結果は §9.3 | **不可**。上と同じ方法で、旧コードと同じ形の SELECT / INSERT が `no such column: quest_id` で失敗した（実測）。旧バイナリではセッションの一覧取得も作成もできなくなる見込み。戻すには DB のバックアップから復元するしかない |
| FK の再作成 | 不要。将来 Phase 3 の隔離ストレージで所有関係を作り直す | 不要（`links.session_id → sessions` は Kernel 内の FK なので可） |
| `ON DELETE SET NULL` の代わり | ext の `delete_quest` / `delete_quests` が同じトランザクションで `set_session_group_tx(…, None)` を呼ぶ。v10 DB を旧バイナリで開いて Quest を削除した場合に残る紐付けは、拡張スキーマの初期化後に解除する | ext が同じトランザクションで links を削除する（実測: links には Quest への FK がないので行が残る） |
| 影響範囲（Kernel） | `retention.rs` の SQL は**変更不要**（テストを含む 12 箇所すべてで列名が同じ。単独セッションの判定 `quest_id IS NULL` もそのまま）。Rust の `Session.quest_id` を `group_id` に、`create_session(.., quest_id, ..)` を `group_id` に改名 | `retention.rs` の 12 箇所（テストを含む）を JOIN / NOT EXISTS に書き換える。`create_session` / `list_sessions` / `get_session` / `row_to_session` と、`Session` 構造体からフィールドを削除。`rebase_scratch_workdirs` も JOIN に変更 |
| 影響範囲（same-app） | `session.quest_id` の参照 40 箇所（10 ファイル）を `group_id` に機械的に置換するだけ | 40 箇所すべてを links キャッシュ（`HashMap<session_id, quest_id>`）の参照に置き換える。同期（作成・昇格・引き継ぎ・削除）のずれが新しいバグの原因になる |
| 将来の拡張性 | 1 セッションが所属できる拡張グループは 1 つだけで、`extension_id` の区別もない（現状は same.quest しかないので問題にならない） | 複数の拡張がセッションを所有する形に対応できる（**現時点では利用例がない**） |
| リスク | 再構築そのもの（両案共通）。Kernel に列名 `quest_id` が互換識別子として残る（許可リスト C-3） | 再構築に加えて、ダウングレード不可、変更規模が大きい、キャッシュの不整合。§8.0 の「利用例のない汎用 API は作らない」制約と相性が悪い |
| 派生案 B′（列を残して links と二重管理） | — | ロールバックは可能になるが、v0.19 で書き込まれた行（links なし）と食い違う。修復処理も必要になるので推奨しない |

t2 では固定 v8 スキーマから、Quest 9 テーブル、セッション 3 件、子データ、`quest_extracted` メモリ、無効化済み `same.quest` を含む一時 DB を生成した。両案とも行の値、セッションのインデックス 3 本と逆参照を維持し、`foreign_key_check` の違反は 0 件だった。インデックス再作成を故意に失敗させた案 B では、v8 のデータ、スキーマ、FK の有効状態が復元された。

時間は Linux 上での単発計測で、FK の無効化からトランザクションのコミットと FK の再有効化までを含む。フィクスチャ生成、v8→v9、検証クエリの時間は計測外。実 DB の所要時間や案間の性能差はこの計測からは判断できない。v8 から直接再構築したケースは SQL 単体の比較用で、製品への適用時は v9 の権限移行を先に実行する。

**ユーザー決定: 案 A を採用。** v10 の FK 除去は t4 で実施済み。Rust では `Session.group_id` を使い、SQL の列名と serde のキーは `quest_id` を維持する。t7 では Quest 削除と紐付け解除の原子性を検証し、ストレージを開くたびに Quest が存在しないリンクを解除する。解除後のセッションは通常チャットの一覧と retention・復元の対象になる。送信時に Quest を解決できない場合は Quest のコンテキストと MCP スコープを付与しない。
- 理由 1: Phase 2 より前のバイナリへのロールバックが可能な見込み（旧スキーマと同じ形の SQL が通ることは実測済み。v0.19.0 正式ビルドでの GUI 確認結果は §9.3）。
- 理由 2: Kernel の retention SQL を変更せずに済み、same-app 側も機械的な改名だけで済む。
- 理由 3: 「利用例のない汎用化を避ける」制約に沿っている。
- 複数拡張によるセッション所有が必要になった時点で、Phase 3 の Extension 隔離ストレージ（名前空間付き）で `links` を導入する（案 B を Phase 3 に先送りする形）。
- 参考: `PRAGMA writable_schema` で `sqlite_schema` の DDL 文字列を直接書き換える方法（O(1)）も SQLite の公式文書に載っているが、失敗すると DB が壊れるので不採用とする。`sessions` は高々数千行なので、再構築のコストは無視できる。

### 8.4 (d) Kernel に残してよい文字列識別子（許可リスト）とシンボル検査の仕様

**許可リスト**（すべて互換性を理由にしたもの。それぞれ理由と、どの Phase で解消するかを書く）:

| ID | 場所（シンボル） | 識別子 | 理由 |
| --- | --- | --- | --- |
| C-1 | `same_core::mcp::McpScope::Quest` | `Quest` / `"quest"` | `mcp_servers.scope` / `mcp_server_assignments.scope` に永続化済み（変更不可の制約） |
| C-2 | `same_core::memory::MemorySourceKind::QuestExtracted` | `QuestExtracted` / `"quest_extracted"` | `memories.source_kind`（変更不可の制約） |
| C-3 | `same_core::storage` / `retention` の SQL、`rebuild_sessions.sql`、`Session.group_id` の `#[serde(rename)]` | `quest_id`（`sessions` の列名） | 案 A の場合のみ。v0.19 へのロールバック互換。Phase 3 で再検討 |
| C-4 | `same_core::scratch::SCRATCH_GROUPS_DIR` | `"quests"` | ディスク上のレイアウトが `session_workdirs.path` と `party_members.workdir_path` に永続化されている |
| L-1 | `Storage::migrate` の v9 ステップ（凍結した Legacy） | `party_members` | 権限昇格を防ぐ順序制約（§8.2-B）。存在チェックで囲む |

- **Kernel から出ていき、ext 側で値を変えずに保持するもの**（変更禁止。ext 側の golden テストで固定する）:
  - 15 個のツール名
  - `NativeMcpRole` の値 `party_leader` / `party_member`
  - `NativeMcpPolicy` の JSON キー（`quest_id` / `task_id` / `attempt_id` / `allow_quest_mutations_in_read_only` / `allow_task_reporting_in_read_only` / `quest_extension_enabled`）
  - `'same.quest'`
  - `source_ref` / `memory_consolidation_runs.summary` の接頭辞 `"quest:<id>"`
  - Quest 9 テーブル名

**シンボル検査の仕様**（`grep -P` は macOS で動かないので使わない。追加ツールもなしに 3 OS の CI で動くように、**Rust の統合テストとして実装する**）:

- **実行方法**: Linux・macOS・Windows の CI で `cargo test -p same-ext-quest --test kernel_boundary --locked -- --nocapture` を直接実行する。許可リスト外の残存、未使用の許可、禁止された依存が 1 件でもあると失敗する。
- **配置**: `crates/same-ext-quest/tests/kernel_boundary.rs`。`env!("CARGO_MANIFEST_DIR")/..` を基準に、`same-core` / `same-acp` / `same-mcp` / `same-agent` の `src/**/*.rs` と `src/**/*.sql` を走査する。`cargo test --workspace` で自動的に実行される。
- **字句処理**: 次の 3 つを区別できる最小の字句解析を行う。
  - `//`・`/* */`（入れ子あり）・doc コメント → **除外**（コメントは対象外）
  - 文字列リテラル（raw 文字列 `r#".."#` を含む）→ 中身を語に分割して検査
  - 識別子 → 語に分割して検査
- **語への分割**: `snake_case` は `_` で、`CamelCase` は大文字の境界で分割し、小文字に揃える（`QuestExtracted` は `quest` と `extracted` に、`firstParty` は `first` と `party` になる）。
- **違反の条件**:
  - (1) 単語 `quest` / `quests` が出現する（`request` や `UserQuestion` は語として一致しないので誤検知しない）
  - (2) 連続する語 `party` + {`leader`, `member`, `members`, `get`, `send`, `propose`} が出現する（`first` + `party` は対象外）
  - (3) 文字列リテラルの中身が、Quest 9 テーブル名または 15 ツール名と**完全に一致**する（`task_get` のように一般的な語だけでできた名前を捕まえるため）
- **テストコードの扱い**: `#[cfg(test)]` も**検査対象に含める**。`same-acp` の `classify_read_only_permission` のテストは `memory_get` と架空の `example_tool` に書き換える（Quest ツール名を使った委譲テストは ext 側に移す）。
- **許可リストの形式**: テスト内の定数 `&[("same-core/src/mcp.rs", "quest", "C-1 …")]` のように (ファイル, 語, 理由) で持つ。**使われていないエントリがあったらテストを失敗させる**（古いエントリを残さないため）。
- **依存の検査**: 同じテストで `cargo metadata` を実行し（JSON を `serde_json` で読む）、Kernel の 4 crate の依存に `same-ext-quest` がないことを確認する。

### 8.5 (e) 計画時のタスク分割 t2〜t9（大きなファイルを触るタスクは直列）

| タスク | 担当範囲 | 触る大きなファイル | 前提 |
| --- | --- | --- | --- |
| **t2** same-core Kernel 拡張点 | `with_conn` / `with_tx` / `*_tx` ヘルパー、`ExtensionMigration` / `ExtensionSchema` / `StorageExtensions` / `Storage::open_with`、マイグレーションランナー（`default_enabled` のシードを含む。この時点では登録されるスキーマはまだ 0 件）、v9 の存在ガード（L-1）、`sessions` の新しい DDL（FK なし）と **v10 再構築**（§8.3 で決まった案）、`SessionGroupHooks`、`Session.group_id` への改名、`apply_consolidation_plan_as` の公開、未使用の `SameEvent::Quest*` の削除、`scratch_group_dir`。マイグレーションテスト（新規 / v8 / v9 / v7 のフィクスチャ。子テーブルの件数比較、ロールバック検証）も含む。same-core の `extensions.rs` のテストに出てくる `same.quest` などのリテラルを、架空の ID（例: `dev.example.sample`）に書き換える | `storage.rs`、`retention.rs`、app 側の改名で `app.rs` | **ユーザーの quest_id 決定** |
| **t3** `same-ext-quest` crate の作成とドメイン・ストレージの移動 | crate の作成（workspace に登録）。**v8 シードの削除・Kernel からの Quest DDL 削除・`schema`（v1 ベースライン）と `default_enabled` シードの登録は、このタスクでまとめて入れる**（§8.2-B）。`model` / `store`（`QuestStore` トレイト。storage.rs の Quest メソッドと `storage_runtime.rs` 全体、retention の Quest 部分）/ `scratch` の移動、same-core の `quest.rs` / `runtime.rs` / `storage_runtime.rs` の削除と再エクスポート削除、same-app と same-mcp の `use` 修正、既存の Quest テスト（same-core の `storage.rs` / `storage_runtime.rs` / `retention.rs` 内のもの）を ext に移動。`BUNDLED_QUEST_MANIFEST_TOML` と `QUEST_EXTENSION_ID` も ext に移動 | `storage.rs`、`storage_runtime.rs`、`app.rs`（use の修正のみ） | t2 |
| **t4** same-mcp ツールプロバイダ化 | `NativeToolProvider` / `NativeToolRegistry`、`NativeMcpPolicy` の flatten 化と `NativeMcpRole` の newtype 化、`ExtensionMcpContext` とリゾルバ、gateway の汎用ライブゲート、15 ツールを `same_ext_quest::mcp` に移動、`serve_profile_stdio` と `run_mcp_serve_cli` での登録、`AgentManager` / `prepare_mcp_delivery` へのレジストリの受け渡し、旧 `policy_json` の golden テスト。same-mcp の `native.rs` / `resolver.rs` / `gateway.rs` にある Quest テストを ext に移動（Kernel 側に残すテストは架空のプロバイダを使う） | `native.rs`（3950 行）、`main.rs` | t3 |
| **t5** same-agent の汎用化 | `PromptMcpContext.extension`、`run_isolated_oneshot` の公開、`consolidate_quest` / Triage を ext に移動、`ConsolidationOutcome.quest_id` の削除、same-app の 5 つの構築箇所の差し替え（Fail-Closed は維持）。same-agent の `mcp.rs` の Quest テスト（`quest_extension_toggle_changes_delivery_hash_and_persisted_policy` など）を ext に移動するか、汎用の拡張コンテキストを使うテストに書き換える | `app.rs`（`send_prompt`）、`app/runtime.rs` | t4 |
| **t6** same-app の登録テーブル基盤 | `app/ext/mod.rs`（`NativeUiExtension`、`MainView::Extension`、`PaletteCommand::Extension`、`InboxKind::Extension`、イベントフックのディスパッチ）。UI ゲートと承認系操作を公開しないコマンド定義 | `app.rs`（`handle_same_event`、描画ディスパッチ） | t5 |
| **t7** Quest UI とオーケストレーターの移動 | `app/quest.rs` / `quest_board*` / `plan_review.rs` / `runtime.rs` / global_inbox の Quest 部分 / palette / nav / retention の Quest 部分を `app/ext/quest/` に移動し、登録テーブル経由に切り替え | `app.rs`、`quest_board.rs`（8879 行） | t6 |
| **t8** 境界検査と回帰テスト | §8.4 の `kernel_boundary.rs`、無効化・再有効化・Fail-Closed（ライブ DB / スナップショット / リゾルバ / UI）の回帰、移行テストの拡充、3 OS CI がグリーンであることの確認 | なし（テストのみ。`same-acp` のテスト書き換え） | t7 |
| **t9** ドキュメント・As-built・手動チェックリスト | DESIGN.md §8 を As-built 化、`docs/ARCHITECTURE.md` と README の更新、隔離した `XDG_DATA_HOME` / `XDG_CONFIG_HOME` 上での GUI 確認手順（v8 / v9 DB のコピーを使ったアップグレード確認、ロールバック確認） | なし | t8 |

- **直列順序**: t2 → t3 → t4 → t5 → t6 → t7 → t8 → t9。
  - `storage.rs` は t2・t3、`native.rs` は t4、`app.rs` は t2・t3・t5・t6・t7 が触るので、全体を直列にする。
  - 並列化できるのは t8 のテスト作成の一部（`kernel_boundary.rs` の字句解析部分）だけ。t3 の完了後に別ブランチで先に作り始めてよい。
- **計画時の各タスク共通の完了条件**（実際の統合検証と CI の実行時期は §9.3）:
  - `cargo build --workspace`、`cargo test --workspace`、`cargo clippy --workspace -- -D warnings` が通る
  - 既存の Quest 統合テストがすべて通る（移動したものを含む）
  - 本番の `same.db` には触れていない

### 8.6 リスクと検証チェックリスト（Phase 2）

1. **再構築によるデータ消失**: `PRAGMA foreign_keys=OFF` をトランザクションの外で設定し、確実に戻すこと。子テーブルの件数比較テストを必須にする（§8.3 の実験の「誤り」ケースをリグレッションテストとして固定する）。
2. **`same mcp serve` と GUI が同時にマイグレーションする**: `BEGIN IMMEDIATE` とバージョンの再確認で 1 回だけ適用されるようにする。古い `same mcp serve` プロセスがスキーマ変更後に `SQLITE_SCHEMA` を受けても、rusqlite が自動で再 prepare する。
3. **プール済みプロセスの 1 回だけの再起動**（フィンガープリントの変化）: 想定どおりの挙動としてリリースノートに書く。
4. **Fail-Closed の多重ゲート**（リゾルバ / スナップショット / Kernel ディスパッチのライブ DB / UI キャッシュ / `send_prompt` のライブ DB）が、汎用化した後もすべて残っていること。t8 で、HEAD のテスト（`quest_extension_disabled_policy_and_live_db_gating` など）を移して再現する。
5. **観察事項（Phase 2 のスコープ外。Leader への共有）**: ReadOnly 廃止（`7998c76`）により、Phase 1 の決定 1（無効化中の Quest 紐付きセッションは Read Only を強制）は、HEAD では「保存済みの `approval_mode`（Leader は Plan が既定）＋ Quest ツールとコンテキストの非公開」になっている。Phase 2 はこれを変えずに移すだけだが、決定 1 の文言との差分を As-built（t9）に記録することを推奨する。


## 9. Phase 2 実装結果 / As-built

### 9.1 crate と登録口

- `same-ext-quest` が同梱マニフェスト（`manifest.rs`）、Quest データ型・Plan・DAG（`models.rs`、`quest.rs`、`runtime.rs`、`scheduler.rs`）、SQLite スキーマとフック（`schema.rs`）、CRUD と Run の永続化（`storage_crud.rs`、`storage_runtime.rs`）、Agent 統合（`agent.rs`、`consolidation.rs`、`runtime_prompt.rs`）、15 個の MCP ツール（`mcp.rs`）を所有する。
- GUI と `same mcp serve` は同じ `same_ext_quest::storage_extensions()` と `same_ext_quest::mcp::native_tools()` を組み込む。GUI は `extension_registry()` と `NATIVE_UI_EXTENSIONS` も使う。
- `same-core` は `Storage::open_with`、マイグレーション、トランザクション、`SessionGroupHooks` を提供する。グループのパス更新、復元、アーカイブ、参照先を失ったセッションの整理は登録済みのフックへ委譲する。案 A により Rust の `Session.group_id` は既存の SQLite 列 `sessions.quest_id` に対応し、v10 で同列の Quest FK を外す。
- `same-mcp` は `NativeToolRegistry` と `NativeToolProvider` を提供する。プロファイルとライブの SQLite 状態を照合し、無効時と DB エラー時はツールの公開・実行を拒否する。`same-agent` は拡張 MCP コンテキストと隔離したワンショット実行を提供する。
- 無効中の Quest 紐付きセッションには保存済みの承認モードを適用し、Quest MCP と Quest コンテキストの注入を止める。Party Leader セッションの既定は委譲を行う Plan モード。再有効化で一時停止中の Run が自動再開することはない。

### 9.2 Phase 2 で残したもの／次の Phase で移すもの

- Palette の Start/Pause/Resume は Phase 1 から引き継いだ。Plan 承認・却下、完了確認、質問への回答は各レビュー画面でユーザーが操作する。
- 起動時のリカバリは `same-ext-quest` のストレージ処理を起動経路から直接呼ぶ。無効中も中断状態を修復し、通知を抑える。UI の `on_startup` フックと `ArchiveSource` は次の UI 分離で扱う。`app/retention.rs` には Quest の Archive 行操作とライブの有効判定が残る。
- Shell にはサイドバーの Quest 行、`nav` の `QuestRowSurface`、`chat_ui` の `on_quest_board`、`SameAppView` の `quest_ui` と `quest_board_ui`、無効化ダイアログの Quest 文言が残る。GPUI 側の crate 分離で移す。
- `ExtensionEvent` の扱いは §8.2-D の決定に従う。

### 9.3 統合検証と案 A のロールバック

- Linux で `cargo build --workspace --locked`、`cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked` が成功した（390 件成功、失敗 0 件、既存の ignore 26 件）。Kernel 境界検査は許可リスト外・未使用許可・禁止依存が各 0 件。CI の Linux・macOS・Windows マトリクスが Cargo で直接実行し、いずれかが 1 件でもあれば失敗する。リモート 3 OS CI の実行結果は、t10 の差分レビュー後にコミット・push した時点で確認する。
- Clippy は既存警告があるため `-D warnings` を付けずに実行する。Linux の警告診断は HEAD `20dd9bd` の 71 件から 65 件に減少した。Cargo の集計を含む `warning:` 行では 82 行から 78 行。今回の変更で増えた警告は 0 件。
- v8 / v9 のフィクスチャは `v8_upgrade_integration`、Phase 1 の無効化・再有効化とライブ MCP ゲートは `extensions_integration` と `gateway_e2e` で検証する。
- **案 A の GUI ロールバック確認（2026-12-11、Linux / WSLg）**。隔離 XDG のフィクスチャで、v8 から移行した v10 DB を公式 v0.19.0 Linux x86_64 ビルドで開いた。配布アーカイブの SHA-256 はリリースの `SHA256SUMS.txt`と一致した。画面記録で既存の Leader / Member セッション一覧とメッセージ、新規セッション作成、Quest Board のタスクと未回答質問を確認した。検証後の DB は `user_version = 10` のままで、新規セッションが保存され、`PRAGMA quick_check` は `ok` を返した。

### 9.4 隔離 XDG での手動 GUI チェックリスト

Linux / WSLg では使い捨ての HOME と XDG ディレクトリに、Quest・Leader・Member・単独セッションを持つテスト用 v8 または v9 DB のコピーを配置する。アプリ終了中に DB をコピーする。WAL を使用している場合は SQLite のバックアップ機能で一貫したコピーを作る。

```sh
sandbox=$(mktemp -d)
mkdir -p "$sandbox"/home "$sandbox"/config "$sandbox"/data/same "$sandbox"/cache
cp /path/to/fixture.db "$sandbox/data/same/same.db"
env HOME="$sandbox/home" XDG_CONFIG_HOME="$sandbox/config" \
  XDG_DATA_HOME="$sandbox/data" XDG_CACHE_HOME="$sandbox/cache" /path/to/phase2/same
```

- [ ] 移行後の `user_version` が 10 で、既存セッション・メッセージと Quest Board の Plan・Run・タスク・質問が開ける。
- [ ] タイトルバーの Chat / Board 切替、パンくず、閉じるボタン、Esc、Mod+Enter、左右ペインの開閉、Chat のプロンプトへのフォーカス復帰を確認する。
- [ ] Palette の Start/Pause/Resume と、操作後の Board・Chat・Inbox 表示の同期を確認する。Inbox と Palette のレビュー項目から画面を開き、承認・却下・完了確認・回答はいずれもレビュー画面で行う。
- [ ] Settings → Extensions で `same.quest` の無効化を確認し、Run の一時停止、Quest UI の非表示、Chat への復帰、既存セッションへのアクセスを確認する。再起動して設定が保持され、再有効化で画面は戻るが Run は自動再開しないことを確認する。
- [ ] Phase 2 のアプリを終了し、移行済み DB を別の隔離 XDG ディレクトリへ複製する。同じ起動コマンドで公式 v0.19.0 ビルドを指定し、セッション一覧表示、新規セッションの作成・保存、Quest Board の表示を確認する。実施済みの Linux 結果は §9.3 を参照。

---

## 10. Phase 3–5 実装結果 / As-built

### 10.1 Phase 3（Quest 残存結合の解消・Event Gateway・Storage API・共通 Extension API）

- **`same-ext-api`**: `ExtensionId`（`same.*` 公式予約名前空間ルール含む）、`ExtensionManifest`（`extension.toml` v1 フルスキーマ、ライセンス、互換性 semver、リソース上限、必須/禁止 Capability 検証、6種の拡張ポイント定義）、`PublicExtensionEvent` / `EventTopic`、`DeclarativeUiTree` / `UiNode`（WebView 不使用の JSON 宣言的 UI ツリー）を切り出した共通クレートを構築。
- **`same-core`**:
  - **SQLite スキーマ v11 (`storage.rs`, `extension_storage.rs`)**: `installed_extensions`, `extension_capabilities`, `extension_kv`, `extension_settings`, `extension_logs` を追加。Extension ごとの完全名前空間分離・`storage_quota_kb` 上限・秘密情報リダクション付き診断ログ・更新失敗時の KV/マイグレーションスナップショット復元・アンインストール時のデータ保持/削除選択を実装。
  - **Event Gateway (`event_gateway.rs`)**: `SameEvent` から機密情報（`MessageDelta`, `ThinkingDelta`, ツール入出力 `input`/`output`, 承認/認証詳細）を除去・サニタイズして `PublicExtensionEvent` へ変換し、`extension_capabilities` のトピック別許可およびトークンバケットによるレート制限をホスト側で強制。
  - **イベント拡張**: `SameEvent::ExtensionFaulted` を追加。
- **`same-app`**: `nav.rs`, `chat_ui.rs`, `retention.rs`, `prompt_start.rs`, `approvals.rs`, `extensions.rs`, `app.rs` に残っていた Quest 直接呼び出し・文言を `NativeUiExtension` フックへ整理し、`same.quest` 無効時に Shell が一切 Quest に依存しない構成を完了。

### 10.2 Phase 4（WASM Runtime・Capability 制御・パッケージ管理・宣言的 UI・MCP ブリッジ）

- **WIT (`wit/same-extension.wit`) & `same-ext-wasm`**:
  - `wasmtime 51.0.1`（Component Model, fuel, pausable `EpochTicker`, `StoreLimits`, 256 KiB レスポンス上限, zero-WASI Component Linker）上で、`extension_id` ごとの専用ワーカースレッドを実行。
  - 無限ループ・トラップ・パニックは該当 Extension のみを `ExtensionRuntimeStatus::Faulted` へ遷移させ、`SameEvent::ExtensionFaulted` 通知と UI からの手動再起動をサポート。
  - `ExtensionPackageManager`: ローカルフォルダ・`.tar.gz`/`.zip`・HTTPS / `github:owner/repo[@tag]` からの導入、SHA-256 記録、互換性検証、禁止 Capability 拒否、アトミック更新と `on-migrate` 失敗時ロールバック、データ保持/削除選択アンインストールを実装。
  - `WasmMcpBridge`: `same-mcp::DynamicToolProvider` を通じ、有効・許可済み・非 Faulted の WASM Extension の `[[contributions.mcp_tools]]` を GUI と `same mcp serve` 双方へリアルタイム公開。
- **`same-app` 統合**:
  - `app/ext/wasm_ui.rs`: Main View・左サイドバー・右パネルタブ・設定スキーマ・コマンドパレット・Global Inbox の 6 領域に対するネイティブ GPUI 宣言的 UI レンダラーと非同期ワーカー連携を実装。
  - `app/extensions.rs`: **Settings → Extensions** でパッケージ導入・更新・削除、権限承認ダイアログ、個別 Capability 切替、設定項目編集、診断ログ閲覧、Faulted 再起動を提供。

### 10.3 Phase 5（SDK・CLI・サンプル Extension・ドキュメント・E2E 検証）

- **`same-ext-sdk` (`crates/same-ext-sdk`)**: `wit-bindgen` による `same:extension@1.0.0` バインディング、人間工学的な Rust ラッパー（`storage`, `settings`, `sessions`, `notifications`, `navigation`, `log`）、`ExtensionGuest` トレイトと `export_extension!` マクロを提供（SAME 本体フォーク不要）。
- **`same-ext-cli` (`crates/same-ext-cli`, バイナリ `same-ext`)**: `init`, `validate`, `build` (`wasm32-unknown-unknown` + `wit_component::ComponentEncoder`), `pack` (`.tar.gz`/`.zip` + `.sha256`), `install` サブコマンドを実装。
- **サンプル Extension**: `examples/quick-notes` (`community.quick-notes`) と `examples/session-insights` (`community.session-insights`) を実装・ビルド検証。
- **ドキュメント**: [DEVELOPER_GUIDE.md](DEVELOPER_GUIDE.md) および [API_REFERENCE.md](API_REFERENCE.md) を整備。

