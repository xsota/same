//! Rust Guest SDK for building Sandboxed SAME Extensions (`same:extension@1.0.0`).
//!
//! Community and third-party developers implement [`ExtensionGuest`] and export it with
//! [`export_extension!`], compiling cleanly to `wasm32-unknown-unknown` without WASI imports.

pub use same_ext_api::chat_inline::*;
pub use same_ext_api::ui::{
    UiCanvasPrimitive, UiChartKind, UiChoiceControl, UiDiagramEdge, UiDiagramNode, UiNumberControl,
    UiSection, UiSeries,
};
pub use same_ext_api::{
    ui::{
        DeclarativeUiTree, UiActionResponse, UiAlign, UiButtonVariant, UiListItem, UiNode,
        UiSelectOption, UiTextSize, UiTone,
    },
    EXTENSION_API_VERSION,
};
pub use serde;
pub use serde_json;

#[allow(clippy::too_many_arguments)]
pub mod wit {
    wit_bindgen::generate!({
        path: "../../wit",
        world: "same-extension",
        pub_export_macro: true,
        default_bindings_module: "::same_ext_sdk::wit",
    });
}

pub use wit::same::extension::types::{
    ActiveContext, HostError, InboxItemInput, LogLevel, NotifyLevel, SessionMeta,
};

pub fn format_host_error(err: HostError) -> String {
    match err {
        HostError::PermissionDenied(s) => format!("permission_denied: {s}"),
        HostError::QuotaExceeded(s) => format!("quota_exceeded: {s}"),
        HostError::InvalidArgument(s) => format!("invalid_argument: {s}"),
        HostError::NotFound(s) => format!("not_found: {s}"),
        HostError::RateLimited(s) => format!("rate_limited: {s}"),
        HostError::Internal(s) => format!("internal: {s}"),
    }
}

pub mod log {
    use super::{format_host_error, wit, LogLevel};

    pub fn debug(msg: &str) -> Result<(), String> {
        wit::same::extension::logging::log(LogLevel::Debug, msg).map_err(format_host_error)
    }

    pub fn info(msg: &str) -> Result<(), String> {
        wit::same::extension::logging::log(LogLevel::Info, msg).map_err(format_host_error)
    }

    pub fn warn(msg: &str) -> Result<(), String> {
        wit::same::extension::logging::log(LogLevel::Warn, msg).map_err(format_host_error)
    }

    pub fn error(msg: &str) -> Result<(), String> {
        wit::same::extension::logging::log(LogLevel::Error, msg).map_err(format_host_error)
    }
}

pub mod storage {
    use super::{format_host_error, wit};
    use serde::{de::DeserializeOwned, Serialize};

    pub fn get(key: &str) -> Result<Option<Vec<u8>>, String> {
        wit::same::extension::storage::get(key).map_err(format_host_error)
    }

    pub fn set(key: &str, value: &[u8]) -> Result<(), String> {
        wit::same::extension::storage::set(key, value).map_err(format_host_error)
    }

    pub fn get_json<T: DeserializeOwned>(key: &str) -> Result<Option<T>, String> {
        match get(key)? {
            Some(bytes) => {
                let parsed = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                Ok(Some(parsed))
            }
            None => Ok(None),
        }
    }

    pub fn set_json<T: Serialize>(key: &str, value: &T) -> Result<(), String> {
        let bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
        set(key, &bytes)
    }

    pub fn delete(key: &str) -> Result<bool, String> {
        wit::same::extension::storage::delete(key).map_err(format_host_error)
    }

    pub fn list_keys(prefix: Option<&str>) -> Result<Vec<String>, String> {
        wit::same::extension::storage::list_keys(prefix).map_err(format_host_error)
    }

    pub fn usage_bytes() -> Result<u64, String> {
        wit::same::extension::storage::usage_bytes().map_err(format_host_error)
    }
}

pub mod settings {
    use super::{format_host_error, wit};
    use serde::{de::DeserializeOwned, Serialize};

    pub fn get_raw(key: &str) -> Result<Option<String>, String> {
        wit::same::extension::settings::get_json(key).map_err(format_host_error)
    }

    pub fn get_json<T: DeserializeOwned>(key: &str) -> Result<Option<T>, String> {
        match get_raw(key)? {
            Some(raw) => Ok(Some(serde_json::from_str(&raw).map_err(|e| e.to_string())?)),
            None => Ok(None),
        }
    }

    pub fn set_json<T: Serialize>(key: &str, value: &T) -> Result<(), String> {
        let raw = serde_json::to_string(value).map_err(|e| e.to_string())?;
        wit::same::extension::settings::set_json(key, &raw).map_err(format_host_error)
    }
}

pub mod sessions {
    use super::{format_host_error, wit, ActiveContext, SessionMeta};

    pub fn list(project_id: Option<&str>) -> Result<Vec<SessionMeta>, String> {
        wit::same::extension::sessions::list_sessions(project_id).map_err(format_host_error)
    }

    pub fn active_context() -> Result<ActiveContext, String> {
        wit::same::extension::sessions::get_active_context().map_err(format_host_error)
    }
}

pub mod notifications {
    use super::{format_host_error, wit, InboxItemInput, NotifyLevel};

    pub fn notify(level: NotifyLevel, title: &str, body: &str) -> Result<(), String> {
        wit::same::extension::notifications::notify(level, title, body).map_err(format_host_error)
    }

    pub fn upsert_inbox_item(item: &InboxItemInput) -> Result<(), String> {
        wit::same::extension::notifications::upsert_inbox_item(item).map_err(format_host_error)
    }

    pub fn remove_inbox_item(id: &str) -> Result<(), String> {
        wit::same::extension::notifications::remove_inbox_item(id).map_err(format_host_error)
    }
}

