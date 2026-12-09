//! Settings → Extensions screen, extension disable confirmation dialog, and
//! `same.quest` enable/disable lifecycle in `same-app`.

use super::{
    accent_text, settings_card, settings_header, status_amber, status_green, MainView, NoteKind,
    SameAppView, SettingsSection,
};
use crate::i18n::t;
use gpui::{
    div, prelude::FluentBuilder as _, px, AnyElement, Context, Div, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement, SharedString, Styled, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, Sizable as _, StyledExt as _};
use same_core::{
    ExtensionEntry, ExtensionKind, ExtensionRegistry, Language, Storage, QUEST_EXTENSION_ID,
};

pub(super) struct ExtensionsUiState {
    pub registry: ExtensionRegistry,
    pub entries: Vec<ExtensionEntry>,
    pub quest_enabled: bool,
    /// Extension ID awaiting explicit confirmation before disabling.
    pub pending_disable_id: Option<String>,
    /// Active Quest runs (`Running` / `Pausing`) snapshot for the disable confirmation dialog.
    pub pending_disable_active_runs: usize,
    /// Active Party Member tasks snapshot for the disable confirmation dialog.
    pub pending_disable_active_tasks: usize,
}

impl ExtensionsUiState {
    pub(super) fn new(storage: &Storage) -> Self {
        let registry = ExtensionRegistry::builtin();
        let entries = registry.list(storage).unwrap_or_default();
        let quest_enabled = registry
            .is_enabled(storage, QUEST_EXTENSION_ID)
            .unwrap_or(true);
        Self {
            registry,
            entries,
            quest_enabled,
            pending_disable_id: None,
            pending_disable_active_runs: 0,
            pending_disable_active_tasks: 0,
        }
    }
}

/// Counts active (`Running` or `Pausing`) Quest runs and in-flight Party Member tasks across all
/// workspaces and projects so the disable confirmation dialog matches the scope of
/// [`Storage::pause_all_active_quest_runs_for_disable`].
pub(super) fn count_active_quest_runs_and_tasks_in_storage(storage: &Storage) -> (usize, usize) {
    storage
        .count_active_quest_runs_and_tasks()
        .unwrap_or((0, 0))
}

fn extension_kind_label(kind: ExtensionKind, lang: Language) -> &'static str {
    match kind {
        ExtensionKind::Native => t(lang, "ネイティブ", "Native"),
    }
}

impl SameAppView {
    /// Cached fast-path check for whether `same.quest` is currently enabled.
    pub(super) fn is_quest_enabled(&self) -> bool {
        self.extensions_ui.quest_enabled
    }

    /// Authoritative SQLite check for whether `same.quest` is enabled for prompt/MCP dispatch.
    /// Fail-Closed: returns `false` on storage error so Quest tools/dispatch are never exposed
    /// when extension state cannot be confirmed.
    pub(super) fn quest_extension_enabled_from_storage(&self) -> bool {
        self.storage
            .is_extension_enabled(QUEST_EXTENSION_ID)
            .unwrap_or(false)
    }

    /// Reloads extension entries and cached enabled flags from SQLite.
    pub(super) fn refresh_extensions_state(&mut self) {
        if let Ok(entries) = self.extensions_ui.registry.list(&self.storage) {
            self.extensions_ui.entries = entries;
        }
        self.extensions_ui.quest_enabled = self
            .extensions_ui
            .registry
            .is_enabled(&self.storage, QUEST_EXTENSION_ID)
            .unwrap_or(true);
    }

    /// Initiates enabling or disabling an extension. Disabling ALWAYS opens an explicit
    /// Human-in-Control confirmation dialog first.
    pub(super) fn request_toggle_extension(
        &mut self,
        extension_id: &str,
        enable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if enable {
            self.enable_extension(extension_id, window, cx);
            return;
        }

        let (active_runs, active_tasks) = if extension_id == QUEST_EXTENSION_ID {
            count_active_quest_runs_and_tasks_in_storage(&self.storage)
        } else {
            (0, 0)
        };
        self.extensions_ui.pending_disable_id = Some(extension_id.to_string());
        self.extensions_ui.pending_disable_active_runs = active_runs;
        self.extensions_ui.pending_disable_active_tasks = active_tasks;
    }

