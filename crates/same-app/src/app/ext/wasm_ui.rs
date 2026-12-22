//! Host-side Declarative UI renderer and runtime integration for Sandboxed (WASM) Extensions.
//!
//! All WASM calls execute on dedicated background workers via `same_ext_wasm::WasmExtensionManager`;
//! the GPUI thread only renders cached `DeclarativeUiTree` snapshots and dispatches async actions.

use super::super::inline_ui_renderer::{
    render_inline_ui_node, InlineRenderCtx, InlineUiEvent, InlineUiStore,
};
use super::super::{
    status_red, MainView, NoteKind, RightTab, SameAppView, SettingsSection, UiAsyncMsg,
};
use crate::i18n::t;
use gpui::{
    div, px, AnyElement, AppContext as _, Context, Hsla, InteractiveElement as _, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement as _, Styled, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::InputState;
use gpui_component::{ActiveTheme as _, Sizable as _, StyledExt as _};
use same_core::{InstalledExtensionRecord, Language, ThemeMode};
use same_ext_api::{
    CapabilityGrant, DeclarativeUiTree, ExtensionLogEntry, ExtensionManifest,
    ExtensionRuntimeStatus, UiActionResponse, UiNode,
};
use same_ext_wasm::{
    ActiveContextSnapshot, ExtensionPackageManager, InstallSource, UpdateOutcome,
    WasmExtensionManager, WasmHostEvent,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

pub(in crate::app) struct WasmUiState {
    pub manager: WasmExtensionManager,
    pub package_manager: ExtensionPackageManager,
    pub installed: Vec<(InstalledExtensionRecord, ExtensionManifest)>,
    pub cached_trees: HashMap<(String, String, String), DeclarativeUiTree>,
    pub loading_surfaces: HashSet<(String, String, String)>,
    pub surface_errors: HashMap<(String, String, String), String>,
    pub input_states: HashMap<(String, String), gpui::Entity<InputState>>,
    pub pending_input_values: HashMap<(String, String), String>,
    pub toggle_values: HashMap<(String, String), bool>,
    pub select_values: HashMap<(String, String), String>,
    pub inline_store: InlineUiStore,
    pub capabilities_by_ext: HashMap<String, Vec<CapabilityGrant>>,
    pub logs_by_ext: HashMap<String, Vec<ExtensionLogEntry>>,
    pub settings_by_ext: HashMap<String, BTreeMap<String, String>>,
    pub usage_bytes_by_ext: HashMap<String, usize>,
    pub expanded_detail_id: Option<String>,
    pub pending_permission_enable_id: Option<String>,
    pub pending_uninstall_id: Option<String>,
    pub pending_uninstall_delete_data: bool,
    pub install_url_input: gpui::Entity<InputState>,
    pub installing: bool,
}

impl WasmUiState {
    pub(in crate::app) fn new(
        storage: Arc<same_core::Storage>,
        events: same_core::EventBus,
        extensions_root: std::path::PathBuf,
        manager: WasmExtensionManager,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    ) -> Self {
        let _ = events;
        let package_manager =
            ExtensionPackageManager::new(Arc::clone(&storage), extensions_root, manager.clone());
        let install_url_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("https://... or github:owner/repo[@tag]")
        });
        let mut state = Self {
            manager,
            package_manager,
            installed: Vec::new(),
            cached_trees: HashMap::new(),
            loading_surfaces: HashSet::new(),
            surface_errors: HashMap::new(),
            input_states: HashMap::new(),
            pending_input_values: HashMap::new(),
            toggle_values: HashMap::new(),
            select_values: HashMap::new(),
            inline_store: InlineUiStore::default(),
            capabilities_by_ext: HashMap::new(),
            logs_by_ext: HashMap::new(),
            settings_by_ext: HashMap::new(),
            usage_bytes_by_ext: HashMap::new(),
            expanded_detail_id: None,
            pending_permission_enable_id: None,
            pending_uninstall_id: None,
            pending_uninstall_delete_data: false,
            install_url_input,
            installing: false,
        };
        state.reload_metadata(&storage);
        state
    }

    pub(in crate::app) fn reload_metadata(&mut self, storage: &same_core::Storage) {
        let installed = self.manager.list_installed_manifests();
        self.capabilities_by_ext.clear();
        self.settings_by_ext.clear();
        self.usage_bytes_by_ext.clear();
        self.logs_by_ext.clear();
        for (rec, _) in &installed {
            if let Ok(grants) = storage.get_extension_capabilities(&rec.id) {
                self.capabilities_by_ext.insert(rec.id.clone(), grants);
            }
            if let Ok(settings) = storage.get_extension_settings(&rec.id) {
                self.settings_by_ext.insert(rec.id.clone(), settings);
            }
            if let Ok(bytes) = storage.extension_kv_usage_bytes(&rec.id) {
                self.usage_bytes_by_ext.insert(rec.id.clone(), bytes);
            }
            if let Ok(logs) = storage.list_extension_logs(&rec.id, 50) {
                self.logs_by_ext.insert(rec.id.clone(), logs);
            }
        }
        self.installed = installed;
    }

    pub(in crate::app) fn is_active_ui_extension(
        &self,
        ext_id: &str,
        enabled_map: &HashMap<String, bool>,
    ) -> bool {
        let Some((rec, _)) = self.installed.iter().find(|(r, _)| r.id == ext_id) else {
            return false;
        };
        if rec.runtime_status == ExtensionRuntimeStatus::Faulted {
            return false;
        }
        if !enabled_map.get(ext_id).copied().unwrap_or(false) {
            return false;
        }
        self.capabilities_by_ext
            .get(ext_id)
            .is_some_and(|grants| grants.iter().any(|g| g.capability == "ui" && g.granted))
    }
}

