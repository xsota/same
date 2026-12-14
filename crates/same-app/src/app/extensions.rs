//! Settings → Extensions screen, the extension disable confirmation dialog, and the
//! generic enable / disable sequence. Extension-specific steps run through the
//! registration table hooks (`disable_impact` / `prepare_disable` / `after_disable` /
//! `after_enable`; `same.quest`'s are in `ext::quest::lifecycle`).

use super::refresh::RefreshGeneration;
use super::{
    accent_text, settings_card, settings_header, status_amber, status_green, NoteKind, SameAppView,
    UiAsyncMsg,
};
use crate::i18n::t;
use gpui::{
    div, prelude::FluentBuilder as _, px, AnyElement, Context, Div, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement, SharedString, Styled, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, Sizable as _, StyledExt as _};
use same_core::{ExtensionEntry, ExtensionKind, ExtensionRegistry, Language, Storage};
use std::collections::HashMap;

use super::ext;

pub(super) struct ExtensionsUiState {
    pub registry: ExtensionRegistry,
    pub entries: Vec<ExtensionEntry>,
    /// Cached enabled flag per registered UI extension (see
    /// [`SameAppView::is_extension_enabled_cached`]).
    pub enabled: HashMap<String, bool>,
    /// Extension ID awaiting explicit confirmation before disabling.
    pub pending_disable_id: Option<String>,
    /// Active runs snapshot (from the extension's `disable_impact`) for the dialog.
    pub pending_disable_active_runs: usize,
    /// Active tasks snapshot (from the extension's `disable_impact`) for the dialog.
    pub pending_disable_active_tasks: usize,
    /// Tags background reloads; every synchronous reload bumps it too.
    pub reload_generation: RefreshGeneration,
}

/// Result of a background Extensions page reload (`UiAsyncMsg::ExtensionsLoaded`).
pub(super) struct ExtensionsReload {
    generation: u64,
    /// `None` when SQLite could not be read (the cached entries stay).
    entries: Option<Vec<ExtensionEntry>>,
    enabled: HashMap<String, bool>,
}

impl ExtensionsUiState {
    pub(super) fn new(storage: &Storage) -> Self {
        let registry = same_ext_quest::extension_registry();
        let entries = registry.list(storage).unwrap_or_default();
        let enabled = cached_enabled_flags(&registry, storage);
        Self {
            registry,
            entries,
            enabled,
            pending_disable_id: None,
            pending_disable_active_runs: 0,
            pending_disable_active_tasks: 0,
            reload_generation: RefreshGeneration::default(),
        }
    }
}

/// Enabled flag of every registered UI extension. Phase 1 semantics: a read error keeps
/// the UI shown (`true`); dispatch paths re-check SQLite Fail-Closed.
fn cached_enabled_flags(registry: &ExtensionRegistry, storage: &Storage) -> HashMap<String, bool> {
    ext::NATIVE_UI_EXTENSIONS
        .iter()
        .map(|e| {
            let id = e.extension_id();
            (
                id.to_string(),
                registry.is_enabled(storage, id).unwrap_or(true),
            )
        })
        .collect()
}

fn extension_kind_label(kind: ExtensionKind, lang: Language) -> &'static str {
    match kind {
        ExtensionKind::Native => t(lang, "ネイティブ", "Native"),
    }
}

impl SameAppView {
    /// Reloads extension entries and cached enabled flags from SQLite. Enable/disable
    /// use this synchronous path because their follow-up hooks read the flags.
    pub(super) fn refresh_extensions_state(&mut self) {
        // A synchronous reload is the freshest state: drop in-flight background ones.
        self.extensions_ui.reload_generation.bump();
        if let Ok(entries) = self.extensions_ui.registry.list(&self.storage) {
            self.extensions_ui.entries = entries;
        }
        self.extensions_ui.enabled =
            cached_enabled_flags(&self.extensions_ui.registry, &self.storage);
    }

    /// [`Self::refresh_extensions_state`] on a blocking worker
    /// (`UiAsyncMsg::ExtensionsLoaded`), used when the page opens.
    pub(super) fn refresh_extensions_state_async(&mut self) {
        let generation = self.extensions_ui.reload_generation.bump();
        let registry = self.extensions_ui.registry.clone();
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        self.rt.spawn_blocking(move || {
            let entries = registry.list(&storage).ok();
            let enabled = cached_enabled_flags(&registry, &storage);
            let _ = tx.send(UiAsyncMsg::ExtensionsLoaded(ExtensionsReload {
                generation,
                entries,
                enabled,
            }));
        });
    }

    /// Applies a background reload if it is still the latest one. Returns whether
    /// anything changed.
    pub(super) fn apply_extensions_reload(&mut self, reload: ExtensionsReload) -> bool {
        if !self
            .extensions_ui
            .reload_generation
            .is_current(reload.generation)
        {
            return false;
        }
        // Same semantics as the synchronous path: a list error keeps the old entries.
        if let Some(entries) = reload.entries {
            self.extensions_ui.entries = entries;
        }
        self.extensions_ui.enabled = reload.enabled;
        true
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

        let (active_runs, active_tasks) = ext::registered(extension_id)
            .map(|e| e.disable_impact(self))
            .unwrap_or((0, 0));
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

        let owner = ext::registered(&extension_id);
        let prepared = match owner {
            Some(e) => match e.prepare_disable(self, cx) {
                Some(prepared) => Some(prepared),
                None => return,
            },
            None => None,
        };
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
        if let Some(e) = owner {
            e.after_disable(self, window, cx);
        }
        if let Some(prepared) = prepared {
            self.note(NoteKind::Info, prepared.note);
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

        if let Some(e) = ext::registered(extension_id) {
            e.after_enable(self);
        }
    }

    /// Settings → Extensions page (`SettingsGroup::Connections`).
    pub(super) fn render_extensions_settings(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let lang = self.config.language;

        let mut list = div().v_flex();
        if self.extensions_ui.entries.is_empty() {
            list = list.child(
                div()
                    .px_4()
                    .py_3()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(t(
                        lang,
                        "登録されている拡張機能はありません",
                        "No extensions registered",
                    )),
            );
        } else {
            for (index, entry) in self.extensions_ui.entries.iter().enumerate() {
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
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .px_4()
                    .py_3()
                    .when(index > 0, |el| el.border_t_1().border_color(theme.border))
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
                div()
                    .v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(format!(
                                "{} ({})",
                                t(lang, "インストール済み拡張機能", "Installed extensions"),
                                self.extensions_ui.entries.len()
                            )),
                    )
                    .child(settings_card(&theme).child(list)),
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
}