pub mod navigation {
    use super::{format_host_error, wit};

    pub fn open_view(view_id: &str) -> Result<(), String> {
        wit::same::extension::navigation::open_view(view_id).map_err(format_host_error)
    }

    pub fn open_settings() -> Result<(), String> {
        wit::same::extension::navigation::open_settings().map_err(format_host_error)
    }
}

/// Lifecycle, event, UI, command, and MCP trait implemented by sandboxed extensions.
pub trait ExtensionGuest {
    fn on_init() -> Result<(), String> {
        Ok(())
    }

    fn on_migrate(_from_version: u32, _to_version: u32) -> Result<(), String> {
        Ok(())
    }

    fn on_enable() -> Result<(), String> {
        Ok(())
    }

    fn on_disable() -> Result<(), String> {
        Ok(())
    }

    fn on_unload() -> Result<(), String> {
        Ok(())
    }

    fn on_event(_topic: &str, _payload_json: &str) -> Result<(), String> {
        Ok(())
    }

    fn render_surface(
        surface_kind: &str,
        surface_id: &str,
        context_json: &str,
    ) -> Result<DeclarativeUiTree, String> {
        if surface_kind == CHAT_INLINE_SURFACE_KIND {
            let context =
                ChatInlineRenderContext::from_json_str(context_json).map_err(|e| e.to_string())?;
            return Self::render_chat_inline(surface_id, &context);
        }
        Ok(DeclarativeUiTree::new(UiNode::Text {
            text: String::new(),
            size: UiTextSize::Sm,
            tone: UiTone::Muted,
            bold: false,
        }))
    }

    fn render_chat_inline(
        _fence: &str,
        _context: &ChatInlineRenderContext,
    ) -> Result<DeclarativeUiTree, String> {
        Err("chat inline rendering is not implemented".into())
    }

    fn on_ui_action(
        surface_kind: &str,
        surface_id: &str,
        action_id: &str,
        payload_json: &str,
    ) -> Result<UiActionResponse, String> {
        if surface_kind == CHAT_INLINE_SURFACE_KIND {
            let action =
                ChatInlineActionContext::from_json_str(payload_json).map_err(|e| e.to_string())?;
            return Self::on_chat_inline_action(surface_id, action_id, &action);
        }
        Ok(UiActionResponse::default())
    }

    fn on_chat_inline_action(
        _fence: &str,
        _action_id: &str,
        _action: &ChatInlineActionContext,
    ) -> Result<UiActionResponse, String> {
        Ok(UiActionResponse::default())
    }

    fn on_command(_command_id: &str) -> Result<(), String> {
        Ok(())
    }

    fn call_mcp_tool(tool_name: &str, _args_json: &str) -> Result<String, String> {
        Err(format!("unknown MCP tool: {tool_name}"))
    }
}

/// Exports a concrete [`ExtensionGuest`] type across the `same:extension@1.0.0` WIT boundary.
#[macro_export]
macro_rules! export_extension {
    ($ext:ty) => {
        struct __SameExtensionGuestBridge;

        impl $crate::wit::Guest for __SameExtensionGuestBridge {
            fn on_init() -> ::core::result::Result<(), ::std::string::String> {
                <$ext as $crate::ExtensionGuest>::on_init()
            }

            fn on_migrate(
                from_version: u32,
                to_version: u32,
            ) -> ::core::result::Result<(), ::std::string::String> {
                <$ext as $crate::ExtensionGuest>::on_migrate(from_version, to_version)
            }

            fn on_enable() -> ::core::result::Result<(), ::std::string::String> {
                <$ext as $crate::ExtensionGuest>::on_enable()
            }

            fn on_disable() -> ::core::result::Result<(), ::std::string::String> {
                <$ext as $crate::ExtensionGuest>::on_disable()
            }

            fn on_unload() -> ::core::result::Result<(), ::std::string::String> {
                <$ext as $crate::ExtensionGuest>::on_unload()
            }

            fn on_event(
                topic: ::std::string::String,
                payload_json: ::std::string::String,
            ) -> ::core::result::Result<(), ::std::string::String> {
                <$ext as $crate::ExtensionGuest>::on_event(&topic, &payload_json)
            }

            fn render_surface(
                surface_kind: ::std::string::String,
                surface_id: ::std::string::String,
                context_json: ::std::string::String,
            ) -> ::core::result::Result<::std::string::String, ::std::string::String> {
                let tree = <$ext as $crate::ExtensionGuest>::render_surface(
                    &surface_kind,
                    &surface_id,
                    &context_json,
                )?;
                $crate::serde_json::to_string(&tree).map_err(|e| e.to_string())
            }

            fn on_ui_action(
                surface_kind: ::std::string::String,
                surface_id: ::std::string::String,
                action_id: ::std::string::String,
                payload_json: ::std::string::String,
            ) -> ::core::result::Result<::std::string::String, ::std::string::String> {
                let resp = <$ext as $crate::ExtensionGuest>::on_ui_action(
                    &surface_kind,
                    &surface_id,
                    &action_id,
                    &payload_json,
                )?;
                $crate::serde_json::to_string(&resp).map_err(|e| e.to_string())
            }

            fn on_command(
                command_id: ::std::string::String,
            ) -> ::core::result::Result<(), ::std::string::String> {
                <$ext as $crate::ExtensionGuest>::on_command(&command_id)
            }

            fn call_mcp_tool(
                tool_name: ::std::string::String,
                args_json: ::std::string::String,
            ) -> ::core::result::Result<::std::string::String, ::std::string::String> {
                <$ext as $crate::ExtensionGuest>::call_mcp_tool(&tool_name, &args_json)
            }
        }

        $crate::wit::export!(__SameExtensionGuestBridge with_types_in $crate::wit);
    };
}
