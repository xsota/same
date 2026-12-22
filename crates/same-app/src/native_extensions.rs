//! Kernel-side registration of the Official Native Extensions, shared by the GUI
//! and `same mcp serve` so both see the same storage rows and MCP tools.

use same_core::{ExtensionSchema, StorageExtensions};
use same_mcp::NativeToolRegistry;
use std::sync::LazyLock;

/// Schemas and group hooks to open the database with.
pub fn storage_extensions() -> StorageExtensions<'static> {
    static SCHEMAS: LazyLock<Vec<ExtensionSchema>> = LazyLock::new(|| {
        same_ext_quest::storage_extensions()
            .schemas
            .iter()
            .map(|s| ExtensionSchema {
                extension_id: s.extension_id,
                default_enabled: s.default_enabled,
                migrations: s.migrations,
            })
            .chain([same_ext_generative_ui::storage_schema()])
            .collect()
    });
    StorageExtensions {
        schemas: &SCHEMAS,
        group_hooks: same_ext_quest::storage_extensions().group_hooks,
    }
}

/// Native MCP tools of every bundled extension.
pub fn native_tools() -> NativeToolRegistry {
    let mut tools = same_ext_quest::mcp::native_tools();
    same_ext_generative_ui::mcp::register_native_tools(&mut tools);
    tools
}
