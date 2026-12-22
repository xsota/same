//! Registration table for Official Native Extensions on the same-app side (DESIGN §8.2-G).
//!
//! The shell's closed enums carry no extension-specific variant, only opaque carriers:
//!
//! * `MainView::Extension(ExtViewId)`
//! * `PaletteCommand::Extension(ExtCommandId)`
//! * `InboxKind::Extension(ExtInboxKind)` / `InboxTarget::Extension(ExtNavTarget)`
//!
//! Palette and inbox entries, the title-bar view switch, extension views (render / close /
//! Esc / rail / right pane), `handle_same_event` hooks, background-task results and the
//! enable / disable lifecycle go through [`NativeUiExtension`], registered in
//! [`NATIVE_UI_EXTENSIONS`]. Some shell surfaces still call `ext::quest` directly (sidebar
//! Quest rows, Quest UI state fields on `SameAppView`); those move with the GPUI crate split
//! in the next Phase.
//!
//! **Gating.** The shell checks the extension's enabled state *before* every call (see
//! [`SameAppView::enabled_ui_extensions`]). The only ungated entry points are cleanup and
//! lifecycle hooks whose doc says so (`on_approval_withdrawn`, `on_async_msg`, the
//! enable / disable hooks), because they must run exactly when the extension is off.
//!
//! **Human in Control.** Palette and inbox entries only carry `ExtCommandId` /
//! `ExtNavTarget`, which the owning extension decodes into navigation or run-control
//! (start / pause / resume) actions. No carrier can express approving or rejecting a gate:
//! the extension opens its own review surface and the user approves there.

use super::command_palette::PaletteEntry;
use super::*;
use std::any::Any;
use std::collections::hash_map::DefaultHasher;

pub(in crate::app) mod generative_ui;
pub(in crate::app) mod quest;
pub(in crate::app) mod wasm_ui;

/// A main view contributed by an extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::app) struct ExtViewId {
    pub extension_id: &'static str,
    pub view: &'static str,
}

/// A command-palette command of an extension. `code` is decoded by the owning extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) struct ExtCommandId {
    pub extension_id: &'static str,
    pub code: u16,
}

/// The kind of an extension inbox item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) struct ExtInboxKind {
    pub extension_id: &'static str,
    /// Extension-local key; also selects the icon via [`NativeUiExtension::inbox_icon`].
    pub key: &'static str,
    pub label_ja: &'static str,
    pub label_en: &'static str,
    /// Counted in the title bar bell (items that block someone until the user acts).
    pub actionable: bool,
}

/// Where activating an extension inbox item navigates. Never an approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) struct ExtNavTarget {
    pub extension_id: &'static str,
    /// Extension-defined route constant.
    pub route: &'static str,
    /// Route arguments (ids), decoded by the owning extension.
    pub args: Vec<String>,
    pub action_ja: &'static str,
    pub action_en: &'static str,
}

/// An extension's background-task result, delivered through `UiAsyncMsg::Extension`.
pub(in crate::app) struct ExtAsyncMsg {
    pub extension_id: &'static str,
    pub payload: Box<dyn Any + Send>,
}

/// A side composer owned by an extension (`ComposerTarget::Extension`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) struct ExtComposer {
    pub extension_id: &'static str,
    /// Keeps element ids unique per surface.
    pub id_prefix: &'static str,
    /// Extension-defined target (e.g. the Quest id of the Board's Leader chat).
    pub target_id: String,
}

/// A title-bar segment that opens an extension view.
pub(in crate::app) struct ExtViewSegment {
    pub view: ExtViewId,
    pub icon: IconName,
    pub label_ja: &'static str,
    pub label_en: &'static str,
    pub tooltip_ja: &'static str,
    pub tooltip_en: &'static str,
}

/// How a session's turn ended (for [`NativeUiExtension::on_session_finished`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) enum SessionFinish {
    Succeeded,
    Cancelled,
    Failed { error: String },
}

/// Result of [`NativeUiExtension::prepare_disable`].
pub(in crate::app) struct DisablePrepared {
    /// Shown after the extension was disabled.
    pub note: String,
}