impl SameAppView {
    pub(in crate::app) fn sync_wasm_active_context(&self) {
        let lang = match self.config.language {
            Language::Ja => "ja",
            Language::En => "en",
        };
        let theme_mode = match self.config.theme {
            ThemeMode::Dark => "dark",
            ThemeMode::Light => "light",
        };
        self.wasm_ui
            .manager
            .set_active_context(ActiveContextSnapshot {
                project_id: self.selected_project_id.clone(),
                session_id: self.selected_session_id.clone(),
                language: lang.to_string(),
                theme_mode: theme_mode.to_string(),
            });
    }

    pub(in crate::app) fn active_wasm_ui_manifests(&self) -> Vec<&ExtensionManifest> {
        self.wasm_ui
            .installed
            .iter()
            .filter(|(rec, _)| {
                self.wasm_ui
                    .is_active_ui_extension(&rec.id, &self.extensions_ui.enabled)
            })
            .map(|(_, m)| m)
            .collect()
    }

    pub(in crate::app) fn ensure_wasm_input_fields(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pending = std::mem::take(&mut self.wasm_ui.pending_input_values);
        for ((ext_id, state_key), val) in pending {
            let key = (ext_id, state_key);
            let entity = self
                .wasm_ui
                .input_states
                .entry(key)
                .or_insert_with(|| cx.new(|cx| InputState::new(window, cx)));
            if entity.read(cx).value().as_ref() != val.as_str() {
                entity.update(cx, |state, cx| state.set_value(val, window, cx));
            }
        }
    }