    pub(super) fn cancel_disable_extension(&mut self) {
        self.extensions_ui.pending_disable_id = None;
        self.extensions_ui.pending_disable_active_runs = 0;
        self.extensions_ui.pending_disable_active_tasks = 0;
    }

    /// Executes the atomic disable sequence after the user explicitly confirms in the dialog:
    /// 1. Atomically pause all active Quest runs (`Running`/`Pausing` → `Paused`) and cancel active
    ///    Party Member + Party Leader sessions.
    /// 2. Clear in-memory Quest queues before flipping the `enabled` flag.
    /// 3. Persist `enabled = false` in SQLite `extensions` (also publishing `ExtensionStateChanged`).
    /// 4. Fall back UI shell (`QuestBoard -> Chat`, close Quest overlays/forms, clear filters/digests).
    pub(super) fn confirm_disable_extension(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(extension_id) = self.extensions_ui.pending_disable_id.take() else {
            return;
        };
        self.extensions_ui.pending_disable_active_runs = 0;
        self.extensions_ui.pending_disable_active_tasks = 0;
        let lang = self.config.language;

        if extension_id == QUEST_EXTENSION_ID {
            let pause_report = match self.storage.pause_all_active_quest_runs_for_disable() {
                Ok(report) => report,
                Err(err) => {
                    self.note(
                        NoteKind::Error,
                        match lang {
                            Language::Ja => format!(
                                "実行中のクエストを一時停止できなかったため無効化を中止しました: {err:#}"
                            ),
                            Language::En => format!(
                                "Aborted disabling Quest because active runs could not be paused: {err:#}"
                            ),
                        },
                    );
                    return;
                }
            };

            if !pause_report.session_ids_to_cancel.is_empty() {
                self.cancel_sessions_with_retry(pause_report.session_ids_to_cancel.clone(), cx);
            }

            // Clear in-memory Quest queues BEFORE persisting `enabled = false`.
            self.quest_ui.triaging_permissions.clear();
            self.quest_ui.deferred_dispatch_runs.clear();
            self.quest_ui.deferred_retry_scheduled = false;
            self.quest_ui.in_flight_leader_events.clear();
            self.quest_ui.in_flight_member_instructions.clear();
            self.quest_ui.paused_instruction_members.clear();
            self.quest_ui.pending_leader_instructions.clear();
            self.quest_ui.quota_pause_guidance.clear();
            self.quest_ui.startup_recovery_report = None;
            self.quest_ui.pending_confirm = None;
            self.quest_ui.answering_question_id = None;
            self.quest_ui.inbox_open = false;
            self.pending_quest_delete = None;
            self.show_new_quest_form = false;

            if let Err(err) = self.extensions_ui.registry.set_enabled(
                &self.storage,
                Some(&self.events),
                &extension_id,
                false,
            ) {
                self.note(NoteKind::Error, format!("{err:#}"));
                return;
            }
            self.refresh_extensions_state();

            // UI Shell fallback: leave QuestBoard, dismiss overlays, clear filters and digests.
            self.quest_board_ui.dismiss_active_overlay();
            if self.active_view == MainView::QuestBoard {
                self.close_quest_board(window, cx);
            }
            self.selected_quest_filter = None;
            self.quest_digests.clear();
            self.reload_archived_items();

            let msg = if pause_report.paused_runs_count > 0 {
                match lang {
                    Language::Ja => format!(
                        "クエスト拡張を無効化しました（実行中 {} 件を安全に一時停止しました。データや worktree は保持されています）",
                        pause_report.paused_runs_count
                    ),
                    Language::En => format!(
                        "Quest extension disabled ({} active run(s) safely paused; all data and worktrees are preserved)",
                        pause_report.paused_runs_count
                    ),
                }
            } else {
                t(
                    lang,
                    "クエスト拡張を無効化しました（既存データ・履歴・worktree は保持されています）",
                    "Quest extension disabled (existing data, history, and worktrees are preserved)",
                )
                .to_string()
            };
            self.note(NoteKind::Info, msg);
        } else {
            if let Err(err) = self.extensions_ui.registry.set_enabled(
                &self.storage,
                Some(&self.events),
                &extension_id,
                false,
            ) {
                self.note(NoteKind::Error, format!("{err:#}"));
                return;
            }
            self.refresh_extensions_state();
        }
    }

