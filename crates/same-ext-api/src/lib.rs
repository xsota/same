pub mod capabilities;
pub mod chat_inline;
pub use chat_inline::*;
pub mod events;
pub mod manifest;
pub mod ui;

pub use capabilities::{
    CapabilityGrant, CapabilityKey, CapabilityRequest, ExtensionLogEntry, ExtensionLogLevel,
    ExtensionRuntimeStatus,
};
pub use events::{EventTopic, PublicExtensionEvent, SessionOutcome};
pub use manifest::{
    AuthorInfo, CapabilitiesSpec, CommandContribution, CompatibilitySpec, ContributionsSpec,
    ExtensionDescriptor, ExtensionId, ExtensionKind, ExtensionManifest, LocalizedText,
    McpToolContribution, PanelContribution, RuntimeSpec, SettingFieldKind, SettingFieldSchema,
    SettingSelectOption, SidebarContribution, ViewContribution, DEFAULT_FUEL_LIMIT,
    DEFAULT_MEMORY_LIMIT_MB, DEFAULT_STORAGE_QUOTA_KB, DEFAULT_TIMEOUT_MS, EXTENSION_API_VERSION,
    MAX_FUEL_LIMIT, MAX_MEMORY_LIMIT_MB, MAX_STORAGE_QUOTA_KB, MAX_TIMEOUT_MS,
    OFFICIAL_EXTENSION_NAMESPACE,
};
pub use ui::{
    DeclarativeUiTree, UiActionResponse, UiAlign, UiButtonVariant, UiListItem, UiNode,
    UiSelectOption, UiTextSize, UiTone, MAX_UI_NODES, MAX_UI_PAYLOAD_BYTES,
};

/// Current SAME host version used for extension compatibility validation.
pub const SAME_HOST_VERSION: &str = env!("CARGO_PKG_VERSION");
