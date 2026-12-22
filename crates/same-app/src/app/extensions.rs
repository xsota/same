use super::refresh::RefreshGeneration;
use super::{
    accent_text, status_amber, status_green, status_red, NoteKind, SameAppView, UiAsyncMsg,
};
use crate::i18n::t;
use gpui::{
    div, prelude::FluentBuilder as _, px, AnyElement, Context, Div, Hsla, InteractiveElement as _,
    IntoElement, ParentElement, PathPromptOptions, SharedString, StatefulInteractiveElement as _,
    Styled, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::Input;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _};
use same_core::{
    ExtensionEntry, ExtensionKind, ExtensionRegistry, ExtensionRuntimeStatus, Language, Storage,
};
use same_ext_api::{ExtensionLogLevel, SettingFieldKind};
use same_ext_wasm::InstallSource;
use std::collections::HashMap;
use std::sync::Arc;

pub(super) struct ExtensionsUiState {
    pub registry: ExtensionRegistry,
    pub entries: Vec<ExtensionEntry>,
    pub enabled: HashMap<String, bool>,
    pub reload_generation: RefreshGeneration,
    pub pending_disable_id: Option<String>,
    pub pending_disable_active_runs: usize,
    pub pending_disable_active_tasks: usize,
}

pub(super) struct ExtensionsReload {
    generation: u64,
    entries: Option<Vec<ExtensionEntry>>,
    enabled: HashMap<String, bool>,
}

impl ExtensionsUiState {
    pub(super) fn new(storage: &Storage) -> Self {
        let registry = official_registry();
        let entries = registry.list(storage).unwrap_or_default();
        let enabled = cached_enabled_flags(&registry, storage);
        Self {
            registry,
            entries,
            enabled,
            reload_generation: RefreshGeneration::default(),
            pending_disable_id: None,
            pending_disable_active_runs: 0,
            pending_disable_active_tasks: 0,
        }
    }

    pub(super) fn is_enabled(&self, id: &str) -> bool {
        self.enabled.get(id).copied().unwrap_or(false)
    }
}

/// Every official native extension shipped with the app.
fn official_registry() -> ExtensionRegistry {
    let quest = same_ext_quest::extension_registry()
        .get("same.quest")
        .cloned()
        .expect("same.quest is bundled");
    ExtensionRegistry::from_descriptors(vec![quest, same_ext_generative_ui::descriptor()])
        .expect("bundled extension ids are unique")
}

fn cached_enabled_flags(registry: &ExtensionRegistry, storage: &Storage) -> HashMap<String, bool> {
    let mut map = HashMap::new();
    if let Ok(entries) = registry.list(storage) {
        for entry in entries {
            map.insert(entry.descriptor.id.to_string(), entry.enabled);
        }
    }
    if let Ok(installed) = storage.list_installed_extensions() {
        for rec in installed {
            let enabled = storage
                .get_extension_enabled(&rec.id)
                .ok()
                .flatten()
                .unwrap_or(false);
            map.insert(rec.id, enabled);
        }
    }
    map
}

impl SameAppView {
    pub(super) fn refresh_extensions_state(&mut self) {
        self.extensions_ui.reload_generation.bump();
        if let Ok(entries) = self.extensions_ui.registry.list(&self.storage) {
            self.extensions_ui.entries = entries;
        }
        self.extensions_ui.enabled =
            cached_enabled_flags(&self.extensions_ui.registry, &self.storage);
        self.wasm_ui.reload_metadata(&self.storage);
    }

    /// Runs [`Self::refresh_extensions_state`] on a blocking worker so SQLite reads do not touch the UI thread.
    pub(super) fn refresh_extensions_state_async(&mut self) {
        let generation = self.extensions_ui.reload_generation.bump();
        let registry = self.extensions_ui.registry.clone();
        let storage = Arc::clone(&self.storage);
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

    pub(super) fn apply_extensions_reload(&mut self, reload: ExtensionsReload) -> bool {
        if !self
            .extensions_ui
            .reload_generation
            .is_current(reload.generation)
        {
            return false;
        }
        if let Some(entries) = reload.entries {
            self.extensions_ui.entries = entries;
        }
        self.extensions_ui.enabled = reload.enabled;
        self.wasm_ui.reload_metadata(&self.storage);
        true
    }

    fn request_disable_extension(
        &mut self,
        extension_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .wasm_ui
            .installed
            .iter()
            .any(|(r, _)| r.id == extension_id)
        {
            self.set_extension_enabled(extension_id, false, window, cx);
            return;
        }
        if self.extensions_ui.pending_disable_id.as_deref() == Some(extension_id) {
            return;
        }
        let (active_runs, active_tasks) = super::ext::registered(extension_id)
            .map(|ext| ext.disable_impact(self))
            .unwrap_or((0, 0));
        if active_runs == 0 && active_tasks == 0 {
            self.set_extension_enabled(extension_id, false, window, cx);
            return;
        }
        self.extensions_ui.pending_disable_id = Some(extension_id.to_string());
        self.extensions_ui.pending_disable_active_runs = active_runs;
        self.extensions_ui.pending_disable_active_tasks = active_tasks;
        cx.notify();
    }

    pub(super) fn cancel_disable_extension(&mut self, cx: &mut Context<Self>) {
        self.extensions_ui.pending_disable_id = None;
        self.extensions_ui.pending_disable_active_runs = 0;
        self.extensions_ui.pending_disable_active_tasks = 0;
        cx.notify();
    }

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
        self.set_extension_enabled(&extension_id, false, window, cx);
    }