    /// Re-enables an extension, restores UI/hooks/digests, and notifies about paused runs
    /// without ever auto-resuming them.
    pub(super) fn enable_extension(
        &mut self,
        extension_id: &str,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        if let Err(err) = self.extensions_ui.registry.set_enabled(
            &self.storage,
            Some(&self.events),
            extension_id,
            true,
        ) {
            self.note(NoteKind::Error, format!("{err:#}"));
            return;
        }
        self.refresh_extensions_state();

        if extension_id == QUEST_EXTENSION_ID {
            self.refresh_quest_digests();
            self.refresh_active_quest_state();
            self.reload_archived_items();

            let paused_count = self
                .storage
                .list_recoverable_runs(None)
                .map(|runs| runs.len())
                .unwrap_or(0);
            if paused_count > 0 {
                self.note(
                    NoteKind::Info,
                    match lang {
                        Language::Ja => format!(
                            "クエスト拡張を有効化しました。一時停止中のクエスト実行が {paused_count} 件あります（自動再開はされません）。"
                        ),
                        Language::En => format!(
                            "Quest extension enabled. {paused_count} paused Quest run(s) are available for manual resume."
                        ),
                    },
                );
            } else {
                self.note(
                    NoteKind::Success,
                    t(
                        lang,
                        "クエスト拡張を有効化しました",
                        "Quest extension enabled",
                    ),
                );
            }
        }
    }

