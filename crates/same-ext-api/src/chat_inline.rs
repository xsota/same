//! Data shared between the chat host and an inline extension.
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub const CHAT_INLINE_SURFACE_KIND: &str = "chat_inline";
pub const MAX_CHAT_INLINE_BLOCK_BYTES: usize = 64 * 1024;
pub const MAX_CHAT_INLINE_STATE_BYTES: usize = 16 * 1024;
pub const MAX_CHAT_INLINE_CONTEXT_BYTES: usize = 416 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatInlineContribution {
    /// Exact, case-sensitive Markdown fence info identifier, also used as surface ID.
    pub fence: String,
}

pub fn validate_chat_inline_fence(fence: &str) -> Result<()> {
    let bytes = fence.as_bytes();
    if bytes.len() > 64
        || !bytes.first().is_some_and(u8::is_ascii_lowercase)
        || !bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    {
        bail!("invalid chat inline fence identifier {fence:?}");
    }
    Ok(())
}

/// Builds a routing index for the supplied active manifests. Any repeated fence
/// (including duplicates inside a single manifest) is an explicit conflict.
pub fn chat_inline_routes<'a>(
    manifests: impl IntoIterator<Item = &'a crate::ExtensionManifest>,
) -> Result<BTreeMap<&'a str, &'a crate::ExtensionId>> {
    let mut routes = BTreeMap::new();
    for manifest in manifests {
        for contribution in &manifest.contributions.chat_inline {
            validate_chat_inline_fence(&contribution.fence)?;
            if let Some(previous) = routes.insert(contribution.fence.as_str(), &manifest.id) {
                bail!(
                    "chat inline fence {:?} claimed by {previous} and {}",
                    contribution.fence,
                    manifest.id
                );
            }
        }
    }
    Ok(routes)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatInlineLanguage {
    Ja,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatInlineTheme {
    OceanDark,
    OceanLight,
    ClassicDark,
    ClassicLight,
    TwilightDark,
    TwilightLight,
    SakuraDark,
    SakuraLight,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatInlineRenderContext {
    pub block_body: String,
    pub language: ChatInlineLanguage,
    pub theme: ChatInlineTheme,
    pub streaming: bool,
    #[serde(default)]
    pub local_state: Map<String, Value>,
}

impl ChatInlineRenderContext {
    pub fn validate(&self) -> Result<()> {
        if self.block_body.len() > MAX_CHAT_INLINE_BLOCK_BYTES {
            bail!("chat inline block exceeds byte limit");
        }
        if serde_json::to_vec(&self.local_state)?.len() > MAX_CHAT_INLINE_STATE_BYTES {
            bail!("chat inline state exceeds byte limit");
        }
        Ok(())
    }

    pub fn from_json_str(raw: &str) -> Result<Self> {
        if raw.len() > MAX_CHAT_INLINE_CONTEXT_BYTES {
            bail!("chat inline context exceeds byte limit");
        }
        let context: Self = serde_json::from_str(raw)?;
        context.validate()?;
        Ok(context)
    }
}

/// State comes from the active block. Input holds the triggering control value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatInlineActionContext {
    pub context: ChatInlineRenderContext,
    #[serde(default)]
    pub input: Value,
}

impl ChatInlineActionContext {
    pub fn from_json_str(raw: &str) -> Result<Self> {
        if raw.len() > MAX_CHAT_INLINE_CONTEXT_BYTES + crate::MAX_UI_PAYLOAD_BYTES {
            bail!("chat inline action context exceeds byte limit");
        }
        let action: Self = serde_json::from_str(raw)?;
        action.context.validate()?;
        if serde_json::to_vec(&action.input)?.len() > crate::MAX_UI_PAYLOAD_BYTES {
            bail!("chat inline input exceeds byte limit");
        }
        Ok(action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_reject_invalid_and_duplicate_fences() -> Result<()> {
        let manifest = r#"
id = "dev.example.first"
name = { ja = "例", en = "Example" }
description = { ja = "例", en = "Example" }
version = "0.1.0"
[capabilities]
ui = true
"#;
        let mut first = crate::ExtensionManifest::from_toml_str(manifest)?;
        let mut second =
            crate::ExtensionManifest::from_toml_str(&manifest.replace("first", "second"))?;
        first
            .contributions
            .chat_inline
            .push(ChatInlineContribution {
                fence: "same-ui".into(),
            });
        assert_eq!(
            chat_inline_routes([&first])?.get("same-ui"),
            Some(&&first.id)
        );
        second.contributions.chat_inline = first.contributions.chat_inline.clone();
        assert!(chat_inline_routes([&first, &second]).is_err());
        first
            .contributions
            .chat_inline
            .push(second.contributions.chat_inline.remove(0));
        assert!(first.validate().is_err());
        first.contributions.chat_inline.remove(1);
        first.contributions.chat_inline[0].fence = "Same UI".into();
        assert!(first.validate().is_err());
        Ok(())
    }

    #[test]
    fn context_rejects_extra_fields_and_oversized_blocks() -> Result<()> {
        let mut context = serde_json::json!({
            "block_body": "sample", "language": "ja", "theme": "ocean_light",
            "streaming": true
        });
        assert!(ChatInlineRenderContext::from_json_str(&context.to_string())?.streaming);
        context["conversation_body"] = "private".into();
        assert!(ChatInlineRenderContext::from_json_str(&context.to_string()).is_err());
        context.as_object_mut().unwrap().remove("conversation_body");
        context["block_body"] = "x".repeat(MAX_CHAT_INLINE_BLOCK_BYTES + 1).into();
        assert!(ChatInlineRenderContext::from_json_str(&context.to_string()).is_err());
        Ok(())
    }
}
