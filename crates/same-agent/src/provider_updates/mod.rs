pub mod checker;
pub mod compatibility;
pub mod detector;
pub mod manager;
pub mod spec;
pub mod updater;

pub use checker::ProviderVersionChecker;
pub use compatibility::ProviderCompatibilityChecker;
pub use detector::ProviderInstallationDetector;
pub use manager::{ProviderUpdateManager, ProviderUpdateOutcome};
pub use spec::{
    installation_key, resolve_spec, resolve_update_command, ProviderUpdateSpec, UpdateCommandSpec,
};
pub use updater::{ProviderUpdateExecution, ProviderUpdater};
