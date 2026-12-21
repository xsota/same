use crate::manager::WasmExtensionManager;
use rmcp::model::{CallToolResult, ContentBlock, Tool};
use same_core::{EventBus, Storage};
use same_ext_api::{ExtensionManifest, ExtensionRuntimeStatus, McpToolContribution};
use same_mcp::{DynamicToolProvider, NativeToolOutcome};
use serde_json::{json, Map, Value};
use std::sync::Arc;

/// Bridges installed & enabled WASM extensions' `[[contributions.mcp_tools]]`
/// into `same-mcp::NativeToolRegistry` for both the GUI and `same mcp serve`.
#[derive(Clone)]
pub struct WasmMcpBridge {
    manager: WasmExtensionManager,
}

impl WasmMcpBridge {
    pub fn for_storage(storage: Arc<Storage>) -> anyhow::Result<Self> {
        let manager = WasmExtensionManager::new(storage, EventBus::default())?;
        Ok(Self { manager })
    }

    pub fn with_manager(manager: WasmExtensionManager) -> Self {
        Self { manager }
    }

    fn active_tool_owners(
        storage: &Storage,
        read_only: bool,
    ) -> Vec<(String, ExtensionManifest, McpToolContribution)> {
        let Ok(records) = storage.list_installed_extensions() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for rec in records {
            if rec.runtime_status == ExtensionRuntimeStatus::Faulted {
                continue;
            }
            if !storage.is_extension_enabled(&rec.id).unwrap_or(false) {
                continue;
            }
            if !storage
                .has_extension_capability(&rec.id, "mcp_tools", "")
                .unwrap_or(false)
            {
                continue;
            }
            let Ok(manifest) = ExtensionManifest::from_third_party_toml_str(&rec.manifest_toml)
            else {
                continue;
            };
            for tool in manifest.contributions.mcp_tools.clone() {
                if read_only && !tool.read_only {
                    continue;
                }
                out.push((rec.id.clone(), manifest.clone(), tool));
            }
        }
        out
    }

    fn find_owner(storage: &Storage, tool_name: &str) -> Option<(String, McpToolContribution)> {
        let records = storage.list_installed_extensions().ok()?;
        for rec in records {
            let Ok(manifest) = ExtensionManifest::from_third_party_toml_str(&rec.manifest_toml)
            else {
                continue;
            };
            if let Some(tool) = manifest
                .contributions
                .mcp_tools
                .into_iter()
                .find(|t| t.name == tool_name)
            {
                return Some((rec.id, tool));
            }
        }
        None
    }
}

impl DynamicToolProvider for WasmMcpBridge {
    fn has_any_tools(&self, storage: Option<&Storage>) -> bool {
        let Some(storage) = storage else {
            return false;
        };
        !Self::active_tool_owners(storage, false).is_empty()
    }

    fn owns_tool(&self, name: &str, storage: Option<&Storage>) -> bool {
        let Some(storage) = storage else {
            return false;
        };
        Self::find_owner(storage, name).is_some()
    }

    fn extension_for(&self, name: &str, storage: Option<&Storage>) -> Option<String> {
        let storage = storage?;
        Self::find_owner(storage, name).map(|(ext_id, _)| ext_id)
    }

    fn list_tools(&self, read_only: bool, storage: Option<&Storage>) -> Vec<Tool> {
        let Some(storage) = storage else {
            return Vec::new();
        };
        Self::active_tool_owners(storage, read_only)
            .into_iter()
            .filter_map(|(_, _, tool)| {
                serde_json::from_value(json!({
                    "name": tool.name,
                    "description": tool.description,
                    "inputSchema": tool.input_schema,
                }))
                .ok()
            })
            .collect()
    }

    fn call_tool_blocking(
        &self,
        name: &str,
        args: &Map<String, Value>,
        read_only: bool,
        storage: &Storage,
    ) -> NativeToolOutcome {
        let Some((ext_id, tool_def)) = Self::find_owner(storage, name) else {
            let msg = format!("Unknown extension MCP tool '{name}'");
            return (err_text(&msg), "error", Some(msg));
        };

        if !storage.is_extension_enabled(&ext_id).unwrap_or(false) {
            let msg = format!(
                "Extension MCP tool '{name}' is unavailable because '{ext_id}' is disabled"
            );
            return (err_text(&msg), "denied", Some(msg));
        }
        if storage
            .get_extension_runtime_status(&ext_id)
            .ok()
            .flatten()
            .is_some_and(|(s, _)| s == ExtensionRuntimeStatus::Faulted)
        {
            let msg = format!(
                "Extension MCP tool '{name}' is unavailable because '{ext_id}' has faulted"
            );
            return (err_text(&msg), "denied", Some(msg));
        }
        if !storage
            .has_extension_capability(&ext_id, "mcp_tools", "")
            .unwrap_or(false)
        {
            let msg = format!(
                "Extension MCP tool '{name}' denied: 'mcp_tools' capability not granted to '{ext_id}'"
            );
            return (err_text(&msg), "denied", Some(msg));
        }
        if read_only && !tool_def.read_only {
            let msg = format!("Extension MCP tool '{name}' is disabled in read-only mode");
            return (err_text(&msg), "denied", Some(msg));
        }

        let args_json = serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string());
        let outcome = self.manager.call_mcp_tool(&ext_id, name, &args_json);
        match outcome {
            Ok(text) => (
                CallToolResult::success(vec![ContentBlock::text(text)]),
                "ok",
                None,
            ),
            Err(err) => {
                let msg = format!("Extension tool '{name}' failed: {err:#}");
                (err_text(&msg), "error", Some(msg))
            }
        }
    }
}

fn err_text(msg: &str) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(msg.to_string())])
}