    pub(super) fn set_extension_enabled(
        &mut self,
        extension_id: &str,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let native_ext = super::ext::registered(extension_id);
        let is_wasm = self
            .wasm_ui
            .installed
            .iter()
            .any(|(r, _)| r.id == extension_id);

        let mut prepared_note: Option<String> = None;
        if !enabled {
            if let Some(ext) = native_ext {
                let Some(prepared) = ext.prepare_disable(self, cx) else {
                    return;
                };
                if !prepared.note.is_empty() {
                    prepared_note = Some(prepared.note);
                }
            } else if is_wasm {
                self.fallback_if_wasm_disabled_or_faulted(extension_id);
                let _ = self.wasm_ui.manager.stop_extension(extension_id);
            }
        }

        let persist_res = if native_ext.is_some() {
            self.extensions_ui.registry.set_enabled(
                &self.storage,
                Some(&self.events),
                extension_id,
                enabled,
            )
        } else {
            self.storage
                .set_extension_enabled(extension_id, enabled)
                .map(|()| {
                    self.events
                        .publish(same_core::SameEvent::ExtensionStateChanged {
                            extension_id: extension_id.to_string(),
                            enabled,
                        });
                })
        };
        if let Err(err) = persist_res {
            self.note(NoteKind::Error, format!("{err:#}"));
            return;
        }

        if enabled {
            if let Some(ext) = native_ext {
                ext.after_enable(self);
            } else if is_wasm {
                if let Err(err) = self.wasm_ui.manager.start_extension(extension_id) {
                    self.note(NoteKind::Error, format!("{err:#}"));
                }
            }
        } else if let Some(ext) = native_ext {
            ext.after_disable(self, window, cx);
        }
        if let Some(note_msg) = prepared_note {
            self.note(NoteKind::Info, note_msg);
        }

        self.refresh_extensions_state();
        self.sync_wasm_active_context();
        // Fence routing may have changed: drop inline caches and lay out again.
        self.chat_inline.release();
        self.feed.remeasure();
        cx.notify();
    }

    pub(super) fn request_enable_wasm_extension(
        &mut self,
        extension_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let grants = self
            .wasm_ui
            .capabilities_by_ext
            .get(extension_id)
            .cloned()
            .unwrap_or_default();
        let has_ungranted = grants.iter().any(|g| !g.granted);
        if has_ungranted {
            self.wasm_ui.pending_permission_enable_id = Some(extension_id.to_string());
            cx.notify();
            return;
        }
        self.set_extension_enabled(extension_id, true, window, cx);
    }

    pub(super) fn cancel_permission_enable(&mut self, cx: &mut Context<Self>) {
        self.wasm_ui.pending_permission_enable_id = None;
        cx.notify();
    }