/// Extension-provided copy for the Settings → Extensions disable confirmation dialog.
pub(in crate::app) struct ExtensionDisableDialogCopy {
    pub active_warning: Option<String>,
    pub bullets: Vec<String>,
    pub confirm_label: Option<String>,
}

/// Prompt and MCP contributions produced by enabled Native Extensions for a turn.
#[derive(Default)]
pub(in crate::app) struct PromptExtensionResult {
    pub user_prompt_prefix: Option<String>,
    pub session_prefix: Option<String>,
    pub resume_snapshot_prefix: Option<String>,
    pub mcp_extension: Option<same_mcp::ExtensionMcpContext>,
    pub force_native_mcp: bool,
}

/// The same-app side of an Official Native Extension. Every method takes the app view
/// explicitly; implementations are stateless unit structs.
pub(in crate::app) trait NativeUiExtension: Sync {
    fn extension_id(&self) -> &'static str;

    // ---- Main views (`MainView::Extension`) ------------------------------------------

    /// Title-bar segments (after "Chat").
    fn view_segments(&self) -> Vec<ExtViewSegment>;
    /// Opens `view` (from its title-bar segment).
    fn open_view(&self, app: &mut SameAppView, view: ExtViewId);
    /// Title-bar breadcrumbs while `view` is shown.
    fn view_breadcrumbs(&self, app: &SameAppView, view: ExtViewId, lang: Language) -> Vec<String>;
    /// Tooltip of the title-bar close button.
    fn view_close_label(&self, view: ExtViewId, lang: Language) -> &'static str;
    fn render_view(
        &self,
        app: &SameAppView,
        view: ExtViewId,
        cx: &mut Context<SameAppView>,
    ) -> AnyElement;
    /// Leaves `view` (back to Chat).
    fn close_view(
        &self,
        app: &mut SameAppView,
        view: ExtViewId,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    );
    fn view_right_pane_open(&self, app: &SameAppView, view: ExtViewId) -> bool;
    fn toggle_view_right_pane(&self, app: &mut SameAppView, view: ExtViewId);
    fn toggle_view_rail(&self, app: &mut SameAppView, view: ExtViewId);
    /// Esc on `view` (after the shell's global overlays were handled).
    fn on_view_escape(
        &self,
        app: &mut SameAppView,
        view: ExtViewId,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    );
    /// `SendPrompt` (Mod+Enter) on `view`. Returns `true` when handled.
    fn on_view_send_prompt(
        &self,
        app: &mut SameAppView,
        view: ExtViewId,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    ) -> bool;

    /// Whether the side composer `composer` has something to send.
    fn composer_can_send(&self, app: &SameAppView, composer: &ExtComposer) -> bool;
    /// Sends the side composer `composer`.
    fn submit_composer(
        &self,
        app: &mut SameAppView,
        composer: &ExtComposer,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    );

    // ---- Command palette / inbox ------------------------------------------------------

