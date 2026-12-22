//! `same.generative-ui` — registration of the Official Native Extension. Its UI is
//! the chat inline surface (`chat_inline_host`), so it contributes no views,
//! palette entries, inbox items or background work to the shell.

use super::{
    DisablePrepared, ExtCommandId, ExtComposer, ExtNavTarget, ExtViewId, ExtViewSegment,
    NativeUiExtension, SessionFinish,
};
use crate::app::command_palette::PaletteEntry;
use crate::app::global_inbox::{InboxItem, InboxSession};
use crate::app::*;
use std::any::Any;
use std::collections::hash_map::DefaultHasher;

pub(in crate::app) struct GenerativeUi;

impl NativeUiExtension for GenerativeUi {
    fn extension_id(&self) -> &'static str {
        same_ext_generative_ui::EXTENSION_ID
    }

    fn view_segments(&self) -> Vec<ExtViewSegment> {
        Vec::new()
    }
    fn open_view(&self, _: &mut SameAppView, _: ExtViewId) {}
    fn view_breadcrumbs(&self, _: &SameAppView, _: ExtViewId, _: Language) -> Vec<String> {
        Vec::new()
    }
    fn view_close_label(&self, _: ExtViewId, _: Language) -> &'static str {
        ""
    }
    fn render_view(
        &self,
        _: &SameAppView,
        _: ExtViewId,
        _: &mut Context<SameAppView>,
    ) -> AnyElement {
        div().into_any_element()
    }
    fn close_view(
        &self,
        _: &mut SameAppView,
        _: ExtViewId,
        _: &mut Window,
        _: &mut Context<SameAppView>,
    ) {
    }
    fn view_right_pane_open(&self, _: &SameAppView, _: ExtViewId) -> bool {
        false
    }
    fn toggle_view_right_pane(&self, _: &mut SameAppView, _: ExtViewId) {}
    fn toggle_view_rail(&self, _: &mut SameAppView, _: ExtViewId) {}
    fn on_view_escape(
        &self,
        _: &mut SameAppView,
        _: ExtViewId,
        _: &mut Window,
        _: &mut Context<SameAppView>,
    ) {
    }
    fn on_view_send_prompt(
        &self,
        _: &mut SameAppView,
        _: ExtViewId,
        _: &mut Window,
        _: &mut Context<SameAppView>,
    ) -> bool {
        false
    }
    fn composer_can_send(&self, _: &SameAppView, _: &ExtComposer) -> bool {
        false
    }
    fn submit_composer(
        &self,
        _: &mut SameAppView,
        _: &ExtComposer,
        _: &mut Window,
        _: &mut Context<SameAppView>,
    ) {
    }
    fn palette_entries(&self, _: &SameAppView, _: Language) -> Vec<PaletteEntry> {
        Vec::new()
    }
    fn run_palette_command(
        &self,
        _: &mut SameAppView,
        _: ExtCommandId,
        _: &mut Window,
        _: &mut Context<SameAppView>,
    ) {
    }
    fn inbox_items(
        &self,
        _: &SameAppView,
        _: &HashMap<&str, InboxSession>,
        _: Language,
    ) -> Vec<InboxItem> {
        Vec::new()
    }
    fn hash_inbox_inputs(&self, _: &SameAppView, _: &mut DefaultHasher) {}
    fn inbox_icon(&self, _: &'static str) -> Icon {
        Icon::new(IconName::Frame)
    }
    fn open_inbox_target(
        &self,
        _: &mut SameAppView,
        _: &ExtNavTarget,
        _: &mut Window,
        _: &mut Context<SameAppView>,
    ) -> bool {
        false
    }
    fn on_tool_call_completed(
        &self,
        _: &mut SameAppView,
        _: &str,
        _: &str,
        _: &mut Context<SameAppView>,
    ) -> bool {
        false
    }
    fn on_approval_requested(
        &self,
        _: &mut SameAppView,
        _: &PermissionRequest,
        _: &mut Context<SameAppView>,
    ) -> bool {
        false
    }
    fn on_approval_withdrawn(&self, _: &mut SameAppView, _: &str) {}
    fn on_session_finished(
        &self,
        _: &mut SameAppView,
        _: &str,
        _: SessionFinish,
        _: &mut Context<SameAppView>,
    ) {
    }
    fn on_async_msg(
        &self,
        _: &mut SameAppView,
        _: Box<dyn Any + Send>,
        _: &mut Context<SameAppView>,
    ) {
    }
    fn disable_impact(&self, _: &SameAppView) -> (usize, usize) {
        (0, 0)
    }
    fn prepare_disable(
        &self,
        _: &mut SameAppView,
        _: &mut Context<SameAppView>,
    ) -> Option<DisablePrepared> {
        Some(DisablePrepared {
            note: String::new(),
        })
    }
    fn after_disable(&self, _: &mut SameAppView, _: &mut Window, _: &mut Context<SameAppView>) {}
    fn after_enable(&self, _: &mut SameAppView) {}
}
