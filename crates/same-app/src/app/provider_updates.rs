use super::{NoteKind, SameAppView, SettingsSection, UiAsyncMsg};
use crate::i18n::t;
use crate::theme::{
    accent, accent_foreground, accent_text, status_amber, status_green, status_red,
};
use chrono::{DateTime, Local, Utc};
use gpui::{
    div, prelude::FluentBuilder as _, px, AnyElement, Context, Div, FontWeight, InteractiveElement,
    IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _};
use same_agent::provider_updates::installation_key;
use same_agent::{ProviderUpdateManager, ProviderUpdateOutcome};
use same_core::{
    CompatibilityStatus, Language, ProviderConfig, ProviderEnvScope, ProviderUpdateStatus,
    ProviderVersionState,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

/// How often the UI checks whether the configured provider update check interval has elapsed.
pub const PROVIDER_UPDATE_TICK: Duration = Duration::from_secs(60);

const CHECK_INTERVAL_PRESETS: &[(u64, &str, &str)] = &[
    (60, "1時間", "1h"),
    (360, "6時間", "6h"),
    (720, "12時間", "12h"),
    (1440, "24時間", "24h"),
];

pub struct ProviderUpdatesUiState {
    pub manager: ProviderUpdateManager,
    pub states: HashMap<(ProviderEnvScope, String), ProviderVersionState>,
    pub checking_ids: HashMap<(ProviderEnvScope, String), u64>,
    pub updating_ids: HashSet<(ProviderEnvScope, String)>,
    pub expanded_logs: HashSet<(ProviderEnvScope, String)>,
    /// Sequence number for version-check requests.
    pub generation: u64,
    /// Bumped only when the execution context (project / exec mode) changes,
    /// so update results from another environment are discarded without being
    /// affected by unrelated version-check requests.
    pub context_generation: u64,
    pub last_auto_check_at: Option<DateTime<Utc>>,
}

impl ProviderUpdatesUiState {
    pub fn new(cache_path: Option<PathBuf>) -> Self {
        Self {
            manager: ProviderUpdateManager::new(cache_path),
            states: HashMap::new(),
            checking_ids: HashMap::new(),
            updating_ids: HashSet::new(),
            expanded_logs: HashSet::new(),
            generation: 0,
            context_generation: 0,
            last_auto_check_at: None,
        }
    }
}

impl SameAppView {
    /// Number of providers in `scope` that currently have a newer version available.
    pub(super) fn provider_update_available_count_for(&self, scope: ProviderEnvScope) -> usize {
        self.config
            .providers_for_scope(scope)
            .into_iter()
            .filter(|p| p.enabled)
            .filter(|p| {
                self.provider_updates
                    .states
                    .get(&(scope, p.id.clone()))
                    .is_some_and(|s| s.status.has_actionable_update())
            })
            .count()
    }

    /// Number of providers in the current workspace scope that currently have a
    /// newer version available.
    pub(super) fn provider_update_available_count(&self) -> usize {
        self.provider_update_available_count_for(self.workspace_provider_scope())
    }

    /// Providers in `scope` that can be updated automatically right now.
    pub(super) fn auto_updatable_providers_for(
        &self,
        scope: ProviderEnvScope,
    ) -> Vec<ProviderConfig> {
        self.config
            .providers_for_scope(scope)
            .into_iter()
            .filter(|p| p.enabled)
            .filter(|p| {
                let key = (scope, p.id.clone());
                !self.provider_updates.updating_ids.contains(&key)
                    && self
                        .provider_updates
                        .states
                        .get(&key)
                        .is_some_and(|s| s.status.is_auto_updatable())
            })
            .collect()
    }

    /// Called when the project or execution mode changes: invalidates in-flight
    /// update results for the previous environment and re-checks (subject to
    /// the automatic-check setting).
    pub(super) fn on_provider_context_changed(&mut self) {
        self.provider_updates.context_generation =
            self.provider_updates.context_generation.wrapping_add(1);
        let ws_scope = self.workspace_provider_scope();
        self.provider_updates
            .states
            .retain(|(s, _), _| *s != ws_scope);
        self.provider_updates
            .expanded_logs
            .retain(|(s, _)| *s != ws_scope);
        self.check_provider_updates_for_scope(ws_scope, false);
    }

    /// Other configured providers that run the same CLI installation as `provider` in `scope`.
    fn provider_aliases(
        &self,
        provider: &ProviderConfig,
        scope: ProviderEnvScope,
    ) -> Vec<ProviderConfig> {
        let resolved = provider.for_scope(scope);
        let key = installation_key(&resolved.command);
        self.config
            .providers_for_scope(scope)
            .into_iter()
            .filter(|p| p.id != resolved.id && installation_key(&p.command) == key)
            .collect()
    }

    fn spawn_provider_version_check(
        &mut self,
        provider: ProviderConfig,
        scope: ProviderEnvScope,
        manual: bool,
    ) {
        let provider = provider.for_scope(scope);
        self.provider_updates.generation = self.provider_updates.generation.wrapping_add(1);
        let generation = self.provider_updates.generation;
        let key = (scope, provider.id.clone());
        self.provider_updates
            .checking_ids
            .insert(key.clone(), generation);
        self.provider_updates
            .states
            .entry(key)
            .or_insert_with(|| ProviderVersionState::checking(provider.id.clone()));

        let (pref, cwd) = self.exec_context_for_scope(scope);
        let cache_ttl = self.config.provider_updates.effective_cache_ttl_minutes();
        let manager = self.provider_updates.manager.clone();
        let tx = self.ui_tx.clone();
        self.rt.spawn(async move {
            let state = manager
                .check_provider(&provider, pref, &cwd, cache_ttl, manual)
                .await;
            let _ = tx.send(UiAsyncMsg::ProviderVersionChecked {
                scope,
                generation,
                state,
                manual,
            });
        });
    }

    /// Starts an asynchronous version check across all configured providers for `scope`.
    pub(super) fn check_provider_updates_for_scope(
        &mut self,
        scope: ProviderEnvScope,
        manual: bool,
    ) {
        self.provider_updates
            .checking_ids
            .retain(|(s, _), _| *s != scope);
        if !manual && !self.config.provider_updates.auto_check_enabled {
            return;
        }
        if !manual {
            self.provider_updates.last_auto_check_at = Some(Utc::now());
        }

        for provider in self.config.providers_for_scope(scope) {
            if (!manual && !provider.enabled)
                || self
                    .provider_updates
                    .updating_ids
                    .contains(&(scope, provider.id.clone()))
            {
                continue;
            }
            self.spawn_provider_version_check(provider, scope, manual);
        }
    }

    /// Starts an asynchronous version check across all configured providers in the current workspace scope.
    pub(super) fn check_provider_updates(&mut self, manual: bool) {
        self.check_provider_updates_for_scope(self.workspace_provider_scope(), manual);
    }

    /// Periodic background timer hook: runs a cached check when the configured
    /// interval has elapsed and `auto_check_enabled` is true.
    pub(super) fn tick_provider_updates(&mut self) {
        if !self.config.provider_updates.auto_check_enabled {
            return;
        }
        let interval_mins = self
            .config
            .provider_updates
            .effective_check_interval_minutes() as i64;
        let due = match self.provider_updates.last_auto_check_at {
            None => true,
            Some(last) => Utc::now().signed_duration_since(last).num_minutes() >= interval_mins,
        };
        if due {
            self.check_provider_updates(false);
        }
    }

    /// Starts updating a single provider CLI in `scope`, enforcing active-session protection
    /// and duplicate-update guards.
    pub(super) fn update_provider_cli(
        &mut self,
        provider: ProviderConfig,
        scope: ProviderEnvScope,
    ) {
        let provider = provider.for_scope(scope);
        let lang = self.config.language;
        let aliases = self.provider_aliases(&provider, scope);
        let providers = self.config.providers_for_scope(scope);
        let mut affected_ids: Vec<String> = vec![provider.id.clone()];
        affected_ids.extend(aliases.iter().map(|a| a.id.clone()));
        if affected_ids.iter().any(|id| {
            self.provider_updates
                .updating_ids
                .contains(&(scope, id.clone()))
        }) {
            return;
        }
        let active_count: usize = affected_ids
            .iter()
            .map(|id| self.agent_manager.active_sessions_for_provider(id).len())
            .sum();
        if active_count > 0 {
            self.note(
                NoteKind::Warning,
                match lang {
                    Language::Ja => format!(
                        "{} は {} 件の実行中セッションで使用中のためアップデートできません。完了または停止後に再試行してください。",
                        provider.name,
                        active_count
                    ),
                    Language::En => format!(
                        "Cannot update {} while {} active session(s) are running. Wait for them to finish or stop them first.",
                        provider.name,
                        active_count
                    ),
                },
            );
            return;
        }

        for id in &affected_ids {
            let key = (scope, id.clone());
            self.provider_updates.updating_ids.insert(key.clone());
            self.provider_updates.checking_ids.remove(&key);
        }
        if let Some(st) = self
            .provider_updates
            .states
            .get_mut(&(scope, provider.id.clone()))
        {
            st.status = ProviderUpdateStatus::Updating;
            st.last_update_error = None;
        }

        let update_mgr = self.provider_updates.manager.clone();
        let agent_mgr = self.agent_manager.clone();
        let tx = self.ui_tx.clone();
        let (pref, cwd) = self.exec_context_for_scope(scope);
        let cache_ttl = self.config.provider_updates.effective_cache_ttl_minutes();
        let pid = provider.id.clone();
        let context_generation = self.provider_updates.context_generation;

        self.rt.spawn(async move {
            let result = update_mgr
                .update_provider(&provider, &providers, &agent_mgr, pref, &cwd, cache_ttl)
                .await
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(UiAsyncMsg::ProviderUpdated {
                scope,
                context_generation,
                provider_id: pid,
                affected_ids,
                result,
            });
        });
    }

    /// Updates all enabled providers in `scope` that have an automatic update available
    /// and no currently running sessions.
    pub(super) fn update_all_providers_for(&mut self, scope: ProviderEnvScope) {
        let targets = self.auto_updatable_providers_for(scope);
        if targets.is_empty() {
            self.note(
                NoteKind::Info,
                t(
                    self.config.language,
                    "自動アップデート可能なプロバイダはありません",
                    "No providers have an automatic update available",
                ),
            );
            return;
        }
        let mut skipped_busy = Vec::new();
        for p in targets {
            if self.agent_manager.has_active_sessions_for_provider(&p.id) {
                skipped_busy.push(p.name.clone());
                continue;
            }
            self.update_provider_cli(p, scope);
        }
        if !skipped_busy.is_empty() {
            let names = skipped_busy.join(", ");
            self.note(
                NoteKind::Warning,
                match self.config.language {
                    Language::Ja => format!("実行中セッションがあるためスキップしました: {names}"),
                    Language::En => format!("Skipped busy provider(s): {names}"),
                },
            );
        }
    }

    pub(super) fn handle_provider_version_checked(
        &mut self,
        scope: ProviderEnvScope,
        generation: u64,
        state: ProviderVersionState,
        manual: bool,
    ) {
        let key = (scope, state.provider_id.clone());
        if self.provider_updates.checking_ids.get(&key) != Some(&generation) {
            return;
        }
        self.provider_updates.checking_ids.remove(&key);
        // Do not overwrite an active Updating state.
        if self.provider_updates.updating_ids.contains(&key) {
            return;
        }
        self.provider_updates.states.insert(key, state);

        if manual
            && !self
                .provider_updates
                .checking_ids
                .keys()
                .any(|(s, _)| *s == scope)
        {
            let count = self.provider_update_available_count_for(scope);
            let lang = self.config.language;
            if count > 0 {
                self.pending_notes.push((
                    NoteKind::Info,
                    match lang {
                        Language::Ja => {
                            format!("{count} 件のプロバイダ CLI にアップデートがあります")
                        }
                        Language::En => {
                            format!("{count} provider CLI update(s) available")
                        }
                    },
                ));
            } else {
                self.pending_notes.push((
                    NoteKind::Success,
                    t(
                        lang,
                        "プロバイダ CLI のバージョン確認が完了しました",
                        "Provider CLI version check complete",
                    )
                    .to_string(),
                ));
            }
        }
    }

    pub(super) fn handle_provider_updated(
        &mut self,
        scope: ProviderEnvScope,
        context_generation: u64,
        provider_id: String,
        mut affected_ids: Vec<String>,
        result: Result<ProviderUpdateOutcome, String>,
    ) {
        for id in &affected_ids {
            self.provider_updates
                .updating_ids
                .remove(&(scope, id.clone()));
        }
        if let Ok(outcome) = &result {
            for id in &outcome.affected_ids {
                if !affected_ids.contains(id)
                    && !self
                        .provider_updates
                        .updating_ids
                        .contains(&(scope, id.clone()))
                {
                    affected_ids.push(id.clone());
                }
            }
        }
        let lang = self.config.language;
        let pname = self.provider_name(&provider_id);

        let context_stale = scope == self.workspace_provider_scope()
            && context_generation != self.provider_updates.context_generation;

        // Re-check the aliases sharing this installation (always, regardless of
        // the automatic-check setting) so their cards never stay "Updating".
        let refresh_ids: Vec<String> = if context_stale {
            affected_ids.clone()
        } else {
            affected_ids
                .iter()
                .filter(|id| **id != provider_id)
                .cloned()
                .collect()
        };
        for id in &refresh_ids {
            if let Some(p) = self.config.provider_for_scope(id, scope) {
                if let Some(st) = self.provider_updates.states.get_mut(&(scope, id.clone())) {
                    st.status = ProviderUpdateStatus::Checking;
                }
                self.spawn_provider_version_check(p, scope, false);
            }
        }
        if context_stale {
            return;
        }

        let scope_key = (scope, provider_id.clone());
        match result {
            Ok(outcome) => {
                let succeeded = outcome.state.status != ProviderUpdateStatus::UpdateFailed;
                let verified = outcome.verified;
                let ver_label = outcome
                    .state
                    .installation
                    .current_version
                    .clone()
                    .unwrap_or_default();
                let version_changed = outcome.version_changed;
                if let Some(check) = outcome.check {
                    self.provider_checks.insert(scope_key.clone(), check);
                }
                if let Some(found) = outcome.discovered {
                    self.store_discovered_commands(&provider_id, &found.commands);
                    match found.default_model {
                        Some(model) => {
                            self.agent_default_model.insert(provider_id.clone(), model);
                        }
                        None => {
                            self.agent_default_model.remove(&provider_id);
                        }
                    }
                    if !found.models.is_empty() {
                        self.agent_models.insert(provider_id.clone(), found.models);
                        self.save_models_cache();
                    }
                    self.models_discovered
                        .insert((provider_id.clone(), outcome.target_label));
                }
                if !succeeded || !verified {
                    self.provider_updates
                        .expanded_logs
                        .insert(scope_key.clone());
                }
                let err_msg = outcome.state.last_update_error.clone();
                self.provider_updates
                    .states
                    .insert(scope_key, outcome.state);
                if succeeded && !verified {
                    self.pending_notes.push((
                        NoteKind::Warning,
                        match lang {
                            Language::Ja => format!(
                                "{pname} のアップデート結果を確認できませんでした: {}",
                                err_msg.unwrap_or_default()
                            ),
                            Language::En => format!(
                                "Could not verify the {pname} update: {}",
                                err_msg.unwrap_or_default()
                            ),
                        },
                    ));
                } else if succeeded {
                    self.pending_notes.push((
                        NoteKind::Success,
                        match lang {
                            Language::Ja => {
                                if !version_changed && !ver_label.is_empty() {
                                    format!("{pname} は最新の v{ver_label} です（変更なし）")
                                } else if ver_label.is_empty() {
                                    format!("{pname} をアップデートしました")
                                } else {
                                    format!("{pname} を v{ver_label} にアップデートしました")
                                }
                            }
                            Language::En => {
                                if !version_changed && !ver_label.is_empty() {
                                    format!("{pname} is already up to date (v{ver_label})")
                                } else if ver_label.is_empty() {
                                    format!("Updated {pname}")
                                } else {
                                    format!("Updated {pname} to v{ver_label}")
                                }
                            }
                        },
                    ));
                } else {
                    self.pending_notes.push((
                        NoteKind::Error,
                        match lang {
                            Language::Ja => format!(
                                "{pname} のアップデートに失敗しました: {}",
                                err_msg.unwrap_or_default()
                            ),
                            Language::En => {
                                format!("Failed to update {pname}: {}", err_msg.unwrap_or_default())
                            }
                        },
                    ));
                }
            }
            Err(err) => {
                if let Some(st) = self.provider_updates.states.get_mut(&scope_key) {
                    st.status = ProviderUpdateStatus::UpdateFailed;
                    st.last_update_error = Some(err.clone());
                }
                self.provider_updates.expanded_logs.insert(scope_key);
                self.pending_notes.push((
                    NoteKind::Error,
                    match lang {
                        Language::Ja => format!("{pname} のアップデートに失敗しました: {err}"),
                        Language::En => format!("Failed to update {pname}: {err}"),
                    },
                ));
            }
        }
    }

    /// Clickable badge shown in the sidebar footer when any provider CLI has an
    /// update available (so the user sees it without opening Settings).
    pub(super) fn render_sidebar_provider_update_badge(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let count = self.provider_update_available_count();
        if count == 0 {
            return None;
        }
        let lang = self.config.language;
        let label = match lang {
            Language::Ja => format!("CLI ↑{count}"),
            Language::En => format!("CLI ↑{count}"),
        };
        Some(
            div()
                .id("sidebar-provider-update-badge")
                .px_1p5()
                .py(px(1.0))
                .rounded(px(4.0))
                .bg(status_amber())
                .text_color(gpui::rgb(0x111111))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .child(label)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open_settings(SettingsSection::Providers);
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    /// Top control bar in Settings → Providers for version checks, batch update,
    /// and automatic check interval configuration.
    pub(super) fn render_provider_update_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let scope = self.providers_settings_scope;
        let checking = self
            .provider_updates
            .checking_ids
            .keys()
            .any(|(s, _)| *s == scope);
        let updatable_count = self.auto_updatable_providers_for(scope).len();
        let updating_any = self
            .provider_updates
            .updating_ids
            .iter()
            .any(|(s, _)| *s == scope);
        let auto_check = self.config.provider_updates.auto_check_enabled;
        let interval = self
            .config
            .provider_updates
            .effective_check_interval_minutes();

        div()
            .v_flex()
            .p_3()
            .gap_2()
            .rounded(px(8.0))
            .bg(theme.sidebar)
            .border_1()
            .border_color(theme.border)
            .child(
                div()
                    .h_flex()
                    .justify_between()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t(
                                lang,
                                "CLI バージョン管理・アップデート",
                                "CLI Version & Updates",
                            )))
                            .when(self.provider_update_available_count_for(scope) > 0, |el| {
                                let n = self.provider_update_available_count_for(scope);
                                el.child(
                                    div()
                                        .text_xs()
                                        .px_2()
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(status_amber())
                                        .text_color(gpui::rgb(0x111111))
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(match lang {
                                            Language::Ja => format!("{n} 件の更新あり"),
                                            Language::En => format!("{n} update(s) available"),
                                        }),
                                )
                            }),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("check-provider-updates")
                                    .small()
                                    .ghost()
                                    .disabled(checking)
                                    .label(if checking {
                                        t(lang, "確認中…", "Checking…")
                                    } else {
                                        t(lang, "アップデート確認", "Check for updates")
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.check_provider_updates_for_scope(scope, true);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("update-all-providers")
                                    .small()
                                    .primary()
                                    .disabled(updatable_count == 0 || updating_any)
                                    .label(if updatable_count > 0 {
                                        match lang {
                                            Language::Ja => {
                                                format!("一括アップデート ({updatable_count})")
                                            }
                                            Language::En => {
                                                format!("Update all ({updatable_count})")
                                            }
                                        }
                                    } else {
                                        t(lang, "一括アップデート", "Update all").to_string()
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.update_all_providers_for(scope);
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            // Automatic check toggle & interval
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("toggle-provider-auto-check")
                                    .xsmall()
                                    .ghost()
                                    .label(if auto_check {
                                        t(lang, "自動チェック: ON", "Auto-check: ON")
                                    } else {
                                        t(lang, "自動チェック: OFF", "Auto-check: OFF")
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.config.provider_updates.auto_check_enabled =
                                            !this.config.provider_updates.auto_check_enabled;
                                        this.save_config();
                                        cx.notify();
                                    })),
                            )
                            .when(auto_check, |el| {
                                el.child(t(lang, "間隔:", "Interval:")).children(
                                    CHECK_INTERVAL_PRESETS.iter().map(|&(mins, ja, en)| {
                                        let active = interval == mins;
                                        Button::new(SharedString::from(format!(
                                            "prov-check-int-{mins}"
                                        )))
                                        .xsmall()
                                        .ghost()
                                        .when(active, |b| b.primary())
                                        .label(t(lang, ja, en))
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.config
                                                    .provider_updates
                                                    .check_interval_minutes = mins;
                                                this.save_config();
                                                cx.notify();
                                            }),
                                        )
                                    }),
                                )
                            }),
                    )
                    .child(t(
                        lang,
                        "自動更新は無効（実行中セッションがあるプロバイダは保護されます）",
                        "Auto-update is off · Active sessions are protected during updates",
                    )),
            )
    }

    /// Version, install method, executable path, update actions, and update logs
    /// rendered inside each provider card.
    pub(super) fn render_provider_version_panel(
        &self,
        p: &ProviderConfig,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let scope = self.providers_settings_scope;
        let scope_key = (scope, p.id.clone());
        let state = self.provider_updates.states.get(&scope_key);
        let is_checking = self.provider_updates.checking_ids.contains_key(&scope_key);
        let is_updating = self.provider_updates.updating_ids.contains(&scope_key);
        let busy_sessions = self.agent_manager.active_sessions_for_provider(&p.id).len();
        let logs_expanded = self.provider_updates.expanded_logs.contains(&scope_key);

        let status = if is_updating {
            ProviderUpdateStatus::Updating
        } else {
            state
                .map(|s| s.status)
                .unwrap_or(ProviderUpdateStatus::Checking)
        };

        let (badge_bg, badge_fg, badge_text) = match status {
            ProviderUpdateStatus::Checking => (
                theme.background,
                theme.muted_foreground,
                if is_checking {
                    t(lang, "確認中…", "Checking…")
                } else {
                    t(lang, "未確認", "Unchecked")
                },
            ),
            ProviderUpdateStatus::UpToDate => (
                status_green().into(),
                gpui::rgb(0x111111).into(),
                t(lang, "最新", "Up to date"),
            ),
            ProviderUpdateStatus::UpdateAvailable => (
                accent().into(),
                accent_foreground().into(),
                t(lang, "アップデート可能", "Update available"),
            ),
            ProviderUpdateStatus::Updating => (
                accent().into(),
                accent_foreground().into(),
                t(lang, "アップデート中…", "Updating…"),
            ),
            ProviderUpdateStatus::UpdateFailed => (
                status_red().into(),
                gpui::rgb(0xffffff).into(),
                t(lang, "アップデート失敗", "Update failed"),
            ),
            ProviderUpdateStatus::NotInstalled => (
                theme.background,
                theme.muted_foreground,
                t(lang, "未インストール", "Not installed"),
            ),
            ProviderUpdateStatus::ManualUpdateRequired => (
                status_amber().into(),
                gpui::rgb(0x111111).into(),
                t(lang, "手動アップデートが必要", "Manual update required"),
            ),
            ProviderUpdateStatus::Incompatible => (
                status_red().into(),
                gpui::rgb(0xffffff).into(),
                t(lang, "非互換", "Incompatible"),
            ),
            ProviderUpdateStatus::CompatibilityUnknown => (
                theme.background,
                theme.muted_foreground,
                t(lang, "最新バージョン不明", "Latest version unknown"),
            ),
            ProviderUpdateStatus::CheckFailed => (
                status_amber().into(),
                gpui::rgb(0x111111).into(),
                t(lang, "確認失敗", "Check failed"),
            ),
        };

        let current_ver = state
            .and_then(|s| s.installation.current_version.as_deref())
            .map(|v| format!("v{v}"));
        let latest_ver = state
            .and_then(|s| s.latest.as_ref())
            .map(|l| format!("v{}", l.version));
        let install_method = state.map(|s| s.installation.install_method.label().to_string());
        let exec_path = state.and_then(|s| s.installation.executable_path.clone());
        let other_paths = state
            .map(|s| s.installation.other_paths.clone())
            .unwrap_or_default();
        let checked_at = state.and_then(|s| s.checked_at).map(format_checked_at);
        let release_notes_url = state.and_then(|s| s.release_notes_url.clone());
        let update_cmd = state.and_then(|s| s.update_command.clone());
        let manual_hint = state.and_then(|s| s.manual_update_hint.clone());
        let check_error = state.and_then(|s| s.check_error.clone());
        let compat_note = state.and_then(|s| match &s.compatibility {
            CompatibilityStatus::Compatible => None,
            CompatibilityStatus::Incompatible { reason } => Some(reason.clone()),
            CompatibilityStatus::Unknown => None,
        });
        let update_log = state.and_then(|s| s.last_update_log.clone());
        let update_err = state.and_then(|s| s.last_update_error.clone());

        let can_update = update_cmd.is_some()
            && !is_updating
            && state.is_some_and(|s| s.installation.installed)
            && matches!(
                status,
                ProviderUpdateStatus::UpdateAvailable
                    | ProviderUpdateStatus::UpdateFailed
                    | ProviderUpdateStatus::CheckFailed
                    | ProviderUpdateStatus::CompatibilityUnknown
                    | ProviderUpdateStatus::Incompatible
                    | ProviderUpdateStatus::UpToDate
            );
        let show_update_btn = update_cmd.is_some()
            && state.is_some_and(|s| s.installation.installed)
            && (status.is_auto_updatable()
                || matches!(
                    status,
                    ProviderUpdateStatus::UpdateFailed | ProviderUpdateStatus::Incompatible
                )
                || state.is_some_and(|s| s.latest.is_none()));

        let p_update = p.clone();
        let pid_logs = p.id.clone();

        div()
            .v_flex()
            .gap_1p5()
            .p_2p5()
            .rounded(px(6.0))
            .bg(theme.background)
            .border_1()
            .border_color(theme.border)
            // Row 1: Version status badge + versions + install method + checked time
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .px_2()
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(badge_bg)
                                    .text_color(badge_fg)
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(badge_text),
                            )
                            .when_some(current_ver, |el, cur| {
                                let label = match &latest_ver {
                                    Some(lat) if lat != &cur => format!("{cur} → {lat}"),
                                    Some(lat) => format!("{cur} ({}: {lat})", t(lang, "最新", "latest")),
                                    None => cur,
                                };
                                el.child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(label),
                                )
                            })
                            .when_some(install_method, |el, m| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .px_1p5()
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .border_1()
                                        .border_color(theme.border)
                                        .text_color(theme.muted_foreground)
                                        .child(m),
                                )
                            }),
                    )
                    .when_some(checked_at, |el, ts| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!(
                                    "{}: {ts}",
                                    t(lang, "最終確認", "Checked")
                                )),
                        )
                    }),
            )
            // Row 2: Executable path actually used by SAME (+ duplicate installations)
            .when_some(exec_path, |el, path| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(if other_paths.is_empty() {
                            format!("{}: {path}", t(lang, "使用中のパス", "Active binary"))
                        } else {
                            format!(
                                "{}: {path} ({}: {})",
                                t(lang, "使用中のパス", "Active binary"),
                                t(lang, "他に検出", "Also found"),
                                other_paths.join(", ")
                            )
                        }),
                )
            })
            // Compatibility / check error / manual update hint
            .when_some(compat_note, |el, reason| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(status_red())
                        .child(format!("{}: {reason}", t(lang, "互換性", "Compatibility"))),
                )
            })
            .when_some(check_error, |el, err| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(status_amber())
                        .child(format!("{}: {err}", t(lang, "確認エラー", "Check error"))),
                )
            })
            .when(status == ProviderUpdateStatus::ManualUpdateRequired, |el| {
                el.when_some(manual_hint.clone(), |el, hint| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(status_amber())
                            .child(hint),
                    )
                })
            })
            .when(busy_sessions > 0, |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(status_amber())
                        .child(match lang {
                            Language::Ja => format!(
                                "実行中セッション ({busy_sessions}) があるためアップデートは保留されます"
                            ),
                            Language::En => format!(
                                "Update deferred while {busy_sessions} session(s) are running"
                            ),
                        }),
                )
            })
            // Action row: Update / Release notes / View logs
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .when(show_update_btn, |el| {
                        let tip = update_cmd.clone().unwrap_or_default();
                        el.child(
                            Button::new(SharedString::from(format!("update-cli-{}", p.id)))
                                .xsmall()
                                .primary()
                                .disabled(!can_update || busy_sessions > 0)
                                .tooltip(format!("$ {tip}"))
                                .label(if is_updating {
                                    t(lang, "アップデート中…", "Updating…")
                                } else {
                                    t(lang, "アップデート", "Update")
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.update_provider_cli(p_update.clone(), scope);
                                    cx.notify();
                                })),
                        )
                    })
                    .when_some(release_notes_url, |el, url| {
                        el.child(
                            Button::new(SharedString::from(format!("release-notes-{}", p.id)))
                                .xsmall()
                                .ghost()
                                .label(t(lang, "リリースノート", "View release notes"))
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        )
                    })
                    .when(update_log.is_some() || update_err.is_some(), |el| {
                        el.child(
                            Button::new(SharedString::from(format!("toggle-upd-log-{}", p.id)))
                                .xsmall()
                                .ghost()
                                .label(if logs_expanded {
                                    t(lang, "更新ログを隠す", "Hide update logs")
                                } else {
                                    t(lang, "更新ログを表示", "View update logs")
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let log_key = (scope, pid_logs.clone());
                                    if !this.provider_updates.expanded_logs.remove(&log_key) {
                                        this.provider_updates
                                            .expanded_logs
                                            .insert(log_key);
                                    }
                                    cx.notify();
                                })),
                        )
                    }),
            )
            // Expandable update log panel
            .when(logs_expanded, |el| {
                let text = update_log
                    .or(update_err)
                    .unwrap_or_else(|| t(lang, "ログなし", "No log output").to_string());
                el.child(
                    div()
                        .text_xs()
                        .p_2()
                        .rounded(px(4.0))
                        .bg(theme.sidebar)
                        .border_1()
                        .border_color(theme.border)
                        .text_color(accent_text())
                        .child(text),
                )
            })
    }
}

fn format_checked_at(dt: DateTime<Utc>) -> String {
    dt.with_timezone(&Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}