    /// Settings → Extensions page (`SettingsGroup::Connections`).
    pub(super) fn render_extensions_settings(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let lang = self.config.language;

        let mut list = div().v_flex().gap_2();
        if self.extensions_ui.entries.is_empty() {
            list = list.child(div().text_xs().text_color(theme.muted_foreground).child(t(
                lang,
                "登録されている拡張機能はありません",
                "No extensions registered",
            )));
        } else {
            for entry in &self.extensions_ui.entries {
                let desc = &entry.descriptor;
                let id_str = desc.id.as_str().to_string();
                let name = match lang {
                    Language::Ja => desc.name.ja.clone(),
                    Language::En => desc.name.en.clone(),
                };
                let description = match lang {
                    Language::Ja => desc.description.ja.clone(),
                    Language::En => desc.description.en.clone(),
                };
                let version = format!("v{}", desc.version);
                let official_badge_label = if desc.official {
                    t(lang, "公式", "Official")
                } else {
                    t(lang, "サードパーティ", "Third-party")
                };
                let official_badge_color: Hsla = if desc.official {
                    accent_text().into()
                } else {
                    theme.muted_foreground
                };
                let status_label = if entry.enabled {
                    t(lang, "有効", "Enabled")
                } else {
                    t(lang, "無効", "Disabled")
                };
                let status_color: Hsla = if entry.enabled {
                    status_green().into()
                } else {
                    theme.muted_foreground
                };

                let id_enable = id_str.clone();
                let id_disable = id_str.clone();
                let toggle_control = div()
                    .h_flex()
                    .gap_1()
                    .flex_shrink_0()
                    .child(
                        Button::new(SharedString::from(format!("ext-enable-{id_str}")))
                            .small()
                            .label(t(lang, "有効", "Enabled"))
                            .toggled(entry.enabled)
                            .when(entry.enabled, |b| b.primary())
                            .when(!entry.enabled, |b| b.ghost())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if !this
                                    .extensions_ui
                                    .entries
                                    .iter()
                                    .find(|e| e.descriptor.id.as_str() == id_enable)
                                    .is_some_and(|e| e.enabled)
                                {
                                    this.request_toggle_extension(&id_enable, true, window, cx);
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("ext-disable-{id_str}")))
                            .small()
                            .label(t(lang, "無効", "Disabled"))
                            .toggled(!entry.enabled)
                            .when(!entry.enabled, |b| b.primary())
                            .when(entry.enabled, |b| b.ghost())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if this
                                    .extensions_ui
                                    .entries
                                    .iter()
                                    .find(|e| e.descriptor.id.as_str() == id_disable)
                                    .is_some_and(|e| e.enabled)
                                {
                                    this.request_toggle_extension(&id_disable, false, window, cx);
                                    cx.notify();
                                }
                            })),
                    );

                let card_row = div()
                    .h_flex()
                    .items_start()
                    .justify_between()
                    .gap_4()
                    .py_2()
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .h_flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(name),
                                    )
                                    .child(
                                        div()
                                            .px_1p5()
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .border_1()
                                            .border_color(official_badge_color.opacity(0.45))
                                            .bg(official_badge_color.opacity(0.10))
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(official_badge_color)
                                            .child(official_badge_label),
                                    )
                                    .child(
                                        div()
                                            .px_1p5()
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .border_1()
                                            .border_color(theme.border)
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(extension_kind_label(desc.kind, lang)),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(version),
                                    )
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .gap_1()
                                            .text_xs()
                                            .text_color(status_color)
                                            .child(
                                                div().size(px(6.0)).rounded_full().bg(status_color),
                                            )
                                            .child(status_label),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(description),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("ID: {id_str}")),
                            ),
                    )
                    .child(toggle_control);

                list = list.child(card_row);
            }
        }

        div()
            .v_flex()
            .gap_4()
            .child(settings_header(
                t(lang, "拡張機能", "Extensions"),
                t(
                    lang,
                    "組み込み拡張機能の有効・無効を管理します。無効化しても既存データや履歴は削除されません。",
                    "Manage built-in extensions. Disabling an extension never deletes existing data or history.",
                ),
                &theme,
                None,
            ))
            .child(
                settings_card(&theme)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child(t(lang, "インストール済み拡張機能", "Installed extensions")),
                    )
                    .child(list),
            )
    }

    /// Root-level Human-in-Control confirmation dialog before disabling an extension.
    pub(super) fn render_extension_disable_dialog(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ext_id = self.extensions_ui.pending_disable_id.clone()?;
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let desc = self.extensions_ui.registry.get(&ext_id);
        let ext_name = desc
            .map(|d| match lang {
                Language::Ja => d.name.ja.clone(),
                Language::En => d.name.en.clone(),
            })
            .unwrap_or_else(|| ext_id.clone());
        let active_runs = self.extensions_ui.pending_disable_active_runs;
        let active_tasks = self.extensions_ui.pending_disable_active_tasks;

        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(gpui::black().opacity(0.35))
                .h_flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .id("extension-disable-dialog")
                        .w(self.modal_w(460.0))
                        .v_flex()
                        .gap_3()
                        .p_4()
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .shadow_lg()
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(match lang {
                                    Language::Ja => {
                                        format!("拡張機能「{ext_name}」を無効化しますか？")
                                    }
                                    Language::En => {
                                        format!("Disable extension \"{ext_name}\"?")
                                    }
                                }),
                        )
                        .when(active_runs > 0, |el| {
                            el.child(
                                div()
                                    .p_2()
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(Hsla::from(status_amber()).opacity(0.5))
                                    .bg(Hsla::from(status_amber()).opacity(0.12))
                                    .text_xs()
                                    .text_color(status_amber())
                                    .child(match lang {
                                        Language::Ja => format!(
                                            "現在 {active_runs} 件のクエスト実行（稼働中タスク {active_tasks} 件）が進行中です。無効化するとこれらは安全に一時停止され、稼働中のセッションへキャンセル信号が送信されます。"
                                        ),
                                        Language::En => format!(
                                            "{active_runs} Quest run(s) ({active_tasks} active member task(s)) are currently in progress. Disabling will safely pause them and cancel active sessions."
                                        ),
                                    }),
                            )
                        })
                        .child(
                            div()
                                .v_flex()
                                .gap_1()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(t(
                                    lang,
                                    "• 既存のクエストデータ・会話履歴・セッション・Git worktree は一切削除されません。",
                                    "• Existing Quest data, conversation history, sessions, and Git worktrees will NOT be deleted.",
                                ))
                                .child(t(
                                    lang,
                                    "• 無効化中はボード、サイドバーのクエスト一覧、コマンド、インボックスのクエスト項目、Quest ツールが非表示・停止されます。",
                                    "• While disabled, Quest Board, sidebar Quest rows, Quest commands, inbox Quest items, and Quest tools are hidden/stopped.",
                                ))
                                .child(t(
                                    lang,
                                    "• いつでも「設定 → 拡張機能」から再有効化し、一時停止された実行を手動で再開できます。",
                                    "• You can re-enable it anytime from Settings → Extensions and manually resume paused runs.",
                                )),
                        )
                        .child(
                            div()
                                .h_flex()
                                .flex_wrap()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("ext-disable-cancel")
                                        .small()
                                        .ghost()
                                        .label(t(lang, "キャンセル", "Cancel"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.cancel_disable_extension();
                                            window.focus(&this.focus_handle, cx);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("ext-disable-confirm")
                                        .small()
                                        .danger()
                                        .label(if active_runs > 0 {
                                            t(
                                                lang,
                                                "一時停止して無効化",
                                                "Pause & Disable",
                                            )
                                        } else {
                                            t(lang, "無効化する", "Disable")
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.confirm_disable_extension(window, cx);
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Non-blocking Fail-Closed Read Only notice banner shown in Chat when `same.quest` is
    /// disabled and the user views a session linked to a Quest (`sessions.quest_id IS NOT NULL`).
    pub(super) fn render_disabled_quest_session_banner(
        &self,
        session: &same_core::Session,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.is_quest_enabled() || session.quest_id.is_none() {
            return None;
        }
        let theme = cx.theme().clone();
        let lang = self.config.language;
        Some(
            div()
                .h_flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_4()
                .py_1p5()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.muted.opacity(0.6))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(t(
                            lang,
                            "このセッションは無効化中の same.quest に紐付いているため Read Only で動作します（ファイル変更・Quest ツール無効）",
                            "This session is linked to disabled extension same.quest and runs in Read Only mode (file edits & Quest tools disabled)",
                        )),
                )
                .child(
                    Button::new("open-ext-settings-from-banner")
                        .xsmall()
                        .ghost()
                        .label(t(lang, "拡張機能設定", "Extensions"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_settings(SettingsSection::Extensions);
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use same_core::{ApprovalMode, PlannedPartyMember, PlannedTask};

    #[test]
    fn count_active_quest_runs_and_tasks_counts_running_and_pausing_only() {
        let storage = Storage::open_in_memory().unwrap();
        let ws = storage.create_workspace("WS").unwrap();
        let proj = storage
            .create_project(&ws.id, "Proj", "/tmp/p1", "")
            .unwrap();
        let leader = storage
            .create_session(&proj.id, None, "Leader", "claude", None)
            .unwrap();
        let quest = storage
            .create_quest_clarifying(&proj.id, "Q1", "G1", "")
            .unwrap();
        storage
            .set_quest_leader_session(&quest.id, &proj.id, &leader.id)
            .unwrap();

        let members = vec![PlannedPartyMember {
            id: "dev".into(),
            name: "Dev".into(),
            role: "developer".into(),
            description: "Dev".into(),
            provider_id: Some("claude".into()),
            model: None,
            skills: vec![],
            approval_mode: Some(ApprovalMode::Ask),
            constraints: vec![],
        }];
        let tasks = vec![
            PlannedTask {
                id: "pt1".into(),
                title: "Task 1".into(),
                description: "desc".into(),
                assigned_member_id: "dev".into(),
                depends_on: vec![],
                can_run_parallel: false,
                acceptance_criteria: vec![],
            },
            PlannedTask {
                id: "pt2".into(),
                title: "Task 2".into(),
                description: "desc".into(),
                assigned_member_id: "dev".into(),
                depends_on: vec!["pt1".into()],
                can_run_parallel: false,
                acceptance_criteria: vec![],
            },
        ];
        let plan = storage
            .propose_quest_plan(
                &quest.id,
                &proj.id,
                Some(&leader.id),
                "Plan".into(),
                members,
                tasks,
            )
            .unwrap();
        storage
            .approve_quest_plan(&quest.id, &proj.id, &plan.id, plan.revision, None)
            .unwrap();

        let (run, _members, run_tasks) = storage
            .start_quest_run(&quest.id, &proj.id, &plan.id, plan.revision, None, 2, 2)
            .unwrap();
        let member_session = storage
            .create_session(&proj.id, Some(&quest.id), "Dev Session", "claude", None)
            .unwrap();
        storage
            .claim_task_attempt(
                &run.id,
                &run_tasks[0].id,
                &member_session.id,
                None,
                None,
                false,
            )
            .unwrap();

        assert_eq!(
            count_active_quest_runs_and_tasks_in_storage(&storage),
            (1, 1)
        );

        let report = storage.pause_all_active_quest_runs_for_disable().unwrap();
        assert_eq!(report.paused_runs_count, 1);
        assert_eq!(
            count_active_quest_runs_and_tasks_in_storage(&storage),
            (0, 0)
        );
    }

    #[test]
    fn count_active_quest_runs_and_tasks_spans_all_workspaces() {
        let storage = Storage::open_in_memory().unwrap();
        let ws1 = storage.create_workspace("WS-1").unwrap();
        let ws2 = storage.create_workspace("WS-2").unwrap();
        let proj1 = storage
            .create_project(&ws1.id, "Proj-1", "/tmp/ws1-p1", "")
            .unwrap();
        let proj2 = storage
            .create_project(&ws2.id, "Proj-2", "/tmp/ws2-p2", "")
            .unwrap();

        let make_active_run = |proj_id: &str, quest_title: &str| {
            let leader = storage
                .create_session(proj_id, None, "Leader", "claude", None)
                .unwrap();
            let quest = storage
                .create_quest_clarifying(proj_id, quest_title, "Goal", "")
                .unwrap();
            storage
                .set_quest_leader_session(&quest.id, proj_id, &leader.id)
                .unwrap();
            let members = vec![PlannedPartyMember {
                id: "dev".into(),
                name: "Dev".into(),
                role: "developer".into(),
                description: "Dev".into(),
                provider_id: Some("claude".into()),
                model: None,
                skills: vec![],
                approval_mode: Some(ApprovalMode::Ask),
                constraints: vec![],
            }];
            let tasks = vec![PlannedTask {
                id: "pt1".into(),
                title: "Task 1".into(),
                description: "desc".into(),
                assigned_member_id: "dev".into(),
                depends_on: vec![],
                can_run_parallel: false,
                acceptance_criteria: vec![],
            }];
            let plan = storage
                .propose_quest_plan(
                    &quest.id,
                    proj_id,
                    Some(&leader.id),
                    "Plan".into(),
                    members,
                    tasks,
                )
                .unwrap();
            storage
                .approve_quest_plan(&quest.id, proj_id, &plan.id, plan.revision, None)
                .unwrap();
            let (run, _members, run_tasks) = storage
                .start_quest_run(&quest.id, proj_id, &plan.id, plan.revision, None, 2, 2)
                .unwrap();
            let member_session = storage
                .create_session(proj_id, Some(&quest.id), "Dev Session", "claude", None)
                .unwrap();
            storage
                .claim_task_attempt(
                    &run.id,
                    &run_tasks[0].id,
                    &member_session.id,
                    None,
                    None,
                    false,
                )
                .unwrap();
            run
        };

        let _run1 = make_active_run(&proj1.id, "Q-WS1");
        let run2 = make_active_run(&proj2.id, "Q-WS2");
        let (pausing_run2, _) = storage
            .request_pause_quest_run(&run2.id, &proj2.id)
            .unwrap();
        assert_eq!(pausing_run2.status, same_core::QuestRunStatus::Pausing);

        assert_eq!(
            count_active_quest_runs_and_tasks_in_storage(&storage),
            (2, 2)
        );

        let report = storage.pause_all_active_quest_runs_for_disable().unwrap();
        assert_eq!(report.paused_runs_count, 2);
        assert_eq!(report.interrupted_tasks_count, 2);
        assert_eq!(
            count_active_quest_runs_and_tasks_in_storage(&storage),
            (0, 0)
        );
    }

    #[test]
    fn disabled_quest_session_stays_fail_closed_read_only() {
        // When `same.quest` is disabled and a session has `quest_id.is_some()`, `send_prompt`
        // passes `quest_lookup_failed = true`, `is_party_leader = false`, `is_former_leader = false`.
        let policy = crate::app::quest::resolve_chat_session_execution_policy(
            ApprovalMode::FullAccess,
            false,
            true,
            None,
            false,
            false,
            false,
        );
        assert_eq!(policy.mode, ApprovalMode::Plan);
        assert!(policy.read_only);
        assert!(!policy.allow_quest_planning_mutations);

        // A normal session (`quest_id.is_none()`) is unaffected and keeps its chosen mode.
        let normal = crate::app::quest::resolve_chat_session_execution_policy(
            ApprovalMode::AcceptEdits,
            false,
            false,
            None,
            false,
            false,
            false,
        );
        assert_eq!(normal.mode, ApprovalMode::AcceptEdits);
        assert!(!normal.read_only);
        assert!(!normal.allow_quest_planning_mutations);
    }
}