    /// Palette entries, inserted after "Open inbox" and before the shell's commands.
    fn palette_entries(&self, app: &SameAppView, lang: Language) -> Vec<PaletteEntry>;
    fn run_palette_command(
        &self,
        app: &mut SameAppView,
        command: ExtCommandId,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    );
    fn inbox_items(
        &self,
        app: &SameAppView,
        sessions: &HashMap<&str, global_inbox::InboxSession>,
        lang: Language,
    ) -> Vec<global_inbox::InboxItem>;
    /// Feeds everything [`Self::inbox_items`] reads from `app` — besides the shell
    /// sessions and language, which the shell hashes itself — into `state`. The shell
    /// rebuilds the inbox only when this fingerprint changes, so an input left out here
    /// leaves the inbox stale.
    fn hash_inbox_inputs(&self, app: &SameAppView, state: &mut DefaultHasher);
    fn inbox_icon(&self, key: &'static str) -> Icon;
    /// Navigates to `target`. Returns `true` when the shell should focus its root.
    fn open_inbox_target(
        &self,
        app: &mut SameAppView,
        target: &ExtNavTarget,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    ) -> bool;

    // ---- `handle_same_event` hooks ----------------------------------------------------

    /// A tool call of `session_id` newly reached `Completed`. Returns `true` if UI state changed.
    fn on_tool_call_completed(
        &self,
        app: &mut SameAppView,
        session_id: &str,
        title: &str,
        cx: &mut Context<SameAppView>,
    ) -> bool;
    /// Returns `true` when the extension took ownership of the request (the shell then
    /// does not queue it for the user).
    fn on_approval_requested(
        &self,
        app: &mut SameAppView,
        request: &PermissionRequest,
        cx: &mut Context<SameAppView>,
    ) -> bool;
    /// **Ungated**: drops in-memory state about a withdrawn request.
    fn on_approval_withdrawn(&self, app: &mut SameAppView, request_id: &str);
    fn on_session_finished(
        &self,
        app: &mut SameAppView,
        session_id: &str,
        finish: SessionFinish,
        cx: &mut Context<SameAppView>,
    );
    /// **Ungated**: a background task of this extension finished. The extension applies its
    /// own Fail-Closed handling when it is disabled.
    fn on_async_msg(
        &self,
        app: &mut SameAppView,
        payload: Box<dyn Any + Send>,
        cx: &mut Context<SameAppView>,
    );

    // ---- Enable / disable lifecycle (ungated by definition) ---------------------------

    /// `(active runs, active tasks)` shown in the disable confirmation dialog.
    fn disable_impact(&self, app: &SameAppView) -> (usize, usize);
    /// Stops the extension's work before `enabled = false` is persisted. `None` aborts the
    /// disable (the extension already told the user why).
    fn prepare_disable(
        &self,
        app: &mut SameAppView,
        cx: &mut Context<SameAppView>,
    ) -> Option<DisablePrepared>;
    /// UI fallback after `enabled = false` was persisted.
    fn after_disable(
        &self,
        app: &mut SameAppView,
        window: &mut Window,
        cx: &mut Context<SameAppView>,
    );
    /// Restores caches after `enabled = true` was persisted.
    fn after_enable(&self, app: &mut SameAppView);

    // ---- Shell integration hooks (with safe defaults) ---------------------------------

    /// Copy shown in the Settings → Extensions disable confirmation dialog.
    fn disable_dialog_copy(
        &self,
        lang: Language,
        _active_runs: usize,
        _active_tasks: usize,
    ) -> ExtensionDisableDialogCopy {
        ExtensionDisableDialogCopy {
            active_warning: None,
            bullets: vec![
                t(
                    lang,
                    "• 拡張機能の保存データは削除されません。",
                    "• Saved extension data will NOT be deleted.",
                )
                .to_string(),
                t(
                    lang,
                    "• 無効化中は UI・イベント購読・MCP ツールが停止されます。",
                    "• While disabled, its UI, event subscriptions, and MCP tools are stopped.",
                )
                .to_string(),
                t(
                    lang,
                    "• いつでも「設定 → 拡張機能」から再有効化できます。",
                    "• You can re-enable it anytime from Settings → Extensions.",
                )
                .to_string(),
            ],
            confirm_label: None,
        }
    }

    fn on_startup(&self, _app: &mut SameAppView) {}
    fn on_language_changed(
        &self,
        _app: &mut SameAppView,
        _window: &mut Window,
        _cx: &mut Context<SameAppView>,
    ) {
    }
    fn on_render_viewport(&self, _app: &mut SameAppView) {}
    fn on_project_deleted(&self, _app: &mut SameAppView, _project_id: &str) {}
    fn on_project_selected(&self, _app: &mut SameAppView) {}
    fn on_retention_changed(&self, _app: &mut SameAppView) {}
    fn sidebar_sections(
        &self,
        _app: &SameAppView,
        _collapsed: bool,
        _cx: &mut Context<SameAppView>,
    ) -> Vec<AnyElement> {
        Vec::new()
    }
    fn session_visible(&self, _app: &SameAppView, _session: &Session) -> bool {
        true
    }
    fn new_session_group_id(&self, _app: &SameAppView) -> Option<String> {
        None
    }
    fn can_delete_session(&self, _app: &SameAppView, _session_id: &str) -> Result<(), String> {
        Ok(())
    }
    fn can_promote_session(&self, _app: &SameAppView, _session: &Session) -> bool {
        false
    }
    fn promote_session_action_label(
        &self,
        _lang: Language,
    ) -> Option<(&'static str, &'static str)> {
        None
    }
    fn on_promote_session(
        &self,
        _app: &mut SameAppView,
        _window: &mut Window,
        _cx: &mut Context<SameAppView>,
    ) {
    }
    fn chat_top_banner(
        &self,
        _app: &SameAppView,
        _session: &Session,
        _running: bool,
        _cx: &mut Context<SameAppView>,
    ) -> Option<AnyElement> {
        None
    }
    /// **Ungated**: notice banner shown when this extension is disabled on a session linked to it.
    fn disabled_session_banner(
        &self,
        _app: &SameAppView,
        _session: &Session,
        _cx: &mut Context<SameAppView>,
    ) -> Option<AnyElement> {
        None
    }
    fn render_overlays(
        &self,
        _app: &SameAppView,
        _cx: &mut Context<SameAppView>,
    ) -> Vec<AnyElement> {
        Vec::new()
    }
    fn has_blocking_overlay(&self, _app: &SameAppView) -> bool {
        false
    }
    fn dismiss_overlay(&self, _app: &mut SameAppView) -> bool {
        false
    }
    fn dismiss_inline_editors(&self, _app: &mut SameAppView) -> bool {
        false
    }
    fn find_session_in_view(&self, _app: &SameAppView, _session_id: &str) -> Option<Session> {
        None
    }
    fn open_session_from_view(
        &self,
        _app: &mut SameAppView,
        _view: ExtViewId,
        _session: &Session,
        _window: &mut Window,
        _cx: &mut Context<SameAppView>,
    ) -> bool {
        false
    }
    fn on_permission_answered(
        &self,
        _app: &mut SameAppView,
        _request_id: &str,
        _request: Option<&PermissionRequest>,
        _option_id: Option<&str>,
    ) {
    }
    fn restore_archived_group(
        &self,
        _storage: &Storage,
        _group_id: &str,
        _now: DateTime<Utc>,
    ) -> anyhow::Result<bool> {
        Ok(false)
    }
    fn delete_archived_group(&self, _storage: &Storage, _group_id: &str) -> anyhow::Result<bool> {
        Ok(false)
    }
    fn archived_group_label(&self, _lang: Language) -> Option<&'static str> {
        None
    }
    fn retention_archive_groups_enabled(&self, _storage: &Storage) -> bool {
        false
    }
}

