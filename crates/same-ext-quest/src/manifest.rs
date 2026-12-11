use same_core::{ExtensionDescriptor, ExtensionRegistry};
/// Official bundled Native Extension ID for Quest orchestration.
pub const QUEST_EXTENSION_ID: &str = "same.quest";

const BUNDLED_QUEST_MANIFEST_TOML: &str = concat!(
    "id = \"same.quest\"\n",
    "version = \"",
    env!("CARGO_PKG_VERSION"),
    "\"\n",
    "kind = \"native\"\n",
    "official = true\n",
    "default_enabled = true\n",
    "\n",
    "[name]\n",
    "ja = \"クエスト\"\n",
    "en = \"Quest\"\n",
    "\n",
    "[description]\n",
    "ja = \"Party Leader と Party Member による自律タスク実行・計画承認・ワークツリー管理\"\n",
    "en = \"Autonomous multi-agent task orchestration with plan approval and worktree management\"\n",
);

pub fn extension_registry() -> ExtensionRegistry {
    let descriptor = ExtensionDescriptor::from_toml_str(BUNDLED_QUEST_MANIFEST_TOML)
        .expect("bundled same.quest manifest TOML must be valid");
    ExtensionRegistry::from_descriptors(vec![descriptor])
        .expect("bundled extension descriptors must be unique")
}

#[cfg(test)]
mod tests {
    use super::*;
    use same_core::ExtensionKind;
    #[test]
    fn builtin_registry_registers_same_quest_with_package_version() {
        let registry = extension_registry();
        let quest = registry
            .get(QUEST_EXTENSION_ID)
            .expect("same.quest missing");
        assert_eq!(quest.id.as_str(), QUEST_EXTENSION_ID);
        assert_eq!(quest.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(quest.kind, ExtensionKind::Native);
        assert!(quest.official);
        assert!(quest.default_enabled);
        assert!(!quest.name.ja.is_empty());
        assert!(!quest.name.en.is_empty());
    }

    #[test]
    fn from_descriptors_rejects_duplicate_ids() {
        let registry = extension_registry();
        let quest = registry.get(QUEST_EXTENSION_ID).unwrap().clone();
        assert!(ExtensionRegistry::from_descriptors(vec![quest.clone(), quest]).is_err());
    }
}