    pub(in crate::app) fn ensure_active_wasm_surfaces_requested(&mut self) {
        let mut needed: Vec<(String, &'static str, String)> = Vec::new();
        for manifest in self.active_wasm_ui_manifests() {
            let ext_id = manifest.id.as_str().to_string();
            for sb in &manifest.contributions.sidebar {
                needed.push((ext_id.clone(), "sidebar", sb.id.clone()));
            }
        }
        if let RightTab::Extension {
            extension_id,
            panel_id,
        } = &self.right_tab
        {
            needed.push((extension_id.clone(), "panel", panel_id.clone()));
        }
        if self.right_split {
            if let RightTab::Extension {
                extension_id,
                panel_id,
            } = &self.right_bottom_tab
            {
                needed.push((extension_id.clone(), "panel", panel_id.clone()));
            }
        }
        if let MainView::WasmExtension {
            extension_id,
            view_id,
        } = &self.active_view
        {
            needed.push((extension_id.clone(), "view", view_id.clone()));
        }
        for (ext_id, skind, sid) in needed {
            let key = (ext_id.clone(), skind.to_string(), sid.clone());
            if !self.wasm_ui.cached_trees.contains_key(&key)
                && !self.wasm_ui.loading_surfaces.contains(&key)
                && !self.wasm_ui.surface_errors.contains_key(&key)
            {
                self.request_wasm_surface(&ext_id, skind, &sid);
            }
        }
    }

    pub(in crate::app) fn request_wasm_surface(
        &mut self,
        extension_id: &str,
        surface_kind: &str,
        surface_id: &str,
    ) {
        let key = (
            extension_id.to_string(),
            surface_kind.to_string(),
            surface_id.to_string(),
        );
        if self.wasm_ui.loading_surfaces.contains(&key) {
            return;
        }
        self.wasm_ui.loading_surfaces.insert(key);
        self.sync_wasm_active_context();
        let manager = self.wasm_ui.manager.clone();
        let tx = self.ui_tx.clone();
        let ext_id = extension_id.to_string();
        let skind = surface_kind.to_string();
        let sid = surface_id.to_string();
        let ctx_json = serde_json::json!({
            "project_id": self.selected_project_id,
            "session_id": self.selected_session_id,
            "language": match self.config.language { Language::Ja => "ja", Language::En => "en" },
        })
        .to_string();
        self.rt.spawn_blocking(move || {
            let result = manager
                .render_surface(&ext_id, &skind, &sid, &ctx_json)
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(UiAsyncMsg::WasmSurfaceLoaded {
                extension_id: ext_id,
                surface_kind: skind,
                surface_id: sid,
                result,
            });
        });
    }

    pub(in crate::app) fn apply_wasm_surface_loaded(
        &mut self,
        extension_id: String,
        surface_kind: String,
        surface_id: String,
        result: Result<DeclarativeUiTree, String>,
    ) {
        let key = (extension_id.clone(), surface_kind, surface_id);
        self.wasm_ui.loading_surfaces.remove(&key);
        match result {
            Ok(tree) => {
                self.wasm_ui.surface_errors.remove(&key);
                self.collect_tree_control_defaults(&extension_id, &tree.root);
                self.wasm_ui.cached_trees.insert(key, tree);
            }
            Err(err) => {
                self.wasm_ui.surface_errors.insert(key, err);
            }
        }
    }

    fn collect_tree_control_defaults(&mut self, ext_id: &str, node: &UiNode) {
        self.wasm_ui.inline_store.collect_defaults(ext_id, node);
        self.collect_tree_text_input_defaults(ext_id, node);
    }

    fn collect_tree_text_input_defaults(&mut self, ext_id: &str, node: &UiNode) {
        match node {
            UiNode::VStack { children, .. }
            | UiNode::HStack { children, .. }
            | UiNode::Card { children, .. }
            | UiNode::Scroll { children, .. }
            | UiNode::Grid { children, .. } => {
                for child in children {
                    self.collect_tree_text_input_defaults(ext_id, child);
                }
            }
            UiNode::Accordion { sections } | UiNode::Tabs { tabs: sections } => {
                for sec in sections {
                    for child in &sec.children {
                        self.collect_tree_text_input_defaults(ext_id, child);
                    }
                }
            }
            UiNode::TextInput {
                state_key, value, ..
            } => {
                let k = (ext_id.to_string(), state_key.clone());
                if !self.wasm_ui.input_states.contains_key(&k) {
                    self.wasm_ui
                        .pending_input_values
                        .entry(k)
                        .or_insert_with(|| value.clone());
                }
            }
            UiNode::Toggle {
                state_key, checked, ..
            } => {
                self.wasm_ui
                    .toggle_values
                    .entry((ext_id.to_string(), state_key.clone()))
                    .or_insert(*checked);
            }
            UiNode::Select {
                state_key,
                selected,
                ..
            } => {
                if let Some(sel) = selected {
                    self.wasm_ui
                        .select_values
                        .entry((ext_id.to_string(), state_key.clone()))
                        .or_insert_with(|| sel.clone());
                }
            }
            _ => {}
        }
    }

    pub(in crate::app) fn dispatch_wasm_ui_action(
        &mut self,
        extension_id: &str,
        surface_kind: &str,
        surface_id: &str,
        action_id: &str,
        cx: &mut Context<Self>,
    ) {
        let mut inputs_map = serde_json::Map::new();
        for ((eid, key), entity) in &self.wasm_ui.input_states {
            if eid == extension_id {
                inputs_map.insert(
                    key.clone(),
                    serde_json::Value::String(entity.read(cx).value().to_string()),
                );
            }
        }
        for ((eid, key), val) in &self.wasm_ui.toggle_values {
            if eid == extension_id {
                inputs_map.insert(key.clone(), serde_json::Value::Bool(*val));
            }
        }
        for ((eid, key), val) in &self.wasm_ui.select_values {
            if eid == extension_id {
                inputs_map.insert(key.clone(), serde_json::Value::String(val.clone()));
            }
        }
        self.wasm_ui
            .inline_store
            .export_scope_values(extension_id, &mut inputs_map);
        let payload_json = serde_json::Value::Object(inputs_map).to_string();
        let manager = self.wasm_ui.manager.clone();
        let tx = self.ui_tx.clone();
        let ext_id = extension_id.to_string();
        let skind = surface_kind.to_string();
        let sid = surface_id.to_string();
        let aid = action_id.to_string();
        self.rt.spawn_blocking(move || {
            let result = manager
                .invoke_ui_action(&ext_id, &skind, &sid, &aid, &payload_json)
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(UiAsyncMsg::WasmActionCompleted {
                extension_id: ext_id,
                surface_kind: skind,
                surface_id: sid,
                result,
            });
        });
    }

    pub(in crate::app) fn apply_wasm_action_completed(
        &mut self,
        extension_id: String,
        surface_kind: String,
        surface_id: String,
        result: Result<UiActionResponse, String>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(resp) => {
                if let Some(tree) = resp.tree {
                    self.collect_tree_control_defaults(&extension_id, &tree.root);
                    self.wasm_ui.cached_trees.insert(
                        (
                            extension_id.clone(),
                            surface_kind.clone(),
                            surface_id.clone(),
                        ),
                        tree,
                    );
                } else {
                    self.request_wasm_surface(&extension_id, &surface_kind, &surface_id);
                }
                if let Some(msg) = resp.notify {
                    self.note(NoteKind::Info, msg);
                }
                if let Some(view_id) = resp.open_view {
                    self.open_wasm_view(&extension_id, &view_id);
                }
                if resp.close_view {
                    self.active_view = MainView::Chat;
                }
            }
            Err(err) => {
                self.note(NoteKind::Error, err);
            }
        }
        cx.notify();
    }