pub(in crate::app) fn compose_prompt_extensions(
    storage: &Storage,
    session: &Session,
    project: &Project,
    had_prior_messages: bool,
    has_external_session: bool,
    consume_fresh: bool,
) -> PromptExtensionResult {
    let mut result = quest::compose_quest_prompt_extension(
        storage,
        session,
        project,
        had_prior_messages,
        has_external_session,
        consume_fresh,
    );
    // `None` while disabled, so neither the hint nor the MCP tool is offered.
    if let Some(guidance) = same_ext_generative_ui::mcp::prompt_guidance(storage) {
        let rest = result.session_prefix.unwrap_or_default();
        result.session_prefix = Some(format!("{guidance}\n\n{rest}"));
        result.force_native_mcp = true;
    }
    result
}

/// Every statically linked Official Native Extension with a GUI part.
pub(in crate::app) static NATIVE_UI_EXTENSIONS: &[&dyn NativeUiExtension] =
    &[&quest::QuestUi, &generative_ui::GenerativeUi];

/// The registered extension `extension_id`, enabled or not.
pub(in crate::app) fn registered(extension_id: &str) -> Option<&'static dyn NativeUiExtension> {
    NATIVE_UI_EXTENSIONS
        .iter()
        .copied()
        .find(|e| e.extension_id() == extension_id)
}

/// Registered extensions for which `is_enabled` holds, in registration order.
pub(in crate::app) fn filter_enabled(
    is_enabled: impl Fn(&str) -> bool,
) -> Vec<&'static dyn NativeUiExtension> {
    NATIVE_UI_EXTENSIONS
        .iter()
        .copied()
        .filter(|e| is_enabled(e.extension_id()))
        .collect()
}

impl SameAppView {
    /// Cached enabled flag of `extension_id` for UI gating (refreshed from SQLite on
    /// `ExtensionStateChanged`). Unknown or unreadable state counts as enabled here, as in
    /// Phase 1; dispatch paths use [`Self::extension_enabled_from_storage`] instead.
    pub(in crate::app) fn is_extension_enabled_cached(&self, extension_id: &str) -> bool {
        self.extensions_ui
            .enabled
            .get(extension_id)
            .copied()
            .unwrap_or(true)
    }