    pub(super) fn confirm_permission_enable(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ext_id) = self.wasm_ui.pending_permission_enable_id.take() else {
            return;
        };
        if let Ok(grants) = self.storage.get_extension_capabilities(&ext_id) {
            for grant in grants {
                if !grant.granted {
                    let _ = self.storage.set_extension_capability_granted(
                        &ext_id,
                        &grant.capability,
                        &grant.scope,
                        true,
                    );
                }
            }
        }
        if let Some(manifest) = self
            .wasm_ui
            .installed
            .iter()
            .find(|(r, _)| r.id == ext_id)
            .map(|(_, m)| m.clone())
        {
            self.wasm_ui
                .manager
                .refresh_subscriptions(&ext_id, &manifest);
        }
        self.set_extension_enabled(&ext_id, true, window, cx);
    }

    pub(super) fn request_uninstall_wasm_extension(
        &mut self,
        extension_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.wasm_ui.pending_uninstall_id = Some(extension_id.to_string());
        self.wasm_ui.pending_uninstall_delete_data = false;
        cx.notify();
    }

    pub(super) fn cancel_uninstall_wasm_extension(&mut self, cx: &mut Context<Self>) {
        self.wasm_ui.pending_uninstall_id = None;
        cx.notify();
    }

    pub(super) fn confirm_uninstall_wasm_extension(&mut self, cx: &mut Context<Self>) {
        let Some(ext_id) = self.wasm_ui.pending_uninstall_id.take() else {
            return;
        };
        let delete_data = self.wasm_ui.pending_uninstall_delete_data;
        self.fallback_if_wasm_disabled_or_faulted(&ext_id);
        match self.wasm_ui.package_manager.uninstall(&ext_id, delete_data) {
            Ok(()) => {
                if self.wasm_ui.expanded_detail_id.as_deref() == Some(ext_id.as_str()) {
                    self.wasm_ui.expanded_detail_id = None;
                }
                self.refresh_extensions_state();
                let lang = self.config.language;
                self.note(
                    NoteKind::Success,
                    match lang {
                        Language::Ja => format!("{ext_id} をアンインストールしました"),
                        Language::En => format!("Uninstalled {ext_id}"),
                    },
                );
            }
            Err(err) => {
                self.note(NoteKind::Error, format!("{err:#}"));
            }
        }
        cx.notify();
    }

    fn restart_wasm_extension(&mut self, extension_id: &str, cx: &mut Context<Self>) {
        let manager = self.wasm_ui.manager.clone();
        let ext_id = extension_id.to_string();
        let tx = self.ui_tx.clone();
        let lang = self.config.language;
        match manager.restart_extension(&ext_id) {
            Ok(()) => {
                let _ = tx.send(UiAsyncMsg::WasmHost(
                    same_ext_wasm::WasmHostEvent::UiDirty {
                        extension_id: ext_id.clone(),
                    },
                ));
                self.refresh_extensions_state();
                self.note(
                    NoteKind::Success,
                    match lang {
                        Language::Ja => format!("{ext_id} を再起動しました"),
                        Language::En => format!("Restarted {ext_id}"),
                    },
                );
            }
            Err(err) => {
                self.refresh_extensions_state();
                self.note(NoteKind::Error, format!("{err:#}"));
            }
        }
        cx.notify();
    }

    fn toggle_wasm_capability(
        &mut self,
        extension_id: &str,
        capability: &str,
        scope: &str,
        granted: bool,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) =
            self.storage
                .set_extension_capability_granted(extension_id, capability, scope, granted)
        {
            self.note(NoteKind::Error, format!("{err:#}"));
            return;
        }
        if capability == "ui" && !granted {
            self.fallback_if_wasm_disabled_or_faulted(extension_id);
        }
        if let Some(manifest) = self
            .wasm_ui
            .installed
            .iter()
            .find(|(r, _)| r.id == extension_id)
            .map(|(_, m)| m.clone())
        {
            self.wasm_ui
                .manager
                .refresh_subscriptions(extension_id, &manifest);
        }
        self.wasm_ui.reload_metadata(&self.storage);
        cx.notify();
    }

    fn set_wasm_setting_value(
        &mut self,
        extension_id: &str,
        key: &str,
        value_json: &str,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = self
            .storage
            .set_extension_setting(extension_id, key, value_json)
        {
            self.note(NoteKind::Error, format!("{err:#}"));
            return;
        }
        self.wasm_ui.reload_metadata(&self.storage);
        cx.notify();
    }

    fn clear_wasm_extension_logs(&mut self, extension_id: &str, cx: &mut Context<Self>) {
        if let Err(err) = self.storage.clear_extension_logs(extension_id) {
            self.note(NoteKind::Error, format!("{err:#}"));
            return;
        }
        self.wasm_ui.reload_metadata(&self.storage);
        cx.notify();
    }

    fn pick_install_extension_package(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some(SharedString::from(t(
                self.config.language,
                "Extension フォルダまたは .tar.gz / .zip を選択",
                "Select an extension directory or .tar.gz / .zip archive",
            ))),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |this, cx| {
                        let source = if path.is_dir() {
                            InstallSource::Directory(path)
                        } else {
                            InstallSource::Archive(path)
                        };
                        this.install_wasm_extension_async(source);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn pick_update_extension_package(&mut self, extension_id: String, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some(SharedString::from(t(
                self.config.language,
                "更新パッケージ（フォルダまたは .tar.gz / .zip）を選択",
                "Select update package (directory or .tar.gz / .zip)",
            ))),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |this, cx| {
                        let source = if path.is_dir() {
                            InstallSource::Directory(path)
                        } else {
                            InstallSource::Archive(path)
                        };
                        this.update_wasm_extension_async(extension_id.clone(), source);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    pub(super) fn render_extensions_settings(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let lang = self.config.language;

        let mut list = div().v_flex().gap_2p5();

        // Install Sandboxed Extension Card
        let url_val = self.wasm_ui.install_url_input.read(cx).value().to_string();
        let url_non_empty = !url_val.trim().is_empty();
        list = list.child(
            div()
                .v_flex()
                .gap_2()
                .p_3()
                .rounded(px(8.0))
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(t(
                                    lang,
                                    "第三者製 Extension (WASM) をインストール",
                                    "Install Sandboxed Extension (WASM)",
                                )),
                        )
                        .child(
                            Button::new("ext-pick-local-pkg")
                                .xsmall()
                                .outline()
                                .disabled(self.wasm_ui.installing)
                                .label(t(
                                    lang,
                                    "フォルダ / アーカイブを選択…",
                                    "Choose Folder / Archive…",
                                ))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.pick_install_extension_package(cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.wasm_ui.install_url_input).small()),
                        )
                        .child(
                            Button::new("ext-install-url")
                                .xsmall()
                                .primary()
                                .disabled(self.wasm_ui.installing || !url_non_empty)
                                .label(if self.wasm_ui.installing {
                                    t(lang, "導入中…", "Installing…")
                                } else {
                                    t(lang, "インストール", "Install")
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let raw = this
                                        .wasm_ui
                                        .install_url_input
                                        .read(cx)
                                        .value()
                                        .to_string();
                                    match InstallSource::from_input(&raw) {
                                        Ok(source) => this.install_wasm_extension_async(source),
                                        Err(err) => {
                                            this.note(NoteKind::Error, format!("{err:#}"));
                                        }
                                    }
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(t(
                            lang,
                            "ローカルパス、.tar.gz / .zip、HTTPS URL、または github:owner/repo[@tag] を指定できます。same.* 名前空間は予約済みです。",
                            "Supports local directory, .tar.gz / .zip archive, HTTPS URL, or github:owner/repo[@tag]. The same.* namespace is reserved.",
                        )),
                ),
        );

        // Builtin / Native Extensions
        let native_entries: Vec<&ExtensionEntry> = self
            .extensions_ui
            .entries
            .iter()
            .filter(|e| e.descriptor.kind == ExtensionKind::Native)
            .collect();

        if !native_entries.is_empty() {
            list = list.child(
                div()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .mt_1()
                    .child(t(
                        lang,
                        "同梱 Extension (Native)",
                        "Built-in Extensions (Native)",
                    )),
            );
        }

        for (index, entry) in native_entries.into_iter().enumerate() {
            let desc = &entry.descriptor;
            let ext_id = desc.id.to_string();
            let title = match lang {
                Language::Ja => desc.name.ja.clone(),
                Language::En => desc.name.en.clone(),
            };
            let description = match lang {
                Language::Ja => desc.description.ja.clone(),
                Language::En => desc.description.en.clone(),
            };
            let is_enabled = entry.enabled;
            let (active_runs, _) = if is_enabled {
                super::ext::registered(&ext_id)
                    .map(|ext| ext.disable_impact(self))
                    .unwrap_or((0, 0))
            } else {
                (0, 0)
            };

            let status_label = if !is_enabled {
                t(lang, "無効", "Disabled")
            } else if active_runs > 0 {
                t(lang, "実行中", "Active")
            } else {
                t(lang, "有効", "Enabled")
            };
            let status_fg: Hsla = if !is_enabled {
                theme.muted_foreground
            } else if active_runs > 0 {
                status_amber().into()
            } else {
                status_green().into()
            };

            let toggle_id = ext_id.clone();
            let card = div()
                .v_flex()
                .gap_2()
                .p_3()
                .rounded(px(8.0))
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .flex_wrap()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .text_color(theme.foreground)
                                                .child(title),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded(px(4.0))
                                                .bg(theme.secondary)
                                                .text_color(theme.muted_foreground)
                                                .child(t(lang, "公式 Native", "Official Native")),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded(px(4.0))
                                                .bg(status_fg.opacity(0.14))
                                                .text_color(status_fg)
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
                                        .child(format!("ID: {} · v{}", desc.id, desc.version)),
                                ),
                        )
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1p5()
                                .flex_shrink_0()
                                .child(
                                    Button::new(("ext-enable", index))
                                        .xsmall()
                                        .toggled(is_enabled)
                                        .when(is_enabled, |b| b.primary())
                                        .when(!is_enabled, |b| b.outline())
                                        .label(if is_enabled {
                                            t(lang, "有効化済み", "Enabled")
                                        } else {
                                            t(lang, "有効にする", "Enable")
                                        })
                                        .disabled(is_enabled)
                                        .on_click(cx.listener({
                                            let id = toggle_id.clone();
                                            move |this, _, window, cx| {
                                                this.set_extension_enabled(&id, true, window, cx);
                                            }
                                        })),
                                )
                                .child(
                                    Button::new(("ext-disable", index))
                                        .xsmall()
                                        .outline()
                                        .label(t(lang, "無効にする", "Disable"))
                                        .disabled(!is_enabled)
                                        .on_click(cx.listener({
                                            let id = toggle_id;
                                            move |this, _, window, cx| {
                                                this.request_disable_extension(&id, window, cx);
                                            }
                                        })),
                                ),
                        ),
                );
            list = list.child(card);
        }

        // Sandboxed (WASM) Extensions
        list = list.child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .mt_1()
                .child(t(
                    lang,
                    "インストール済み WASM Extensions",
                    "Installed WASM Extensions",
                )),
        );

        if self.wasm_ui.installed.is_empty() {
            list = list.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .px_3()
                    .py_2()
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(theme.border)
                    .child(t(
                        lang,
                        "インストール済みの WASM Extension はありません。上のカードからローカルパッケージや URL を導入できます。",
                        "No WASM extensions installed yet. Install one from a local package or URL above.",
                    )),
            );
        } else {
            for (index, (rec, manifest)) in self.wasm_ui.installed.iter().enumerate() {
                let ext_id = rec.id.clone();
                let is_enabled = self.extensions_ui.is_enabled(&ext_id);
                let is_faulted = rec.runtime_status == ExtensionRuntimeStatus::Faulted;
                let expanded = self.wasm_ui.expanded_detail_id.as_deref() == Some(ext_id.as_str());
                let name = match lang {
                    Language::Ja => manifest.name.ja.clone(),
                    Language::En => manifest.name.en.clone(),
                };
                let description = match lang {
                    Language::Ja => manifest.description.ja.clone(),
                    Language::En => manifest.description.en.clone(),
                };
                let status_label = if is_faulted {
                    t(lang, "異常停止 (Faulted)", "Faulted")
                } else if is_enabled {
                    t(lang, "実行中", "Running")
                } else {
                    t(lang, "無効", "Disabled")
                };
                let status_fg: Hsla = if is_faulted {
                    status_red().into()
                } else if is_enabled {
                    status_green().into()
                } else {
                    theme.muted_foreground
                };

                let grants = self
                    .wasm_ui
                    .capabilities_by_ext
                    .get(&ext_id)
                    .cloned()
                    .unwrap_or_default();
                let granted_count = grants.iter().filter(|g| g.granted).count();

                let eid_toggle = ext_id.clone();
                let eid_disable = ext_id.clone();
                let eid_restart = ext_id.clone();
                let eid_expand = ext_id.clone();

                let mut card = div()
                    .v_flex()
                    .gap_2()
                    .p_3()
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(if is_faulted {
                        Hsla::from(status_red()).opacity(0.45)
                    } else {
                        theme.border
                    })
                    .bg(theme.background)
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .flex_wrap()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .text_color(theme.foreground)
                                                    .child(name),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded(px(4.0))
                                                    .bg(Hsla::from(accent_text()).opacity(0.12))
                                                    .text_color(accent_text())
                                                    .child("WASM"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded(px(4.0))
                                                    .bg(status_fg.opacity(0.14))
                                                    .text_color(status_fg)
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
                                        div().text_xs().text_color(theme.muted_foreground).child(
                                            format!(
                                                "ID: {} · v{} · {}: {}/{}",
                                                rec.id,
                                                rec.version,
                                                t(lang, "許可済み権限", "Permissions"),
                                                granted_count,
                                                grants.len(),
                                            ),
                                        ),
                                    )
                                    .when_some(rec.fault_reason.clone(), |d, reason| {
                                        d.child(
                                            div().text_xs().text_color(status_red()).child(reason),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap_1p5()
                                    .flex_shrink_0()
                                    .when(is_faulted, |row| {
                                        row.child(
                                            Button::new(("wasm-restart", index))
                                                .xsmall()
                                                .primary()
                                                .label(t(lang, "再起動", "Restart"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.restart_wasm_extension(&eid_restart, cx);
                                                })),
                                        )
                                    })
                                    .child(
                                        Button::new(("wasm-enable", index))
                                            .xsmall()
                                            .toggled(is_enabled && !is_faulted)
                                            .when(is_enabled && !is_faulted, |b| b.primary())
                                            .when(!is_enabled || is_faulted, |b| b.outline())
                                            .label(if is_enabled {
                                                t(lang, "有効化済み", "Enabled")
                                            } else {
                                                t(lang, "有効にする", "Enable")
                                            })
                                            .disabled(is_enabled)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.request_enable_wasm_extension(
                                                    &eid_toggle,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new(("wasm-disable", index))
                                            .xsmall()
                                            .outline()
                                            .label(t(lang, "無効にする", "Disable"))
                                            .disabled(!is_enabled)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.request_disable_extension(
                                                    &eid_disable,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new(("wasm-details", index))
                                            .xsmall()
                                            .ghost()
                                            .label(if expanded {
                                                t(lang, "閉じる", "Hide")
                                            } else {
                                                t(lang, "詳細 / 権限 / ログ", "Details / Logs")
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if this.wasm_ui.expanded_detail_id.as_deref()
                                                    == Some(eid_expand.as_str())
                                                {
                                                    this.wasm_ui.expanded_detail_id = None;
                                                } else {
                                                    this.wasm_ui.expanded_detail_id =
                                                        Some(eid_expand.clone());
                                                }
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    );

                if expanded {
                    card = card.child(self.render_wasm_extension_details(rec, manifest, cx));
                }
                list = list.child(card);
            }
        }

        div()
            .v_flex()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(t(lang, "Extensions 管理", "Extensions")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(t(
                        lang,
                        "有効・無効や権限は再起動後も維持されます。すべての Extension を無効化しても SAME 本体は正常に動作します。",
                        "Enable state and capability grants persist across restarts. SAME works normally even when all extensions are disabled.",
                    )),
            )
            .child(list)
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!(
                        "{}: {}",
                        t(lang, "登録済み Extension 数", "Registered extensions"),
                        self.extensions_ui.entries.len() + self.wasm_ui.installed.len()
                    )),
            )
    }

    fn render_wasm_extension_details(
        &self,
        rec: &same_core::InstalledExtensionRecord,
        manifest: &same_ext_api::ExtensionManifest,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let ext_id = rec.id.clone();

        let grants = self
            .wasm_ui
            .capabilities_by_ext
            .get(&ext_id)
            .cloned()
            .unwrap_or_default();
        let settings_map = self
            .wasm_ui
            .settings_by_ext
            .get(&ext_id)
            .cloned()
            .unwrap_or_default();
        let logs = self
            .wasm_ui
            .logs_by_ext
            .get(&ext_id)
            .cloned()
            .unwrap_or_default();
        let usage_bytes = self
            .wasm_ui
            .usage_bytes_by_ext
            .get(&ext_id)
            .copied()
            .unwrap_or(0);
        let quota_kb = manifest.runtime.storage_quota_kb;

        let eid_upd = ext_id.clone();
        let eid_uninst = ext_id.clone();
        let eid_clear_logs = ext_id.clone();

        let mut panel = div()
            .v_flex()
            .gap_2p5()
            .pt_2()
            .mt_1()
            .border_t_1()
            .border_color(theme.border)
            // Metadata + Actions bar
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "{}: {} · {}: {:.1} KB / {} KB · SHA256: {}…",
                                t(lang, "ライセンス", "License"),
                                manifest.license.as_deref().unwrap_or("-"),
                                t(lang, "ストレージ", "Storage"),
                                usage_bytes as f64 / 1024.0,
                                quota_kb,
                                &rec.sha256.chars().take(12).collect::<String>(),
                            )),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Button::new(SharedString::from(format!("wasm-update-{ext_id}")))
                                    .xsmall()
                                    .outline()
                                    .label(t(lang, "更新…", "Update…"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.pick_update_extension_package(eid_upd.clone(), cx);
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("wasm-uninstall-{ext_id}")))
                                    .xsmall()
                                    .danger()
                                    .label(t(lang, "アンインストール", "Uninstall"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.request_uninstall_wasm_extension(&eid_uninst, cx);
                                    })),
                            ),
                    ),
            );

        // Permissions
        let mut perm_col = div().v_flex().gap_1().child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(t(
                    lang,
                    "要求権限と許可状態",
                    "Requested & Granted Capabilities",
                )),
        );
        if grants.is_empty() {
            perm_col = perm_col.child(div().text_xs().text_color(theme.muted_foreground).child(t(
                lang,
                "追加権限なし",
                "No special capabilities requested",
            )));
        } else {
            for (gix, grant) in grants.iter().enumerate() {
                let eid_g = ext_id.clone();
                let cap = grant.capability.clone();
                let scope = grant.scope.clone();
                let next = !grant.granted;
                let label = if grant.scope.is_empty() {
                    grant.capability.clone()
                } else {
                    format!("{}:{}", grant.capability, grant.scope)
                };
                perm_col = perm_col.child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded(px(6.0))
                        .bg(theme.secondary)
                        .child(div().text_xs().child(label))
                        .child(
                            Button::new(SharedString::from(format!("wasm-cap-{ext_id}-{gix}")))
                                .xsmall()
                                .toggled(grant.granted)
                                .when(grant.granted, |b| b.primary())
                                .when(!grant.granted, |b| b.outline())
                                .label(if grant.granted {
                                    t(lang, "許可済み", "Granted")
                                } else {
                                    t(lang, "未許可", "Denied")
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_wasm_capability(&eid_g, &cap, &scope, next, cx);
                                })),
                        ),
                );
            }
        }
        panel = panel.child(perm_col);

        // Extension-specific settings
        if !manifest.contributions.settings.is_empty() {
            let mut settings_col = div().v_flex().gap_1().child(
                div()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(t(lang, "Extension 固有設定", "Extension Settings")),
            );
            for (six, field) in manifest.contributions.settings.iter().enumerate() {
                let label = match lang {
                    Language::Ja => field.label.ja.clone(),
                    Language::En => field.label.en.clone(),
                };
                let cur_json = settings_map
                    .get(&field.key)
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
                    .unwrap_or_else(|| field.default.clone());

                let eid_s = ext_id.clone();
                let key_s = field.key.clone();

                let control: AnyElement = match field.kind {
                    SettingFieldKind::Boolean => {
                        let checked = cur_json.as_bool().unwrap_or(false);
                        Button::new(SharedString::from(format!(
                            "wasm-setting-bool-{ext_id}-{six}"
                        )))
                        .xsmall()
                        .toggled(checked)
                        .when(checked, |b| b.primary())
                        .when(!checked, |b| b.outline())
                        .label(if checked { "ON" } else { "OFF" })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let val = if checked { "false" } else { "true" };
                            this.set_wasm_setting_value(&eid_s, &key_s, val, cx);
                        }))
                        .into_any_element()
                    }
                    SettingFieldKind::Select => {
                        let cur_str = cur_json.as_str().unwrap_or("").to_string();
                        let mut row = div().h_flex().flex_wrap().gap_1();
                        for (oix, opt) in field.options.iter().enumerate() {
                            let is_sel = cur_str == opt.value;
                            let opt_label = match lang {
                                Language::Ja => opt.label.ja.clone(),
                                Language::En => opt.label.en.clone(),
                            };
                            let eid_o = ext_id.clone();
                            let key_o = field.key.clone();
                            let val_json = serde_json::to_string(&opt.value)
                                .unwrap_or_else(|_| "\"\"".to_string());
                            row =
                                row.child(
                                    Button::new(SharedString::from(format!(
                                        "wasm-setting-sel-{ext_id}-{six}-{oix}"
                                    )))
                                    .xsmall()
                                    .toggled(is_sel)
                                    .when(is_sel, |b| b.primary())
                                    .when(!is_sel, |b| b.outline())
                                    .label(opt_label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.set_wasm_setting_value(&eid_o, &key_o, &val_json, cx);
                                    })),
                                );
                        }
                        row.into_any_element()
                    }
                    SettingFieldKind::String | SettingFieldKind::Integer => div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(cur_json.to_string())
                        .into_any_element(),
                };

                settings_col = settings_col.child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded(px(6.0))
                        .bg(theme.secondary)
                        .child(div().text_xs().child(label))
                        .child(control),
                );
            }
            panel = panel.child(settings_col);
        }

        // Logs viewer
        let mut logs_col = div().v_flex().gap_1().child(
            div()
                .h_flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(t(lang, "診断ログ", "Logs & Diagnostics")),
                )
                .when(!logs.is_empty(), |d| {
                    d.child(
                        Button::new(SharedString::from(format!("wasm-logs-clear-{ext_id}")))
                            .xsmall()
                            .ghost()
                            .label(t(lang, "消去", "Clear"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.clear_wasm_extension_logs(&eid_clear_logs, cx);
                            })),
                    )
                }),
        );

        if logs.is_empty() {
            logs_col = logs_col.child(div().text_xs().text_color(theme.muted_foreground).child(t(
                lang,
                "ログはまだありません",
                "No logs recorded",
            )));
        } else {
            let mut entries_box = div()
                .id(SharedString::from(format!("wasm-logs-box-{ext_id}")))
                .v_flex()
                .gap_0p5()
                .max_h(px(160.0))
                .overflow_y_scroll()
                .p_2()
                .rounded(px(6.0))
                .bg(theme.secondary);
            for entry in logs.iter().take(20) {
                let lvl_color: Hsla = match entry.level {
                    ExtensionLogLevel::Error => status_red().into(),
                    ExtensionLogLevel::Warn => status_amber().into(),
                    _ => theme.muted_foreground,
                };
                entries_box =
                    entries_box.child(div().text_xs().text_color(lvl_color).child(format!(
                        "[{}] {}",
                        entry.level.as_str(),
                        entry.message
                    )));
            }
            logs_col = logs_col.child(entries_box);
        }
        panel = panel.child(logs_col);

        panel.into_any_element()
    }

    pub(super) fn render_extension_disable_dialog(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ext_id = self.extensions_ui.pending_disable_id.clone()?;
        let lang = self.config.language;
        let theme = cx.theme().clone();
        let desc = self.extensions_ui.registry.get(&ext_id);
        let name = desc
            .map(|d| match lang {
                Language::Ja => d.name.ja.clone(),
                Language::En => d.name.en.clone(),
            })
            .unwrap_or_else(|| ext_id.clone());
        let active_runs = self.extensions_ui.pending_disable_active_runs;
        let active_tasks = self.extensions_ui.pending_disable_active_tasks;

        let copy = super::ext::registered(&ext_id)
            .map(|ext| ext.disable_dialog_copy(lang, active_runs, active_tasks));
        let confirm_label = copy
            .as_ref()
            .and_then(|c| c.confirm_label.clone())
            .unwrap_or_else(|| t(lang, "無効にする", "Disable").to_string());
        let active_warning = copy.as_ref().and_then(|c| c.active_warning.clone());
        let bullets = copy.map(|c| c.bullets).unwrap_or_default();
        let body = active_warning.unwrap_or_else(|| {
            if active_runs > 0 || active_tasks > 0 {
                match lang {
                    Language::Ja => format!(
                        "実行中のタスク・購読が停止されます（実行中 {active_runs} 件）。"
                    ),
                    Language::En => format!(
                        "Active runs and subscriptions will stop ({active_runs} active)."
                    ),
                }
            } else {
                match lang {
                    Language::Ja => format!(
                        "{name} を無効化します。保存済みデータは保持され、あとから再度有効化できます。"
                    ),
                    Language::En => format!(
                        "Disable {name}. Stored extension data is preserved and can be re-enabled anytime."
                    ),
                }
            }
        });

        Some(
            div()
                .id("extension-disable-overlay")
                .absolute()
                .inset_0()
                .bg(gpui::hsla(0.0, 0.0, 0.0, 0.5))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.cancel_disable_extension(cx);
                    }),
                )
                .child(
                    div()
                        .v_flex()
                        .w(px(460.0))
                        .p_4()
                        .gap_3()
                        .rounded(px(10.0))
                        .bg(theme.background)
                        .border_1()
                        .border_color(theme.border)
                        .shadow_lg()
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(div().text_base().font_weight(gpui::FontWeight::BOLD).child(
                            match lang {
                                Language::Ja => format!("{name} を無効にしますか？"),
                                Language::En => format!("Disable {name}?"),
                            },
                        ))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(body),
                        )
                        .when(!bullets.is_empty(), |d| {
                            d.child(
                                div()
                                    .v_flex()
                                    .gap_1()
                                    .children(bullets.into_iter().map(|b| {
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(format!("• {b}"))
                                    })),
                            )
                        })
                        .child(
                            div()
                                .h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("ext-disable-cancel")
                                        .small()
                                        .ghost()
                                        .label(t(lang, "キャンセル", "Cancel"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.cancel_disable_extension(cx);
                                        })),
                                )
                                .child(
                                    Button::new("ext-disable-confirm")
                                        .small()
                                        .danger()
                                        .label(confirm_label)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.confirm_disable_extension(window, cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    pub(super) fn render_extension_permission_dialog(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ext_id = self.wasm_ui.pending_permission_enable_id.clone()?;
        let lang = self.config.language;
        let theme = cx.theme().clone();
        let name = self
            .wasm_ui
            .installed
            .iter()
            .find(|(r, _)| r.id == ext_id)
            .map(|(_, m)| match lang {
                Language::Ja => m.name.ja.clone(),
                Language::En => m.name.en.clone(),
            })
            .unwrap_or_else(|| ext_id.clone());
        let grants = self
            .wasm_ui
            .capabilities_by_ext
            .get(&ext_id)
            .cloned()
            .unwrap_or_default();

        Some(
            div()
                .id("extension-permission-overlay")
                .absolute()
                .inset_0()
                .bg(gpui::hsla(0.0, 0.0, 0.0, 0.5))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.cancel_permission_enable(cx);
                    }),
                )
                .child(
                    div()
                        .v_flex()
                        .w(px(480.0))
                        .p_4()
                        .gap_3()
                        .rounded(px(10.0))
                        .bg(theme.background)
                        .border_1()
                        .border_color(theme.border)
                        .shadow_lg()
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .text_base()
                                .font_weight(gpui::FontWeight::BOLD)
                                .child(match lang {
                                    Language::Ja => format!("{name} の権限を許可して有効化"),
                                    Language::En => format!("Grant Permissions & Enable {name}"),
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(t(
                                    lang,
                                    "第三者製 WASM Extension は明示的に許可した権限のみを利用できます。ファイルシステム直接アクセス・ネットワーク・任意コマンド実行・認証情報アクセスは常に禁止されています。",
                                    "Sandboxed WASM extensions can only access capabilities you grant. Direct filesystem, network, shell execution, and credentials are always denied.",
                                )),
                        )
                        .child({
                            let mut col = div().v_flex().gap_1();
                            for grant in grants {
                                let label = if grant.scope.is_empty() {
                                    grant.capability
                                } else {
                                    format!("{}:{}", grant.capability, grant.scope)
                                };
                                col = col.child(
                                    div()
                                        .text_xs()
                                        .px_2()
                                        .py_1()
                                        .rounded(px(6.0))
                                        .bg(theme.secondary)
                                        .child(format!(
                                            "{} {}",
                                            if grant.granted { "✓" } else { "•" },
                                            label
                                        )),
                                );
                            }
                            col
                        })
                        .child(
                            div()
                                .h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("ext-perm-cancel")
                                        .small()
                                        .ghost()
                                        .label(t(lang, "キャンセル", "Cancel"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.cancel_permission_enable(cx);
                                        })),
                                )
                                .child(
                                    Button::new("ext-perm-confirm")
                                        .small()
                                        .primary()
                                        .label(t(lang, "すべて許可して有効化", "Grant All & Enable"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.confirm_permission_enable(window, cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    pub(super) fn render_extension_uninstall_dialog(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ext_id = self.wasm_ui.pending_uninstall_id.clone()?;
        let lang = self.config.language;
        let theme = cx.theme().clone();
        let delete_data = self.wasm_ui.pending_uninstall_delete_data;

        Some(
            div()
                .id("extension-uninstall-overlay")
                .absolute()
                .inset_0()
                .bg(gpui::hsla(0.0, 0.0, 0.0, 0.5))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.cancel_uninstall_wasm_extension(cx);
                    }),
                )
                .child(
                    div()
                        .v_flex()
                        .w(px(460.0))
                        .p_4()
                        .gap_3()
                        .rounded(px(10.0))
                        .bg(theme.background)
                        .border_1()
                        .border_color(theme.border)
                        .shadow_lg()
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .text_base()
                                .font_weight(gpui::FontWeight::BOLD)
                                .child(match lang {
                                    Language::Ja => format!("{ext_id} をアンインストール"),
                                    Language::En => format!("Uninstall {ext_id}"),
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(t(
                                    lang,
                                    "保存された Extension データを保持するか、完全に削除するかを選択できます。",
                                    "Choose whether to keep or permanently delete stored extension data.",
                                )),
                        )
                        .child(
                            div()
                                .h_flex()
                                .gap_2()
                                .child(
                                    Button::new("ext-uninstall-keep-data")
                                        .xsmall()
                                        .toggled(!delete_data)
                                        .when(!delete_data, |b| b.primary())
                                        .when(delete_data, |b| b.outline())
                                        .label(t(lang, "データを保持する", "Keep Data"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.wasm_ui.pending_uninstall_delete_data = false;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("ext-uninstall-delete-data")
                                        .xsmall()
                                        .toggled(delete_data)
                                        .when(delete_data, |b| b.danger())
                                        .when(!delete_data, |b| b.outline())
                                        .label(t(lang, "データも削除する", "Delete Data Too"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.wasm_ui.pending_uninstall_delete_data = true;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("ext-uninstall-cancel")
                                        .small()
                                        .ghost()
                                        .label(t(lang, "キャンセル", "Cancel"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.cancel_uninstall_wasm_extension(cx);
                                        })),
                                )
                                .child(
                                    Button::new("ext-uninstall-confirm")
                                        .small()
                                        .danger()
                                        .label(t(lang, "アンインストール", "Uninstall"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.confirm_uninstall_wasm_extension(cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}