    pub(in crate::app) fn handle_wasm_host_event(
        &mut self,
        ev: WasmHostEvent,
        cx: &mut Context<Self>,
    ) {
        match ev {
            WasmHostEvent::Notify {
                level, title, body, ..
            } => {
                let kind = match level.as_str() {
                    "success" => NoteKind::Success,
                    "warning" => NoteKind::Warning,
                    "error" => NoteKind::Error,
                    _ => NoteKind::Info,
                };
                let msg = if body.is_empty() {
                    title
                } else {
                    format!("{title}: {body}")
                };
                self.note(kind, msg);
            }
            WasmHostEvent::OpenView {
                extension_id,
                view_id,
            } => {
                self.open_wasm_view(&extension_id, &view_id);
            }
            WasmHostEvent::OpenSettings { .. } => {
                self.open_settings(SettingsSection::Extensions);
            }
            WasmHostEvent::UiDirty { extension_id } => {
                self.wasm_ui.reload_metadata(&self.storage);
                let keys: Vec<(String, String, String)> = self
                    .wasm_ui
                    .cached_trees
                    .keys()
                    .filter(|(eid, _, _)| eid == &extension_id)
                    .cloned()
                    .collect();
                for (_, skind, sid) in keys {
                    self.request_wasm_surface(&extension_id, &skind, &sid);
                }
            }
            WasmHostEvent::InboxChanged => {
                self.wasm_ui.reload_metadata(&self.storage);
            }
            WasmHostEvent::Faulted {
                extension_id,
                reason,
            } => {
                self.wasm_ui.reload_metadata(&self.storage);
                self.fallback_if_wasm_disabled_or_faulted(&extension_id);
                self.note(
                    NoteKind::Error,
                    format!("Extension {extension_id} faulted: {reason}"),
                );
            }
        }
        cx.notify();
    }

