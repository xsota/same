use same_acp::{client::AcpClientConfig, exec::ExecTarget};
use same_core::ProviderConfig;
use std::path::Path;

pub(crate) fn client_config(
    provider: &ProviderConfig,
    cwd: &Path,
    target: &ExecTarget,
    auto_approve: bool,
) -> AcpClientConfig {
    let mut args = provider.args.clone();
    if crate::grok::is_grok(provider) && !args.iter().any(|arg| arg == "--no-auto-update") {
        args.insert(0, "--no-auto-update".into());
    }
    AcpClientConfig {
        command: provider.command.clone(),
        args,
        env: provider.env.clone(),
        cwd: cwd.to_path_buf(),
        auto_approve,
        target: target.clone(),
        auth_methods: crate::grok::auth_methods(provider),
        extension_approval: None,
        session_meta: crate::grok::session_meta(provider, &[]),
    }
}
