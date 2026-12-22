//! Official native extension for generated inline chat UI (`same-ui` blocks).
//!
//! The engine is pure: it never touches the network, filesystem, processes or
//! conversation text outside the block it is given.
//!
//! Host integration points:
//! * [`storage_schema`] seeds the default-enabled row in `extensions`.
//! * [`descriptor`] lists the extension in Settings.
//! * [`mcp::register_native_tools`] and [`mcp::prompt_guidance`] instruct agents.
//! * [`render`], [`handle_action`] or a cached [`Block`] draw and drive blocks.

pub mod expr;
pub mod mcp;
mod render;
pub mod spec;
pub mod state;
pub mod svg;

pub use render::{handle_action, render, Block, Rendered};

use same_ext_api::{ExtensionDescriptor, ExtensionManifest};

pub const EXTENSION_ID: &str = "same.generative-ui";
pub const FENCE: &str = "same-ui";

pub fn contribution() -> same_ext_api::ChatInlineContribution {
    same_ext_api::ChatInlineContribution {
        fence: FENCE.to_owned(),
    }
}

pub fn manifest() -> ExtensionManifest {
    let toml = format!(
        r#"
id = "{EXTENSION_ID}"
version = "{version}"
kind = "native"
official = true
default_enabled = true

[name]
ja = "生成UI"
en = "Generative UI"

[description]
ja = "チャット内の図解・グラフ・比較カード・シミュレーターを安全にネイティブ描画"
en = "Safe native diagrams, charts, comparisons and simulators inside chat"

[capabilities]
ui = true
mcp_tools = true

[[contributions.chat_inline]]
fence = "{FENCE}"

[[contributions.mcp_tools]]
name = "{tool}"
description = "Read the same-ui block specification"
read_only = true
"#,
        version = env!("CARGO_PKG_VERSION"),
        tool = mcp::SPEC_TOOL_NAME,
    );
    ExtensionManifest::from_toml_str(&toml).expect("bundled generative-ui manifest must be valid")
}

pub fn descriptor() -> ExtensionDescriptor {
    let manifest = manifest();
    ExtensionDescriptor {
        id: manifest.id,
        name: manifest.name,
        description: manifest.description,
        version: manifest.version,
        kind: manifest.kind,
        official: manifest.official,
        default_enabled: manifest.default_enabled,
    }
}

pub fn storage_schema() -> same_core::ExtensionSchema {
    same_core::ExtensionSchema {
        extension_id: EXTENSION_ID,
        default_enabled: true,
        migrations: &[],
    }
}

#[cfg(test)]
mod tests;