    pub(in crate::app) fn fallback_if_wasm_disabled_or_faulted(&mut self, extension_id: &str) {
        self.chat_inline.release();
        self.feed.remeasure();
        if let MainView::WasmExtension {
            extension_id: ref active_ext,
            ..
        } = self.active_view
        {
            if active_ext == extension_id {
                self.active_view = MainView::Chat;
            }
        }
        if let RightTab::Extension {
            extension_id: ref active_ext,
            ..
        } = self.right_tab
        {
            if active_ext == extension_id {
                self.right_tab = RightTab::Files;
            }
        }
        if let RightTab::Extension {
            extension_id: ref active_ext,
            ..
        } = self.right_bottom_tab
        {
            if active_ext == extension_id {
                self.right_bottom_tab = RightTab::Tools;
            }
        }
        self.wasm_ui
            .cached_trees
            .retain(|(eid, _, _), _| eid != extension_id);
    }

    pub(in crate::app) fn open_wasm_view(&mut self, extension_id: &str, view_id: &str) {
        if !self
            .wasm_ui
            .is_active_ui_extension(extension_id, &self.extensions_ui.enabled)
        {
            return;
        }
        self.active_view = MainView::WasmExtension {
            extension_id: extension_id.to_string(),
            view_id: view_id.to_string(),
        };
        self.request_wasm_surface(extension_id, "view", view_id);
    }

