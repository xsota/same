//! Official native extension for generated inline chat UI.

pub const EXTENSION_ID: &str = "same.generative-ui";
pub const FENCE: &str = "same-ui";

pub fn contribution() -> same_ext_api::ChatInlineContribution {
    same_ext_api::ChatInlineContribution {
        fence: FENCE.to_owned(),
    }
}
