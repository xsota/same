pub mod host;
pub mod manager;
pub mod mcp_bridge;
pub mod package;

pub use host::{
    validate_wasm_component, ActiveContextSnapshot, HostSideEffect, WasmInboxItem,
};
pub use manager::{WasmExtensionManager, WasmHostEvent};
pub use mcp_bridge::WasmMcpBridge;
pub use package::{ExtensionPackageManager, InstallResult, InstallSource, UpdateOutcome};