    pub(in crate::app) fn render_wasm_main_view(
        &self,
        extension_id: &str,
        view_id: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let manifest = self
            .wasm_ui
            .installed
            .iter()
            .find(|(r, _)| r.id == extension_id)
            .map(|(_, m)| m);
        let title = manifest
            .map(|m| match lang {
                Language::Ja => m.name.ja.clone(),
                Language::En => m.name.en.clone(),
            })
            .unwrap_or_else(|| extension_id.to_string());
        let eid = extension_id.to_string();
        let vid = view_id.to_string();

        div()
            .v_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(theme.background)
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(extension_id.to_string()),
                            ),
                    )
                    .child(
                        Button::new("wasm-view-refresh")
                            .xsmall()
                            .ghost()
                            .label(t(lang, "更新", "Refresh"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.request_wasm_surface(&eid, "view", &vid);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("wasm-main-view-scroll")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_4()
                    .child(self.render_wasm_surface_body(extension_id, "view", view_id, cx)),
            )
            .into_any_element()
    }

    pub(in crate::app) fn render_wasm_surface_body(
        &self,
        extension_id: &str,
        surface_kind: &str,
        surface_id: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let lang = self.config.language;
        let key = (
            extension_id.to_string(),
            surface_kind.to_string(),
            surface_id.to_string(),
        );
        if let Some(err) = self.wasm_ui.surface_errors.get(&key) {
            let eid = extension_id.to_string();
            let sk = surface_kind.to_string();
            let sid = surface_id.to_string();
            return div()
                .v_flex()
                .gap_2()
                .p_3()
                .rounded(px(8.0))
                .border_1()
                .border_color(Hsla::from(status_red()).opacity(0.4))
                .bg(Hsla::from(status_red()).opacity(0.08))
                .child(div().text_xs().text_color(status_red()).child(err.clone()))
                .child(
                    Button::new(SharedString::from(format!(
                        "wasm-retry-{extension_id}-{surface_kind}-{surface_id}"
                    )))
                    .xsmall()
                    .outline()
                    .label(t(lang, "再試行", "Retry"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.request_wasm_surface(&eid, &sk, &sid);
                        cx.notify();
                    })),
                )
                .into_any_element();
        }
        if let Some(tree) = self.wasm_ui.cached_trees.get(&key) {
            return self.render_ui_node(extension_id, surface_kind, surface_id, &tree.root, 0, cx);
        }
        let eid = extension_id.to_string();
        let sk = surface_kind.to_string();
        let sid = surface_id.to_string();
        div()
            .h_flex()
            .items_center()
            .justify_between()
            .gap_2()
            .p_3()
            .rounded(px(6.0))
            .bg(theme.muted.opacity(0.4))
            .child(div().text_xs().text_color(theme.muted_foreground).child(
                if self.wasm_ui.loading_surfaces.contains(&key) {
                    t(lang, "読み込み中…", "Loading…")
                } else {
                    t(lang, "表示を読み込む", "Load extension surface")
                },
            ))
            .child(
                Button::new(SharedString::from(format!(
                    "wasm-load-{extension_id}-{surface_kind}-{surface_id}"
                )))
                .xsmall()
                .ghost()
                .label(t(lang, "読み込む", "Load"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.request_wasm_surface(&eid, &sk, &sid);
                    cx.notify();
                })),
            )
            .into_any_element()
    }

    fn handle_wasm_inline_ui_event(
        &mut self,
        ext_id: &str,
        surface_kind: &str,
        surface_id: &str,
        ev: InlineUiEvent,
        cx: &mut Context<Self>,
    ) {
        match ev {
            InlineUiEvent::Action { action_id } => {
                self.dispatch_wasm_ui_action(ext_id, surface_kind, surface_id, &action_id, cx);
            }
            InlineUiEvent::SetNumber {
                state_key,
                value,
                action_id,
            } => {
                self.wasm_ui
                    .inline_store
                    .numbers
                    .insert((ext_id.to_string(), state_key), value);
                if let Some(aid) = action_id {
                    self.dispatch_wasm_ui_action(ext_id, surface_kind, surface_id, &aid, cx);
                }
                cx.notify();
            }
            InlineUiEvent::SetBool {
                state_key,
                value,
                action_id,
            } => {
                self.wasm_ui
                    .toggle_values
                    .insert((ext_id.to_string(), state_key.clone()), value);
                self.wasm_ui
                    .inline_store
                    .booleans
                    .insert((ext_id.to_string(), state_key), value);
                if let Some(aid) = action_id {
                    self.dispatch_wasm_ui_action(ext_id, surface_kind, surface_id, &aid, cx);
                }
                cx.notify();
            }
            InlineUiEvent::SetChoice {
                state_key,
                value,
                action_id,
            } => {
                self.wasm_ui
                    .select_values
                    .insert((ext_id.to_string(), state_key.clone()), value.clone());
                self.wasm_ui
                    .inline_store
                    .choices
                    .insert((ext_id.to_string(), state_key), value);
                if let Some(aid) = action_id {
                    self.dispatch_wasm_ui_action(ext_id, surface_kind, surface_id, &aid, cx);
                }
                cx.notify();
            }
            InlineUiEvent::ToggleMultiChoice {
                state_key,
                value,
                action_id,
            } => {
                self.wasm_ui
                    .inline_store
                    .toggle_checklist_item(ext_id, &state_key, &value);
                if let Some(aid) = action_id {
                    self.dispatch_wasm_ui_action(ext_id, surface_kind, surface_id, &aid, cx);
                }
                cx.notify();
            }
            InlineUiEvent::SelectTab { node_key, index } => {
                self.wasm_ui
                    .inline_store
                    .active_tabs
                    .insert(node_key, index);
                cx.notify();
            }
            InlineUiEvent::ToggleAccordion { node_key, index } => {
                self.wasm_ui
                    .inline_store
                    .toggle_accordion_section(&node_key, index);
                cx.notify();
            }
            InlineUiEvent::SetChartKind { node_key, kind } => {
                self.wasm_ui.inline_store.chart_kinds.insert(node_key, kind);
                cx.notify();
            }
            InlineUiEvent::ToggleChartSeries {
                node_key,
                series_idx,
            } => {
                self.wasm_ui
                    .inline_store
                    .toggle_chart_series(&node_key, series_idx);
                cx.notify();
            }
            InlineUiEvent::SelectDiagramNode { node_key, node_id } => {
                match node_id {
                    Some(id) => {
                        self.wasm_ui
                            .inline_store
                            .active_diagram_nodes
                            .insert(node_key, id);
                    }
                    None => {
                        self.wasm_ui
                            .inline_store
                            .active_diagram_nodes
                            .remove(&node_key);
                    }
                }
                cx.notify();
            }
        }
    }

    fn render_ui_node(
        &self,
        ext_id: &str,
        surface_kind: &str,
        surface_id: &str,
        node: &UiNode,
        idx: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let surface_key = format!("wasm-{ext_id}-{surface_kind}-{surface_id}");
        let available_width = match surface_kind {
            "sidebar" => 240.0,
            "panel" => 340.0,
            _ => (self.viewport_width - 320.0).max(360.0),
        };
        let render_ctx = InlineRenderCtx {
            scope_id: ext_id,
            surface_key: &surface_key,
            available_width,
            lang: self.config.language,
            theme: &theme,
            store: &self.wasm_ui.inline_store,
            text_inputs: &self.wasm_ui.input_states,
        };
        let view = cx.entity();
        let eid = ext_id.to_string();
        let sk = surface_kind.to_string();
        let sid = surface_id.to_string();
        render_inline_ui_node(&render_ctx, node, idx, move |ev, _window, cx| {
            view.update(cx, |this, cx| {
                this.handle_wasm_inline_ui_event(&eid, &sk, &sid, ev, cx);
            });
        })
    }

    pub(in crate::app) fn install_wasm_extension_async(&mut self, source: InstallSource) {
        if self.wasm_ui.installing {
            return;
        }
        self.wasm_ui.installing = true;
        let pkg = self.wasm_ui.package_manager.clone();
        let tx = self.ui_tx.clone();
        self.rt.spawn_blocking(move || {
            let result = pkg
                .install(source)
                .map(|res| {
                    (
                        res.record.id,
                        res.manifest.version,
                        res.requested_capabilities,
                    )
                })
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(UiAsyncMsg::WasmInstallCompleted { result });
        });
    }

    pub(in crate::app) fn update_wasm_extension_async(
        &mut self,
        extension_id: String,
        source: InstallSource,
    ) {
        let pkg = self.wasm_ui.package_manager.clone();
        let tx = self.ui_tx.clone();
        self.rt.spawn_blocking(move || {
            let result = pkg
                .update(&extension_id, source)
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(UiAsyncMsg::WasmUpdateCompleted {
                extension_id,
                result,
            });
        });
    }

    pub(in crate::app) fn apply_wasm_install_completed(
        &mut self,
        result: Result<(String, String, usize), String>,
    ) {
        self.wasm_ui.installing = false;
        let lang = self.config.language;
        match result {
            Ok((id, version, cap_count)) => {
                self.refresh_extensions_state();
                self.wasm_ui.expanded_detail_id = Some(id.clone());
                if cap_count > 0 {
                    self.wasm_ui.pending_permission_enable_id = Some(id.clone());
                }
                self.note(
                    NoteKind::Success,
                    match lang {
                        Language::Ja => format!(
                            "拡張機能 {id} (v{version}) をインストールしました（権限を確認して有効化できます）"
                        ),
                        Language::En => format!(
                            "Installed {id} (v{version}). Review permissions and enable it when ready."
                        ),
                    },
                );
            }
            Err(err) => {
                self.note(NoteKind::Error, err);
            }
        }
    }

    pub(in crate::app) fn apply_wasm_update_completed(
        &mut self,
        extension_id: String,
        result: Result<UpdateOutcome, String>,
    ) {
        let lang = self.config.language;
        self.refresh_extensions_state();
        match result {
            Ok(outcome) => {
                if outcome.requires_permission_review {
                    self.wasm_ui.pending_permission_enable_id = Some(extension_id.clone());
                }
                self.note(
                    NoteKind::Success,
                    match lang {
                        Language::Ja => format!(
                            "{extension_id} を v{} → v{} に更新しました",
                            outcome.previous_version, outcome.new_version
                        ),
                        Language::En => format!(
                            "Updated {extension_id} from v{} to v{}",
                            outcome.previous_version, outcome.new_version
                        ),
                    },
                );
            }
            Err(err) => {
                self.note(NoteKind::Error, err);
            }
        }
    }
}
