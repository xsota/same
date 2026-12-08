//! Evaluates version compatibility between SAME and a provider CLI.
//! Full protocol compatibility matrices are planned for Phase 3; this module
//! provides the clean boundary and baseline minimum-version checks today.

use crate::provider_updates::spec::ProviderUpdateSpec;
use same_core::{CompatibilityStatus, SemVer};

#[derive(Debug, Default, Clone)]
pub struct ProviderCompatibilityChecker;

impl ProviderCompatibilityChecker {
    pub fn new() -> Self {
        Self
    }

    pub fn evaluate(
        &self,
        spec: Option<&ProviderUpdateSpec>,
        version: Option<&str>,
    ) -> CompatibilityStatus {
        let Some(version) = version else {
            return CompatibilityStatus::Unknown;
        };
        let Some(parsed) = SemVer::parse(version) else {
            return CompatibilityStatus::Unknown;
        };
        let Some(spec) = spec else {
            return CompatibilityStatus::Unknown;
        };
        if let Some(min_ver) = spec.min_compatible_version.and_then(SemVer::parse) {
            if parsed < min_ver {
                return CompatibilityStatus::Incompatible {
                    reason: format!("Requires >= {min_ver} (found {parsed})"),
                };
            }
        }
        CompatibilityStatus::Compatible
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_updates::spec::resolve_spec;
    use same_core::{ProviderConfig, ProviderKind};
    use std::collections::BTreeMap;

    #[test]
    fn checks_minimum_version() {
        let checker = ProviderCompatibilityChecker::new();
        let claude = ProviderConfig {
            id: "claude".into(),
            name: "Claude Code".into(),
            kind: ProviderKind::ClaudeCli,
            enabled: true,
            command: "claude".into(),
            args: vec![],
            env: BTreeMap::new(),
            wsl: None,
            default_model: None,
            default_effort: None,
            models: vec![],
            description: String::new(),
        };
        let spec = resolve_spec(&claude);
        assert_eq!(
            checker.evaluate(spec, Some("2.1.332")),
            CompatibilityStatus::Compatible
        );
        assert!(matches!(
            checker.evaluate(spec, Some("0.9.0")),
            CompatibilityStatus::Incompatible { .. }
        ));
        assert_eq!(checker.evaluate(spec, None), CompatibilityStatus::Unknown);
    }
}