    /// Authoritative SQLite check for prompt / MCP dispatch. Fail-Closed: a storage error
    /// counts as disabled.
    pub(in crate::app) fn extension_enabled_from_storage(&self, extension_id: &str) -> bool {
        self.storage
            .is_extension_enabled(extension_id)
            .unwrap_or(false)
    }

    /// Enabled UI extensions (the shell's gate before every hook call).
    pub(in crate::app) fn enabled_ui_extensions(&self) -> Vec<&'static dyn NativeUiExtension> {
        filter_enabled(|id| self.is_extension_enabled_cached(id))
    }

    /// The enabled extension owning `extension_id`.
    pub(in crate::app) fn enabled_ui_extension(
        &self,
        extension_id: &str,
    ) -> Option<&'static dyn NativeUiExtension> {
        registered(extension_id).filter(|_| self.is_extension_enabled_cached(extension_id))
    }

    /// The extension view currently shown, if it belongs to an enabled extension.
    pub(in crate::app) fn active_extension_view(
        &self,
    ) -> Option<(&'static dyn NativeUiExtension, ExtViewId)> {
        match &self.active_view {
            MainView::Extension(view) => self
                .enabled_ui_extension(view.extension_id)
                .map(|ext| (ext, *view)),
            _ => None,
        }
    }

    /// Leaves the current extension view or Settings for Chat.
    pub(in crate::app) fn close_main_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_view.clone() {
            MainView::Extension(view) => match registered(view.extension_id) {
                Some(ext) => ext.close_view(self, view, window, cx),
                None => self.active_view = MainView::Chat,
            },
            MainView::WasmExtension { .. } => {
                self.active_view = MainView::Chat;
                window.focus(&self.focus_handle, cx);
            }
            MainView::Settings => self.close_settings(window, cx),
            MainView::Chat => {}
        }
    }

    /// `ToolCallUpdated` hook: a tool call newly reached `Completed`.
    pub(in crate::app) fn dispatch_tool_call_completed(
        &mut self,
        session_id: &str,
        title: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut changed = false;
        for ext in self.enabled_ui_extensions() {
            changed |= ext.on_tool_call_completed(self, session_id, title, cx);
        }
        changed
    }

    /// `ApprovalRequested` hook. `true` when an extension took ownership of the request.
    pub(in crate::app) fn dispatch_approval_requested(
        &mut self,
        request: &PermissionRequest,
        cx: &mut Context<Self>,
    ) -> bool {
        self.enabled_ui_extensions()
            .into_iter()
            .any(|ext| ext.on_approval_requested(self, request, cx))
    }

    /// `SessionCompleted` / `SessionCancelled` / `SessionFailed` hook.
    pub(in crate::app) fn dispatch_session_finished(
        &mut self,
        session_id: &str,
        finish: SessionFinish,
        cx: &mut Context<Self>,
    ) {
        for ext in self.enabled_ui_extensions() {
            ext.on_session_finished(self, session_id, finish.clone(), cx);
        }
    }

    /// Dispatches a background-task result to its owner (ungated, see the trait doc).
    pub(in crate::app) fn dispatch_extension_async_msg(
        &mut self,
        msg: ExtAsyncMsg,
        cx: &mut Context<Self>,
    ) {
        if let Some(ext) = registered(msg.extension_id) {
            ext.on_async_msg(self, msg.payload, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_extension_ids_are_unique() {
        let mut ids: Vec<&str> = NATIVE_UI_EXTENSIONS
            .iter()
            .map(|e| e.extension_id())
            .collect();
        let n = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), n);
    }

    #[test]
    fn disabled_extensions_are_filtered_out_of_every_hook_call() {
        assert!(filter_enabled(|_| false).is_empty());
        assert_eq!(filter_enabled(|_| true).len(), NATIVE_UI_EXTENSIONS.len());
        for ext in NATIVE_UI_EXTENSIONS {
            let id = ext.extension_id();
            let only_others = filter_enabled(|other| other != id);
            assert!(only_others.iter().all(|e| e.extension_id() != id));
        }
    }
}
